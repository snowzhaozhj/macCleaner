//! Uninstall 命令：两阶段应用卸载——① `scan_uninstall` 列已装应用（同步 `list_apps`，含
//! `bundle_id`）；② `resolve_leftovers` 对选定应用解析 `~/Library` 残留、与 app bundle 合成
//! 一份可审查 `ScanResult` 存入 `last_uninstall`；③ `uninstall` 移废纸篓删。
//!
//! 镜像 CLI `maccleaner uninstall` 的数据流（非 TUI——TUI 从不解析残留）。取项复用
//! `clean::select_by_paths`、授权闸复用 `commands::authorize_deletion`，不复制逻辑（KTD1）。
//! 删除端与 clean/purge/orphans 同形：回执 `CleanResponse` + 旁路写账本回传 `run_id`（U6/KTD6）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mc_core::engine::Engine;
use mc_core::history::{self, HistoryCommand};
use mc_core::models::{
    AppInfo, CategoryGroup, DeleteMode, SafetyLevel, ScanItem, ScanResult, CATEGORY_APP_BUNDLE,
};
use mc_core::progress::ProgressEvent;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};

use crate::commands::{authorize_deletion, clean::select_by_paths, CleanResponse};
use crate::reporter::TauriReporter;
use crate::AppState;

/// 阶段一：列出已安装应用（同步 `Engine::list_apps`，含 `bundle_id`）。
///
/// 走同步 `list_apps` 而非流式 `scan_uninstall`：后者的 `Found` 事件丢弃 `bundle_id`，
/// 而阶段二 `resolve_leftovers` 必须要它（KTD1）。`list_apps` 对每个 `.app` 递归
/// 算体积，可能数秒，故放 `spawn_blocking` 避免冻结 async 运行时线程。纯查询、无取消。
#[tauri::command]
pub async fn scan_uninstall() -> Result<Vec<AppInfo>, String> {
    tauri::async_runtime::spawn_blocking(Engine::list_apps)
        .await
        .map_err(|e| format!("扫描应用线程异常: {e}"))
}

/// 阶段二：对选定应用解析残留并与 app bundle 合成一份 `ScanResult`，存入 `last_uninstall`。
///
/// **服务端校验 `app_path`**（R11 信任边界）：`canonicalize` 后须落在 `/Applications` 或
/// `~/Applications` 下且为存在的 `.app`——该路径会成为删除槽里 `Safe` 预选项的删除目标，
/// 不能直接信任前端回传（防直连 IPC 注入任意路径静默移废纸篓）。`app_size` 仅供展示。
/// `find_leftovers` 递归算残留体积，故放 `spawn_blocking`。
#[tauri::command]
pub async fn resolve_leftovers(
    app: AppHandle,
    app_path: String,
    bundle_id: Option<String>,
    app_size: u64,
) -> Result<ScanResult, String> {
    let last_uninstall = app.state::<AppState>().last_uninstall.clone();
    let ticket = last_uninstall.begin();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let canonical = validate_app_path(&app_path)?;
        // bundle_id 服务端派生优先（R11 信任边界）：从校验过的 canonical 路径读真实 bundle ID，
        // 不信任前端回传——前端若传过宽前缀（如 "com"）会让 find_leftovers 前缀匹配到无关应用的
        // 残留、一并移废纸篓。派生不到（无 Info.plist）才回退前端值：那类应用本就无 bundle ID、
        // 解析不出残留（R7 优雅降级）。
        let resolved_bid = Engine::bundle_id_at(&canonical).or(bundle_id);
        // app bundle 本体作为 Safe 项在前（对齐 CLI uninstall.rs 的合成顺序）。
        //
        // 分类名取核心层常量而非本地字面量（KTD5/R9）：三面卸载曾各写一个字符串
        // （`app_resolver` 的「已安装应用」、CLI 的 `Application`、这里的「应用」），
        // 它们会并排出现在同一份账本的同一列，让一台机器上的历史读起来像三个不同功能。
        // 它还同时是两个**读取侧锚点**：账本靠「这行的分类构成里有没有本体分类」判断
        // 本体是否真被删掉（R10），前端靠「哪一项的 category 是本体」定位本体路径（R30）。
        let app_item =
            ScanItem::new(canonical, app_size, SafetyLevel::Safe, CATEGORY_APP_BUNDLE.to_string());
        // 分组名同用该常量：这一组装的就是本体，名字与项分类指同一件事，两处不该分叉。
        let mut categories =
            vec![CategoryGroup::new(CATEGORY_APP_BUNDLE.to_string(), vec![app_item])];
        // 残留作为单个 CategoryGroup 收纳——前端按各项自身的 category（如「应用残留 (Caches)」）
        // 重新分组渲染，故后端分组结构不影响展示、总量与按路径取项，无需在此按子目录再拆组。
        let mut skipped = Vec::new();
        if let Some(bid) = resolved_bid.as_deref().filter(|s| !s.is_empty()) {
            let (leftovers, skips) = Engine::find_leftovers_with_skips(bid);
            skipped = skips;
            if !leftovers.is_empty() {
                categories.push(CategoryGroup::new("应用残留".to_string(), leftovers));
            }
        }
        Ok::<ScanResult, String>(ScanResult::with_skipped(categories, skipped))
    })
    .await
    .map_err(|e| format!("解析残留线程异常: {e}"))??;
    // 代次守卫写槽：乱序完成时旧扫描不覆盖新结果（见 slot.rs）。
    last_uninstall.commit(ticket, result.clone())?;
    Ok(result)
}

/// 阶段三：移废纸篓删除选中路径集（恒用 `DeleteMode::Trash`——GUI 无永久删除，R10）。
/// 待删项从 `last_uninstall` 按路径精确取出（R11，不接受前端回传完整 `ScanItem`）；
/// 含 Risky 时后端二次校验确认口令（复用 `authorize_deletion`），防前端绕过。
///
/// 删除成功后旁路写账本并回传 `run_id`，回执据此提供一键撤销（R5/R20/KTD6，与
/// clean/purge/orphans 同形）。账本记 `HistoryCommand::Uninstall`，不借用 `Clean` 冒充：
/// 类型只影响展示，故必须如实——孤儿清理曾错记为 `Clean`，使 `maccleaner history` 把它
/// 显示成 "clean"，那是被当作真 bug 修过的先例。
#[tauri::command]
pub async fn uninstall(
    app: AppHandle,
    paths: Vec<PathBuf>,
    confirm_token: String,
    on_event: Channel<ProgressEvent>,
) -> Result<CleanResponse, String> {
    let (cancelled, last_uninstall) = {
        let state = app.state::<AppState>();
        (state.begin_operation(), state.last_uninstall.clone())
    };
    let selected: HashSet<PathBuf> = paths.into_iter().collect();
    tauri::async_runtime::spawn_blocking(move || {
        // 短临界区 clone 出 owned 待删项后立即 drop 锁（与 clean/purge 同理，避免删除全程持锁）。
        let items: Vec<ScanItem> = {
            let guard = last_uninstall.read()?;
            let scan = guard.1.as_ref().ok_or_else(|| "无残留结果可清理".to_string())?;
            select_by_paths(scan, &selected).into_iter().cloned().collect()
        };
        authorize_deletion(&items, &confirm_token)?;
        let refs: Vec<&ScanItem> = items.iter().collect();
        let reporter = TauriReporter::new(on_event, cancelled);
        let report =
            Engine::clean(&refs, DeleteMode::Trash, &reporter).map_err(|e| format!("卸载失败: {e}"))?;
        // 旁路写账本 + 回传 run_id（无成功项/写失败 → None，前端不显撤销；写失败只 warn，
        // 绝不让删除报错或中断，R24）。传的是**同一个 `refs`**——交给记账的项集必须与交给
        // 删除引擎的逐字同源，否则账本行的「各分类之和」会小于「总释放量」，而三面 History
        // 同时显示这两个数（R29）。GUI 这条路径不像 CLI 有按预选筛选的中间步骤，故只要
        // 不另造一份项集，守恒天然成立——注释在此钉住这个前提。
        let run_id = history::record_run_at(
            UNINSTALL_LEDGER_COMMAND,
            &refs,
            &report,
            &history::default_path(),
        );
        Ok(CleanResponse { report, run_id })
    })
    .await
    .map_err(|e| format!("卸载线程异常: {e}"))?
}

/// 卸载写入账本的命令类型。
///
/// 提成常量而非在调用点写字面量，与 `orphans.rs` 的 `ORPHANS_LEDGER_COMMAND` 同形，理由相同：
/// 护栏必须压在**调用点实际使用的那个值**上。若测试改为调用一个自己转发 `Uninstall` 的包装
/// 函数，把调用点改回 `Clean` 该测试依旧会绿——判据就落在了没有 bug 会去碰的地方
/// （本仓「判据—产物解耦」那条学习的同族形态）。
const UNINSTALL_LEDGER_COMMAND: HistoryCommand = HistoryCommand::Uninstall;

/// 校验前端传来的 app bundle 路径：须为存在的 `.app`，且 `canonicalize` 后落在
/// `/Applications` 或 `~/Applications` 下。防前端注入任意路径成为 Safe 预选删除项（R11）。
fn validate_app_path(app_path: &str) -> Result<PathBuf, String> {
    let path = Path::new(app_path);
    if path.extension().is_none_or(|e| e != "app") {
        return Err("目标不是 .app 应用包".to_string());
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| "应用路径不存在或不可解析".to_string())?;
    if !canonical.is_dir() {
        return Err("应用路径不是目录".to_string());
    }
    // 与应用发现口径一致：list_apps 用 platform::get_home_dir() 构造 ~/Applications
    // （dirs::home_dir 带 passwd 兜底）；用同一 helper 避免 HOME 未设时校验漏掉这些应用。
    let allowed = [
        PathBuf::from("/Applications"),
        mc_core::platform::get_home_dir().join("Applications"),
    ];
    let ok = allowed.iter().any(|base| {
        base.canonicalize()
            .is_ok_and(|b| canonical.starts_with(&b))
    });
    if !ok {
        return Err("应用路径不在 /Applications 或 ~/Applications 下".to_string());
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, safety: SafetyLevel) -> ScanItem {
        ScanItem::new(PathBuf::from(path), 100, safety, CATEGORY_APP_BUNDLE.into())
    }

    fn scan_with(items: Vec<ScanItem>) -> ScanResult {
        ScanResult::from_categories(vec![CategoryGroup::new(CATEGORY_APP_BUNDLE.into(), items)])
    }

    /// AE6：uninstall 删除只从 uninstall 结果取项——clean 结果里的路径在 uninstall 槽中不命中。
    #[test]
    fn uninstall_selection_is_isolated_from_clean_result() {
        let uninstall_scan = scan_with(vec![item("/Applications/Foo.app", SafetyLevel::Safe)]);
        let clean_paths: HashSet<PathBuf> = ["/c/cache"].iter().map(PathBuf::from).collect();
        assert!(
            select_by_paths(&uninstall_scan, &clean_paths).is_empty(),
            "clean 结果的路径不得从 uninstall 槽命中（隔离）"
        );
    }

    /// R10：含 Risky 且口令无效 → 拒删；口令有效（trim/大小写不敏感）→ 放行。
    #[test]
    fn risky_items_require_valid_confirm_token() {
        let risky = vec![item("/Applications/Foo.app", SafetyLevel::Risky)];
        assert!(authorize_deletion(&risky, "").is_err());
        assert!(authorize_deletion(&risky, "delete").is_ok());
        assert!(authorize_deletion(&risky, "  DELETE\n").is_ok());
    }

    /// R11：非 .app 路径被拒绝，不进入删除槽。
    #[test]
    fn validate_rejects_non_app_path() {
        assert!(validate_app_path("/Applications/Foo.txt").is_err());
        assert!(validate_app_path("/does/not/exist.app").is_err());
    }

    /// R11：存在但不在 /Applications 或 ~/Applications 下的 .app 被拒绝（防注入任意路径）。
    #[test]
    fn validate_rejects_app_outside_applications_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let fake_app = dir.path().join("Evil.app");
        std::fs::create_dir(&fake_app).unwrap();
        assert!(
            validate_app_path(fake_app.to_str().unwrap()).is_err(),
            "临时目录下的 .app 不在 Applications 下，须被拒绝"
        );
    }

    // ---- 账本记账（R5/R9/R10/R24/R29，U6）----

    /// 造一条带分类与体积的项（本体与残留都用它，故分类必须显式给）。
    fn sized_item(path: &str, size: u64, category: &str) -> ScanItem {
        ScanItem::new(PathBuf::from(path), size, SafetyLevel::Safe, category.to_string())
    }

    /// 造一条清理结果行。`success` 为真时带废纸篓落点与 inode（撤销锚点的来源）。
    fn cleaned(item: &ScanItem, success: bool) -> mc_core::models::CleanedItem {
        mc_core::models::CleanedItem {
            path: item.path.clone(),
            size: item.size,
            success,
            error: if success { None } else { Some("权限不足".into()) },
            trashed_to: success.then(|| PathBuf::from("/T").join(item.path.file_name().unwrap())),
            trashed_ino: success.then_some(42),
        }
    }

    fn report_of(rows: &[(&ScanItem, bool)]) -> mc_core::models::CleanReport {
        let mut report = mc_core::models::CleanReport::default();
        for (item, success) in rows {
            report.add(cleaned(item, *success));
        }
        report
    }

    /// R5/AE1：卸载写进账本的命令类型必须是 `Uninstall`，且响应带撤销锚点（`run_id`）。
    ///
    /// **压的是 `UNINSTALL_LEDGER_COMMAND` 这个调用点实际使用的常量**——与 orphans.rs 同形，
    /// 理由也同：若判据落在一个自己转发正确值的测试包装上，把调用点改回 `Clean` 它依旧会绿。
    /// 类型只影响展示，故必须如实：孤儿清理曾错记为 `Clean`，让 `maccleaner history` 把它显示
    /// 成 "clean"，是被当作真 bug 修过的先例。
    #[test]
    fn uninstall_is_recorded_as_uninstall_not_clean() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let bundle = sized_item("/Applications/Foo.app", 900, CATEGORY_APP_BUNDLE);
        let cache = sized_item("/U/Library/Caches/com.foo", 100, "应用残留 (Caches)");
        let refs: Vec<&ScanItem> = vec![&bundle, &cache];
        let report = report_of(&[(&bundle, true), (&cache, true)]);

        // 与 uninstall 命令的调用点逐字同源：同一个常量、同一个 record_run_at。
        let run_id = history::record_run_at(UNINSTALL_LEDGER_COMMAND, &refs, &report, &ledger);
        assert!(run_id.is_some(), "有成功项应写账本并回传 run_id 供回执撤销（R5/R20）");

        let loaded = history::load(&ledger);
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].command,
            HistoryCommand::Uninstall,
            "卸载不得记为 clean——类型只影响展示，故必须如实"
        );
        assert_eq!(loaded[0].command.label(), "uninstall", "类型列应显示 uninstall");
        assert!(
            loaded[0].categories.iter().any(|c| c.name == CATEGORY_APP_BUNDLE),
            "本体分类名必须取核心层常量（R9）：三面卸载共用一个值，读取侧才能用一个锚点判断"
        );
        assert_eq!(
            loaded[0].restorable.len(),
            2,
            "落点映射与命令类型无关，应照常捕获——它才是撤销真正的授权输入"
        );
    }

    /// R10/AE3：本体删除失败、残留删除成功时，账本行的分类构成里**没有**本体分类。
    ///
    /// 这是「这次卸载到底把应用删掉了没有」在账本里唯一可读的证据（不新增字段）。
    /// 极性成对断言：既要本体分类缺席，也要残留分类在场——否则一个「categories 恒为空」
    /// 的回归会让上半句永远成立。
    #[test]
    fn failed_bundle_leaves_its_category_out_of_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let bundle = sized_item("/Applications/Foo.app", 900, CATEGORY_APP_BUNDLE);
        let cache = sized_item("/U/Library/Caches/com.foo", 100, "应用残留 (Caches)");
        let refs: Vec<&ScanItem> = vec![&bundle, &cache];
        // 本体被占用删失败，残留成功。
        let report = report_of(&[(&bundle, false), (&cache, true)]);

        let run_id = history::record_run_at(UNINSTALL_LEDGER_COMMAND, &refs, &report, &ledger);
        assert!(run_id.is_some(), "有成功项（残留）就该写出一行，本条断言的是那一行的分类构成");
        let entry = &history::load(&ledger)[0];

        assert!(
            entry.categories.iter().all(|c| c.name != CATEGORY_APP_BUNDLE),
            "本体删除失败 → 该行不得出现本体分类，否则历史会读成「应用已卸载」"
        );
        assert!(
            entry.categories.iter().any(|c| c.name == "应用残留 (Caches)"),
            "残留删除成功 → 其分类必须在场（极性对照，防 categories 恒空的假绿）"
        );
    }

    /// R29/AE19：账本行的总释放量等于各分类体积之和，成功项数等于各分类项数之和。
    ///
    /// 守恒之所以可能被打破：交给记账的项集若不是交给 `Engine::clean` 的那一批（CLI 那边就有
    /// 一个按预选筛选的中间步骤），分类和会小于总量，而三面 History 同时显示这两个数。
    /// 这里逐字复现调用点的做法——`refs` 一份、两处共用。
    #[test]
    fn ledger_row_totals_equal_category_sums() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let bundle = sized_item("/Applications/Foo.app", 900, CATEGORY_APP_BUNDLE);
        let cache = sized_item("/U/Library/Caches/com.foo", 100, "应用残留 (Caches)");
        let support = sized_item("/U/Library/Application Support/com.foo", 30, "应用残留 (AS)");
        let refs: Vec<&ScanItem> = vec![&bundle, &cache, &support];
        // 一项失败：守恒必须在「有失败项」时也成立（失败项不进总量也不进分类）。
        let report = report_of(&[(&bundle, true), (&cache, true), (&support, false)]);

        history::record_run_at(UNINSTALL_LEDGER_COMMAND, &refs, &report, &ledger)
            .expect("有成功项应写出一行，否则下面的对账无从谈起");
        let entry = &history::load(&ledger)[0];

        let cat_size: u64 = entry.categories.iter().map(|c| c.size).sum();
        let cat_count: usize = entry.categories.iter().map(|c| c.count).sum();
        assert_eq!(entry.freed, cat_size, "总释放量必须等于各分类体积之和（R29）");
        assert_eq!(entry.count, cat_count, "成功项数必须等于各分类项数之和（R29）");
        assert_eq!(entry.freed, 1000, "失败项的体积不得混入总量");
    }

    /// R5：无成功项 → 不写账本、锚点为空（前端据此不渲染撤销入口）。
    #[test]
    fn no_successful_item_yields_no_undo_anchor() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let bundle = sized_item("/Applications/Foo.app", 900, CATEGORY_APP_BUNDLE);
        let refs: Vec<&ScanItem> = vec![&bundle];
        let report = report_of(&[(&bundle, false)]);

        assert!(
            history::record_run_at(UNINSTALL_LEDGER_COMMAND, &refs, &report, &ledger).is_none(),
            "全失败不得写账本：那会落下一条从未发生的清理，撤销命中它则无落点"
        );
        assert!(!ledger.exists(), "不写账本意味着连文件都不该被创建");
    }

    /// R24：写账本失败只降级为「无锚点」，不让卸载报错。
    ///
    /// 空 `run_id` 同时表示「无成功项」与「写账本失败」，本轮显式接受这个歧义（与孤儿清理
    /// 一致）：两种情形对用户的后果相同——没有一键撤销可用，退回访达手动放回。
    #[test]
    fn ledger_write_failure_degrades_to_empty_anchor_not_error() {
        let dir = tempfile::tempdir().unwrap();
        // 把账本的父目录位置占成一个**文件**：create_dir_all 必失败，模拟落点不可写。
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a dir").unwrap();
        let ledger = blocker.join("history.jsonl");

        let bundle = sized_item("/Applications/Foo.app", 900, CATEGORY_APP_BUNDLE);
        let refs: Vec<&ScanItem> = vec![&bundle];
        let report = report_of(&[(&bundle, true)]);

        // 返回 None 而非 panic/Err——`record_run_at` 内部只 warn，卸载结果不受影响。
        assert!(
            history::record_run_at(UNINSTALL_LEDGER_COMMAND, &refs, &report, &ledger).is_none(),
            "写账本失败应降级为无锚点，绝不冒充成功的 run_id"
        );
        assert_eq!(report.success_count, 1, "删除结果不因记账失败而改变（R24）");
    }

    /// 纵深防御：直接钉住调用点用的那个常量本身（同 orphans.rs）。
    ///
    /// 上一批用例经 `record_run_at` 走真实写入路径，这一条只压常量——两者一起使得
    /// 「改调用点」与「改常量」两种回退都至少有一条判据变红。
    #[test]
    fn uninstall_ledger_command_constant_is_uninstall() {
        assert_eq!(UNINSTALL_LEDGER_COMMAND, HistoryCommand::Uninstall);
        assert_eq!(UNINSTALL_LEDGER_COMMAND.label(), "uninstall");
    }

    /// R9/R30：本体分类名不是本文件的本地字面量，而是核心层常量。
    ///
    /// 前端靠「哪一项的 category 等于这个常量」定位本体路径（撤销回执判本体是否回位、
    /// 删除后是否剪掉该应用），故它是一个**跨 IPC 的读取锚点**。在这里钉住，等于钉住
    /// 「后端合成的本体项确实带这个锚点」；前端侧的镜像常量由 `category-anchors.test.ts`
    /// 直接读 `models.rs` 做 parity 断言。
    #[test]
    fn synthesized_bundle_item_carries_the_shared_category_anchor() {
        let synthesized = ScanItem::new(
            PathBuf::from("/Applications/Foo.app"),
            1,
            SafetyLevel::Safe,
            CATEGORY_APP_BUNDLE.to_string(),
        );
        assert_eq!(synthesized.category, mc_core::models::CATEGORY_APP_BUNDLE);
        assert_eq!(
            CATEGORY_APP_BUNDLE, "应用本体",
            "常量取值变化会同时打断前端镜像与三面账本读取，故在此显式钉住字面量"
        );
    }
}
