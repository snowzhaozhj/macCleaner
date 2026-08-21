//! 删除执行子系统：确认接受 → 后台废纸篓线程 → 启动清理（Results / 分析器两条发起路径）。
//!
//! `CONFIRM_TOKEN`（type-to-confirm 令牌）与删除线程收敛于此；live 删除先收尾建树再删，
//! 经 `crate::progress::transition_to_sorting` 过渡到 Sorting。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::Receiver;
use mc_core::engine::Engine;
use mc_core::history::{self, HistoryCommand};
use mc_core::models::{CleanReport, DeleteMode, DirNode, SafetyLevel, ScanItem};
use mc_core::progress::{AnalyzeEvent, ProgressEvent, ProgressReporter};
use mc_core::rules::deletion_evidence_for_paths;

use crate::app::{self, ActiveCommand, App, AppState, ConfirmItem, PendingAnalyzerDelete};
use crate::event::EventHandler;
use crate::reporter::TuiReporter;
use mc_core::IncrementalTreeBuilder;
use crate::progress::transition_to_sorting;

/// 含 Risky 项时需输入的确认 token（type-to-confirm，D4）。确认框提示文案复用此常量避免漂移。
pub const CONFIRM_TOKEN: &str = "delete";

/// 把确认项转成交给 `Engine::clean` 的扫描项。
///
/// 存在的唯一理由是**别再合成假元数据**：删除线程曾在内部按 `(路径, 大小)` 造
/// `SafetyLevel::Safe` + 空 category 的 `ScanItem`，而真实的 category/safety/证据文案
/// 一直都在 `ConfirmItem` 里（Results 路径来自 `App::results_delete_list()` 从
/// `scan_result` 的逐字复制）。故修法是**停止拍平**，不是按路径回查规则重新推导。
///
/// 账本的分类聚合只读 `item.category`（`history::HistoryEntry::from_report`），所以这一步
/// 是「账本不含空名分类」（R3）的前置：只有真分类进得来，才谈得上不写空名。
fn scan_items_from_confirm(list: &[ConfirmItem]) -> Vec<ScanItem> {
    list.iter()
        .map(|item| {
            ScanItem::new(item.path.clone(), item.size, item.safety, item.category.clone())
                .with_evidence(item.impact.clone(), item.recovery.clone())
        })
        .collect()
}

/// 分析器删除写账本用的命令类型。
///
/// 它是一个常量而不是从 `app.active_command` 推出来的值，因为那条路在这里恒为 `None`：
/// `progress::transition_to_sorting` 在 finalize 时清空它，而两条分析器删除路径都在那之后。
/// `start_cleaning_from_analyzer` 是三条分析器路径的唯一漏斗，故这个值在那一处使用即够。
const ANALYZER_LEDGER_COMMAND: HistoryCommand = HistoryCommand::Analyze;

/// 本次删除该以哪个命令类型写账本；`None` 表示**显式不记录**。
///
/// 穷尽匹配 `ActiveCommand` 四个变体（刻意不写 `_ =>` 兜底）：新增变体时编译期报错，
/// 强制重新作出"记不记、记成什么"的决定，而不是靠兜底分支静默继承（R5）。
///
/// 四个变体现在全都记录，各自的类型都是可证的：clean/purge 来自
/// `Engine::scan_clean`/`scan_purge`，uninstall 来自 `Engine::scan_uninstall`。
/// **不得把 uninstall/analyze 挂到 `Clean` 上省事**——类型列撒谎在本仓有先例被当真 bug 修过
/// （孤儿清理曾在 CLI 里显示成 clean）。
///
/// `Analyze` 这一支要注意它**不是分析器删除的实际来源**：
/// `progress::transition_to_sorting` 在 finalize 时把 `active_command` 清成 `None`，而两条
/// 分析器删除路径都发生在它之后，故分析器删除实际是以 `None` 抵达这里的——真实来源是
/// `start_cleaning_from_analyzer` 显式传入的常量（那是三条分析器路径的唯一漏斗）。
/// 这一支仍映射到记录，因为它是**可信信号**：留在"不记录"会让任何未来不经漏斗、但
/// `active_command` 确为 `Analyze` 的删除路径静默不记账，等于把本轮消灭的缺口换个形状放回来。
///
/// **`None` 入参必须映射到不记录**，且这不是防御性摆设——它是唯一的不可信来源。显式否掉
/// 「既然分析器就是以 `None` 到达的，那就让 `None` 映射到 `Analyze`」这条捷径：那是 fail-open，
/// 任何未来在清空 `active_command` 后走 Results 删除的路径都会被误记成分析器删除。
fn ledger_command_for(cmd: Option<ActiveCommand>) -> Option<HistoryCommand> {
    match cmd {
        Some(ActiveCommand::Clean) => Some(HistoryCommand::Clean),
        Some(ActiveCommand::Purge) => Some(HistoryCommand::Purge),
        Some(ActiveCommand::Uninstall) => Some(HistoryCommand::Uninstall),
        Some(ActiveCommand::Analyze) => Some(HistoryCommand::Analyze),
        None => None,
    }
}

/// 按 `ledger` 的决定旁路写账本；`None` 即**显式不记录**，直接返回不碰账本。
///
/// 把 `Option` 的判定与写入收在一处，而不是让 `if let Some(..)` 留在删除线程体内：线程体
/// 无法直接测，判定留在那里就意味着"不记录"这条分支只能靠推理相信。收进来之后，
/// 生产路径与测试走的是**同一个**函数——把 command 硬写成字面值、或忽略 `ledger` 一律写入，
/// 两种回退都有判据会红。
///
/// 落点作参数与 `gui/src/commands/orphans.rs:88` 同形：生产传 `history::default_path()`，
/// 测试传 tempdir，故测试跑的是真实写入路径且不污染开发者账本。旁路观测语义由
/// `record_run_at` 保证——无成功项不写（R7）、写失败只 warn 返回 `None` 且绝不 panic（R6）。
fn write_ledger_if_requested(
    ledger: Option<HistoryCommand>,
    items: &[&ScanItem],
    report: &CleanReport,
    ledger_path: &Path,
) -> Option<String> {
    let command = ledger?;
    history::record_run_at(command, items, report, ledger_path)
}

/// 对 Analyze 待删路径重新取核心层证据。批量入口只解析一次内置规则，且未知路径统一为 Risky。
///
/// `category` 取核心层的分析器来源标签：分析器项确实没有规则给的分类，但账本行**刻意不含
/// 任何路径**，各行全靠分类构成承载「这次删了什么」。留空会让账本落下一条无分类无路径、
/// 却带一键撤销按钮的行——用户无法知道自己要往磁盘上放回什么。标签陈述**来源**
/// （这批路径由用户在磁盘分析器里手选），不陈述性质（它们是什么东西是它不知道的事）。
///
/// safety/impact/recovery 仍只来自 `deletion_evidence_for_paths`，未命中路径 fail-closed
/// 为 Risky。**不用** `rules::attributions_for_paths` 回查分类：那个结构体的 safety 字段
/// 未命中时返回 `None` 而非 `Risky`，让账本管线消费它等于给归因开一条通向删除链路的新入口。
pub(crate) fn analyzer_confirm_items(items: &[(PathBuf, u64)]) -> Vec<ConfirmItem> {
    let paths: Vec<PathBuf> = items.iter().map(|(path, _)| path.clone()).collect();
    items
        .iter()
        .zip(deletion_evidence_for_paths(&paths))
        .map(|((path, size), (safety, impact, recovery))| ConfirmItem {
            path: path.clone(),
            size: *size,
            safety,
            category: mc_core::models::CATEGORY_ANALYZER_SELECTION.to_string(),
            impact,
            recovery,
        })
        .collect()
}

/// Analyze 从展示确认到真正执行之间仍可能发生 root marker 变化。执行前重新分类；若某项
/// 从 Safe/Moderate 升级为 Risky 且未在本轮确认框以 Risky 展示，就重新打开强确认。
///
/// 返回 `Some(通过复核的确认项)`——**授权与元数据同一个出口**，让交给删除线程的项在类型上
/// 就是"刚通过这次复核的那一份"，而不是调用方另算一遍的第二份（两份之间只要有一处偏差，
/// 复核看到的与实际删的就不是同一批）。被拒时元数据已存进 `app.confirm_delete` 供重新确认，
/// 故返回 `None`。
fn analyzer_delete_authorized(
    app: &mut App,
    items: &[(PathBuf, u64)],
    confirmed_risky_paths: &HashSet<PathBuf>,
) -> Option<Vec<ConfirmItem>> {
    let refreshed = analyzer_confirm_items(items);
    enforce_analyzer_confirmation(app, refreshed, confirmed_risky_paths)
}

fn enforce_analyzer_confirmation(
    app: &mut App,
    refreshed: Vec<ConfirmItem>,
    confirmed_risky_paths: &HashSet<PathBuf>,
) -> Option<Vec<ConfirmItem>> {
    let has_new_risky = refreshed.iter().any(|item| {
        item.safety == SafetyLevel::Risky && !confirmed_risky_paths.contains(&item.path)
    });
    if has_new_risky {
        app.confirm_delete = Some(refreshed);
        app.confirm_input.clear();
        app.confirm_scroll = 0;
        app.status_message = Some("路径安全状态已变化，请重新确认危险项".into());
        return None;
    }
    Some(refreshed)
}

/// 执行已确认的删除：把确认项交给删除线程。
///
/// 两条路径在此分叉：Results/Scanning 送**带真实元数据**的 `ScanItem`（分类是账本聚合的
/// 唯一来源），三条分析器路径送拍平的 `(路径, 大小)`——那是复核输入与剪树数据源的形状。
pub(crate) fn confirm_accept(
    app: &mut App,
    events: &EventHandler,
    analyze_rx: &mut Option<Receiver<AnalyzeEvent>>,
    tree_builder: &mut Option<IncrementalTreeBuilder>,
    sort_rx: &mut Option<Receiver<DirNode>>,
) {
    let risky_confirmed = app.confirm_input.eq_ignore_ascii_case(CONFIRM_TOKEN);
    app.confirm_input.clear();
    app.confirm_scroll = 0;
    if let Some(list) = app.confirm_delete.take() {
        // 防御性后端闸：即使未来调用方绕过按键层直接调用本函数，Risky 也不能无 token 执行。
        if list.iter().any(|item| item.safety == SafetyLevel::Risky) && !risky_confirmed {
            app.confirm_delete = Some(list);
            return;
        }
        let confirmed_risky_paths: HashSet<PathBuf> = if risky_confirmed {
            list.iter()
                .filter(|item| item.safety == SafetyLevel::Risky)
                .map(|item| item.path.clone())
                .collect()
        } else {
            HashSet::new()
        };
        // Results/Scanning 删除走 `scan_items_from_confirm(&list)`，只有三条分析器分支消费
        // 这份拍平的 (路径, 大小)：它是 `analyzer_delete_authorized` 的复核输入，也是
        // `PendingAnalyzerDelete` 与 `AnalyzerReturn.deleted`（剪树数据源）的形状。故按需构造，
        // 不在 Results 路径上白算一遍——那条路径根本不读它。
        let is_analyzer_delete = matches!(
            app.state,
            AppState::Analyzing { .. } | AppState::AnalyzingLive { .. } | AppState::Sorting
        );
        if !is_analyzer_delete {
            // Scanning 态删除：先收尾扫描——置 cancel_flag 停剩余规则，避免边删边扫的
            // Found 事件混入 Cleaning 态（KTD1）。残留 Found 由 handle_progress 的
            // 非 Scanning 守卫忽略，无需额外排空。
            if matches!(app.state, AppState::Scanning { .. }) {
                app.cancel_flag.store(true, Ordering::Relaxed);
            }
            // 暂存完整待删清单，供 Done 屏计算成功/失败明细与分类小结（KTD6）。
            // 送进删除线程的项必须在 `list` 被 move 进 clean_request 之前构造：它携带
            // 真实 category（账本分类聚合的唯一来源，R3）。
            let scan_items = scan_items_from_confirm(&list);
            app.clean_request = list;
            start_cleaning(app, scan_items, events);
            return;
        }
        let items: Vec<(PathBuf, u64)> = list.iter().map(|i| (i.path.clone(), i.size)).collect();
        // live/Sorting 在后台 finalize 前先复核一次；稳定 Analyzing 没有异步边界，
        // 由 start_cleaning_from_analyzer 在真正启动删除线程前做唯一一次最终复核。
        let before_finalize = matches!(
            app.state,
            AppState::AnalyzingLive { .. } | AppState::Sorting
        );
        if before_finalize
            && analyzer_delete_authorized(app, &items, &confirmed_risky_paths).is_none()
        {
            return;
        }
        // 分析器发起的删除：删后原地留在树内（暂存树剪枝恢复），不像 Results 那样走 Done → 菜单。
        if matches!(app.state, AppState::Analyzing { .. }) {
            app.clean_request = Vec::new();
            // 稳定 Analyzing 态删除：删后原地恢复导航，故 from_live = false（不追加回根层说明）。
            start_cleaning_from_analyzer(app, &items, &confirmed_risky_paths, events, false);
        } else if matches!(app.state, AppState::AnalyzingLive { .. }) {
            // live 态删除（KTD1）：先收尾——停遍历 + finalize 部分树 → Sorting → Analyzing；
            // 暂存待删清单，待 SortDone 在稳定树上执行（见 run_app 的 SortDone 分支）。
            app.clean_request = Vec::new();
            app.pending_analyzer_delete = Some(PendingAnalyzerDelete {
                items,
                confirmed_risky_paths,
            });
            transition_to_sorting(app, analyze_rx, tree_builder, sort_rx);
        } else {
            // 竞态：确认框展示期间扫描自然完成已进入 Sorting（finalize 进行中）。此确认必来自
            // live 态（Sorting 仅由 AnalyzingLive 进入，且 live 删除的 transition 已消费过
            // confirm_delete），故仍属 live 删除——暂存待删让 SortDone 统一在稳定树上执行，
            // 不落入 Results 删除路径（否则违背 R3 且丢弃已排序树，审查条目 #1）。
            app.clean_request = Vec::new();
            app.pending_analyzer_delete = Some(PendingAnalyzerDelete {
                items,
                confirmed_risky_paths,
            });
        }
    }
}

/// 启动后台删除线程，返回句柄供退出路径 join（见 `App::delete_thread`）。
fn spawn_trash_thread(
    items: Vec<ScanItem>,
    ledger: Option<HistoryCommand>,
    events: &EventHandler,
) -> thread::JoinHandle<()> {
    let tx = events.progress_sender();
    let cancel = Arc::new(AtomicBool::new(false));
    thread::spawn(move || {
        let reporter = TuiReporter::new(tx, cancel);
        let refs: Vec<&ScanItem> = items.iter().collect();

        // 与四条扫描线程一致，用 catch_unwind 包裹删除，确保 panic 也回发 Error。
        // 否则 Cleaner::execute 恒返回 Ok 使 panic 成为唯一失败出口，一旦 panic，
        // 主线程收不到 CleaningDone/Error，而 Cleaning 态屏蔽除 Ctrl+C 外全部按键 → 卡死
        // （经分析器删除路径触发时还会连带丢失暂存的整棵树）。Error 分支在 Cleaning 态会转 Done 解卡。
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Engine::clean(&refs, DeleteMode::Trash, &reporter)
        }));
        match result {
            Ok(Ok(report)) => {
                // 旁路写账本：这个 report 是 `trashed_to`/`trashed_ino` 的唯一来源，也就是
                // 账本 `restorable` 映射的唯一来源——原先在此把它丢弃，TUI 的清理因此在
                // `maccleaner history` 里一条都看不到、也永远撤销不了。
                //
                // 两条时序事实决定了这里能做什么、不能做什么：`CleaningDone` 由
                // `Cleaner::execute` 在 `Engine::clean` **内部**就已发出，故此刻主线程可能
                // 已转到 Done、甚至已剪完树。
                // ① 因此写账本不可能干扰 `CleaningDone.deleted_paths` 那条剪树数据流——
                //    它只读线程内 owned 的 report 与 items，不碰 App、不发事件。
                // ② 因此写失败**绝不能**发 `ProgressEvent::Error`：清理本身已经成功并已如实
                //    上报，此时再报错就是把旁路观测的失败呈现成清理失败（违反 R6）。
                //    `record_run_at` 自身即 warn-only 返回 `None`，符合要求。
                //
                // 不额外加第二层 catch_unwind：`record` 返回 `Result` 不 panic，
                // `now_unix_secs`/`gen_run_id` 均用 `map_or` 无 unwrap。
                //
                // `ledger` 原样交给写入函数（含 `None` 的"不记录"决定），使这一句与测试
                // 走同一个判定；返回的 run_id 本轮无人消费，日后 Done 屏要显示它时接的就是这里。
                let _ = write_ledger_if_requested(
                    ledger,
                    &refs,
                    &report,
                    &history::default_path(),
                );
            }
            Ok(Err(e)) => {
                reporter.on_event(ProgressEvent::Error(e.to_string()));
            }
            Err(_) => {
                reporter.on_event(ProgressEvent::Error("删除线程内部错误（panic）".into()));
            }
        }
    })
}

/// 启动清理（Results 页发起）：转入 Cleaning，完成后走 Done → 菜单。
fn start_cleaning(app: &mut App, items: Vec<ScanItem>, events: &EventHandler) {
    if items.is_empty() {
        return;
    }
    let ledger = ledger_command_for(app.active_command);
    app.marked.clear();
    app.state = AppState::Cleaning {
        progress_text: "准备清理...".into(),
    };
    app.delete_thread = Some(spawn_trash_thread(items, ledger, events));
}

/// 启动清理（磁盘分析器发起）：先把当前树与导航暂存到 `analyzer_return`（含待删路径），
/// 再转入 Cleaning 后台删除。完成后由 `CleaningDone` 分支剪除已删节点并**原地返回分析器**，
/// 而非像 Results 那样走 Done → 菜单（修复"删除后莫名退出、整棵树丢失"）。
pub(crate) fn start_cleaning_from_analyzer(
    app: &mut App,
    items: &[(PathBuf, u64)],
    confirmed_risky_paths: &HashSet<PathBuf>,
    events: &EventHandler,
    from_live: bool,
) {
    if items.is_empty() {
        return;
    }
    // live Analyze 需先后台 finalize；这段可能跨越数秒，因此在真正启动删除线程前再复核一次。
    // 复核顺带交回带真 safety/证据的确认项，分类是核心层的分析器来源标签（见
    // `analyzer_confirm_items`）：账本行不含路径，分类构成是「这次删了什么」的唯一线索。
    let Some(authorized) = analyzer_delete_authorized(app, items, confirmed_risky_paths) else {
        return;
    };
    let scan_items = scan_items_from_confirm(&authorized);
    let placeholder = AppState::Cleaning {
        progress_text: "准备清理...".into(),
    };
    if let AppState::Analyzing {
        tree_root,
        nav_path,
        cursor,
        cursor_stack,
    } = std::mem::replace(&mut app.state, placeholder)
    {
        app.analyzer_return = Some(app::AnalyzerReturn {
            tree: tree_root,
            nav_path,
            cursor,
            cursor_stack,
            deleted: items.iter().map(|(p, _)| p.clone()).collect(),
            from_live,
        });
    }
    // 分析器删除的命令类型来自**漏斗常量**，不查 `app.active_command`：
    // `progress::transition_to_sorting` 在 finalize 时已把它清成 `None`，而两条分析器删除
    // 路径都发生在那之后。查它只会得到 `None`（= 不记录），这个函数正是三条分析器路径的
    // 唯一漏斗，故常量放在这里一处即够。
    //
    // 常量而非字面量：护栏必须压在调用点**实际使用的那个值**上（与
    // `gui/src/commands/orphans.rs` 的 `ORPHANS_LEDGER_COMMAND` 同形），否则测一个转发
    // 包装会绿着骗人。`analyzer_ledger_command_differs_from_active_command_lookup` 把
    // "这两条路给出不同答案"钉住——任何改回查 `active_command` 的人都在让分析器静默不记账。
    let ledger = Some(ANALYZER_LEDGER_COMMAND);
    app.marked.clear();
    app.delete_thread = Some(spawn_trash_thread(scan_items, ledger, events));
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::models::CleanReport;

    fn confirm_item(safety: SafetyLevel) -> ConfirmItem {
        ConfirmItem {
            path: PathBuf::from("/unknown/user-data"),
            size: 42,
            safety,
            category: String::new(),
            impact: "可能丢失数据".into(),
            recovery: "从废纸篓恢复".into(),
        }
    }

    #[test]
    fn analyzer_risk_upgrade_reopens_strong_confirmation() {
        let mut app = App::new();
        assert!(enforce_analyzer_confirmation(
            &mut app,
            vec![confirm_item(SafetyLevel::Moderate)],
            &HashSet::new(),
        )
        .is_some());
        assert!(app.confirm_delete.is_none());

        assert!(enforce_analyzer_confirmation(
            &mut app,
            vec![confirm_item(SafetyLevel::Risky)],
            &HashSet::new(),
        )
        .is_none());
        assert!(app.confirm_has_risky(), "升级为 Risky 后必须重新打开强确认");
        assert!(app.status_message.as_deref().is_some_and(|s| s.contains("重新确认")));
    }

    #[test]
    fn analyzer_risky_recheck_accepts_existing_path_authorization() {
        let mut app = App::new();
        let confirmed = HashSet::from([PathBuf::from("/unknown/user-data")]);
        assert!(enforce_analyzer_confirmation(
            &mut app,
            vec![confirm_item(SafetyLevel::Risky)],
            &confirmed,
        )
        .is_some());
        assert!(app.confirm_delete.is_none());
    }

    #[test]
    fn analyzer_risky_authorization_does_not_cover_new_risky_path() {
        let mut app = App::new();
        let first_path = PathBuf::from("/unknown/first");
        let second_path = PathBuf::from("/unknown/second");
        let confirmed = HashSet::from([first_path.clone()]);
        let mut first = confirm_item(SafetyLevel::Risky);
        first.path = first_path;
        let mut second = confirm_item(SafetyLevel::Risky);
        second.path = second_path.clone();

        assert!(enforce_analyzer_confirmation(
            &mut app,
            vec![first, second],
            &confirmed,
        )
        .is_none());
        assert!(
            app.confirm_delete
                .as_ref()
                .is_some_and(|items| items.iter().any(|item| item.path == second_path)),
            "已有 Risky 项的口令不能静默授权后来升级的另一条路径"
        );
    }

    /// 授权通过时交回的必须是**刚复核过的那一份**元数据，而不是丢掉后由调用方另算的第二份。
    /// 两份之间任何偏差都意味着"复核看到的"与"实际删的"不是同一批。
    #[test]
    fn analyzer_authorization_returns_the_items_it_checked() {
        let mut app = App::new();
        let authorized = enforce_analyzer_confirmation(
            &mut app,
            vec![confirm_item(SafetyLevel::Moderate)],
            &HashSet::new(),
        )
        .expect("非 Risky 应直接授权");
        assert_eq!(authorized.len(), 1);
        assert_eq!(authorized[0].path, PathBuf::from("/unknown/user-data"));
        assert_eq!(authorized[0].safety, SafetyLevel::Moderate);
        assert_eq!(authorized[0].impact, "可能丢失数据", "证据文案须原样带出");
    }

    /// U1/R3 前置：Results 路径构造出的 `ScanItem` 必须携带**真实**分类与安全等级。
    ///
    /// 删除线程曾在内部按 `(路径, 大小)` 合成 `SafetyLevel::Safe` + 空 category 的假项，
    /// 照那个现状写账本会产出一条空名分类（`history::from_report` 按 `item.category` 聚合，
    /// 空串照样成为一个 `CategoryStat`），比不写更糟。故此处断言**不接受空 category**。
    #[test]
    fn results_scan_items_carry_real_category_and_safety() {
        let list = vec![
            ConfirmItem {
                path: PathBuf::from("/Users/x/Library/Caches/foo"),
                size: 100,
                safety: SafetyLevel::Safe,
                category: "系统缓存".into(),
                impact: "下次自动重建".into(),
                recovery: "无需恢复".into(),
            },
            ConfirmItem {
                path: PathBuf::from("/Users/x/code/node_modules"),
                size: 200,
                safety: SafetyLevel::Moderate,
                category: "Node.js".into(),
                impact: "需重装依赖".into(),
                recovery: "npm install".into(),
            },
        ];

        let items = scan_items_from_confirm(&list);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].category, "系统缓存");
        assert_eq!(items[0].safety, SafetyLevel::Safe);
        assert_eq!(items[0].size, 100);
        assert_eq!(items[0].impact, "下次自动重建");
        assert_eq!(items[0].recovery, "无需恢复");
        assert_eq!(items[1].category, "Node.js");
        assert_eq!(
            items[1].safety,
            SafetyLevel::Moderate,
            "安全等级须原样带出，不得被合成成 Safe"
        );
        assert!(
            items.iter().all(|i| !i.category.is_empty()),
            "Results 路径不得产出空名分类——它会直接变成账本里的一条空名 CategoryStat"
        );
    }

    /// U1：分析器路径的 safety 必须来自核心层 `deletion_evidence_for_paths`（未匹配规则的
    /// 未知路径 fail-closed 为 `Risky`），而不是被硬写成 `Safe`。
    ///
    /// 曾经的假合成把每一项都标成 `Safe`——那不只是元数据不准，而是让 type-to-confirm 闸门
    /// 依据的等级来自一个凭空的常量。
    #[test]
    fn analyzer_scan_items_carry_fail_closed_safety() {
        let unknown = PathBuf::from("/unknown/user-data-not-in-any-rule");
        let confirmed = analyzer_confirm_items(&[(unknown.clone(), 42)]);
        let items = scan_items_from_confirm(&confirmed);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, unknown);
        assert_eq!(
            items[0].safety,
            SafetyLevel::Risky,
            "未匹配任何规则的路径必须 fail-closed 为 Risky，不得是硬写的 Safe"
        );
        assert!(!items[0].impact.is_empty(), "证据文案应来自核心层而非空串");
        assert_eq!(
            items[0].category,
            mc_core::models::CATEGORY_ANALYZER_SELECTION,
            "分析器项确实没有规则给的分类，但账本行不含路径、全靠分类构成承载「删了什么」，\
             故取核心层的来源标签而非留空——留空会让账本落下一条无分类无路径却带一键撤销的行"
        );
    }

    /// 漏斗常量与「查 `active_command`」给出**不同**答案——这正是那个坑的本质。
    ///
    /// 分析器删除以 `None` 抵达 `ledger_command_for`（`transition_to_sorting` 已清空
    /// `active_command`），故查它恒得「不记录」。任何把 `start_cleaning_from_analyzer`
    /// 改回查 `active_command` 的人都在让分析器静默不记账，而那条改动**不会**让映射测试红。
    /// 这条断言把差异本身钉住，读到它的人能立刻看出为什么漏斗必须用常量。
    #[test]
    fn analyzer_ledger_command_differs_from_active_command_lookup() {
        assert_eq!(ANALYZER_LEDGER_COMMAND, HistoryCommand::Analyze);
        assert_eq!(
            ledger_command_for(None),
            None,
            "分析器删除实际以 None 抵达映射函数"
        );
        assert_ne!(
            Some(ANALYZER_LEDGER_COMMAND),
            ledger_command_for(None),
            "漏斗必须用常量：查 active_command 会得到「不记录」，分析器删除于是一条都不进账本"
        );
    }

    /// 分析器删除写出的账本行带非空分类，且总量守恒。
    ///
    /// 逐字复刻生产路径：分类来自 `analyzer_confirm_items`、命令类型来自漏斗常量、
    /// 写入走 `write_ledger_if_requested`。任一处被改回留空或改回查 `active_command`，这条都会红。
    #[test]
    fn analyzer_delete_writes_ledger_entry_with_provenance_category() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");

        // 未命中任何规则的用户路径——分析器最典型的删除对象。
        let confirmed = analyzer_confirm_items(&[(PathBuf::from("/Users/x/Movies/big.mov"), 900)]);
        let items = scan_items_from_confirm(&confirmed);
        let refs: Vec<&ScanItem> = items.iter().collect();
        let mut report = CleanReport::default();
        report.add(cleaned_ok(&items[0], "/T/big.mov", 77));

        let run_id = write_ledger_if_requested(
            Some(ANALYZER_LEDGER_COMMAND),
            &refs,
            &report,
            &ledger,
        );
        assert!(run_id.is_some(), "分析器删除应写账本并回传 run_id");

        let loaded = mc_core::history::load(&ledger);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].command, HistoryCommand::Analyze, "类型必须是 analyze");
        assert!(
            loaded[0].categories.iter().all(|c| !c.name.is_empty()),
            "不得产出空名分类统计——界面会渲染成一个前导空格加裸体积的行"
        );
        assert_eq!(
            loaded[0].categories[0].name,
            mc_core::models::CATEGORY_ANALYZER_SELECTION
        );
        let sum: u64 = loaded[0].categories.iter().map(|c| c.size).sum();
        assert_eq!(loaded[0].freed, sum, "总释放量必须等于各分类之和");
        assert!(
            !loaded[0].restorable.is_empty(),
            "移废纸篓且捕获到落点的项应产生放回映射"
        );
    }

    #[test]
    fn confirm_accept_cannot_bypass_risky_token() {
        let mut app = App::new();
        app.confirm_delete = Some(vec![confirm_item(SafetyLevel::Risky)]);
        let events = EventHandler::new();

        confirm_accept(&mut app, &events, &mut None, &mut None, &mut None);

        assert!(app.confirm_has_risky(), "直接调用 confirm_accept 也不能绕过 token");
        assert!(matches!(app.state, AppState::Menu), "未授权时不得进入 Cleaning");
    }

    // ---- U2：账本写入 ----

    fn ledger_item(path: &str, size: u64, category: &str) -> ScanItem {
        ScanItem::new(PathBuf::from(path), size, SafetyLevel::Safe, category.into())
    }

    /// 构造一条成功项（带成对的落点 + inode，即可确定性撤销的形态）。
    fn cleaned_ok(item: &ScanItem, trashed: &str, ino: u64) -> mc_core::models::CleanedItem {
        mc_core::models::CleanedItem {
            path: item.path.clone(),
            size: item.size,
            success: true,
            error: None,
            trashed_to: Some(PathBuf::from(trashed)),
            trashed_ino: Some(ino),
        }
    }

    /// R5 的防漂移锚点：直接压**真实调用点用的那个映射函数**。
    ///
    /// 两条调用点（`start_cleaning` / `start_cleaning_from_analyzer`）都走它，故改这个映射
    /// 必然改变真实行为——不会出现"改了调用点测试依旧绿"（`orphans.rs:165` 记录的教训）。
    #[test]
    fn ledger_command_mapping_is_exhaustive_and_honest() {
        assert_eq!(
            ledger_command_for(Some(ActiveCommand::Clean)),
            Some(HistoryCommand::Clean)
        );
        assert_eq!(
            ledger_command_for(Some(ActiveCommand::Purge)),
            Some(HistoryCommand::Purge)
        );
        assert_eq!(
            ledger_command_for(Some(ActiveCommand::Uninstall)),
            Some(HistoryCommand::Uninstall),
            "卸载记为 uninstall，不借用 clean 冒充——类型列撒谎有先例被当真 bug 修过"
        );
        assert_eq!(
            ledger_command_for(Some(ActiveCommand::Analyze)),
            Some(HistoryCommand::Analyze),
            "分析器是可信信号：留在不记录会让未来不经漏斗、但 active_command 确为 Analyze \
             的路径静默不记账，把缺口换个形状放回来"
        );
        assert_eq!(
            ledger_command_for(None),
            None,
            "None 是唯一的不可信来源，必须 fail-closed。分析器删除的真实来源是漏斗常量，\
             不是这一支——transition_to_sorting 已在它之前清空 active_command"
        );
    }

    /// R1/R3/R4：clean 写入的条目类型为 clean、分类名真实、可撤销映射非空。
    #[test]
    fn clean_delete_writes_ledger_entry_with_real_categories() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");

        let cache = ledger_item("/Users/x/Library/Caches/foo", 100, "系统缓存");
        let browser = ledger_item("/Users/x/Library/Caches/bar", 250, "浏览器缓存");
        let mut report = CleanReport::default();
        report.add(cleaned_ok(&cache, "/T/foo", 11));
        report.add(cleaned_ok(&browser, "/T/bar", 22));

        // 逐字复刻生产路径：命令类型来自 `ledger_command_for`（不手写 `Some(Clean)`），
        // 写入走 `write_ledger_if_requested`。任一处被改回硬编码，这条都会红。
        let ledger_cmd = ledger_command_for(Some(ActiveCommand::Clean));
        let run_id = write_ledger_if_requested(ledger_cmd, &[&cache, &browser], &report, &ledger);
        assert!(run_id.is_some(), "有成功项应写账本并回传 run_id");

        let loaded = history::load(&ledger);
        assert_eq!(loaded.len(), 1);
        let entry = &loaded[0];
        assert_eq!(entry.command.label(), "clean", "CLI 类型列应显示 clean");
        assert_eq!(entry.freed, 350);
        assert_eq!(entry.count, 2);

        // 分类聚合取自扫描时的真实规则分类。
        let names: Vec<&str> = entry.categories.iter().map(|c| c.name.as_str()).collect();
        assert!(names.contains(&"系统缓存"), "分类名应为真实规则分类，实际: {names:?}");
        assert!(names.contains(&"浏览器缓存"));
        let cache_stat = entry
            .categories
            .iter()
            .find(|c| c.name == "系统缓存")
            .unwrap();
        assert_eq!(cache_stat.size, 100);
        assert_eq!(cache_stat.count, 1);

        // R3 的**负向**断言：只断言"含某分类名"挡不住空名分类与它同时存在。空名分类恰是本轮
        // 要消灭的那个具体缺陷（假 `ScanItem` 的空 category 会被 `from_report` 原样聚合成一条
        // `name: ""` 的 `CategoryStat`，不是被丢弃）。放在这个双分类夹具上比单独起一个更强。
        assert!(
            entry.categories.iter().all(|c| !c.name.is_empty()),
            "账本不得含空名分类，实际: {:?}",
            entry.categories
        );

        // R4：可撤销映射非空——这是"TUI 清理可被 undo"的直接证据。
        assert_eq!(
            entry.restorable.len(),
            2,
            "两个成功项都带成对落点+inode，应各产出一条可恢复映射"
        );
    }

    /// R2：purge 写入的类型必须是 purge，不能被硬写成 clean。
    #[test]
    fn purge_delete_writes_purge_typed_entry() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");

        let target = ledger_item("/Users/x/code/target", 900, "Rust");
        let mut report = CleanReport::default();
        report.add(cleaned_ok(&target, "/T/target", 33));

        let ledger_cmd = ledger_command_for(Some(ActiveCommand::Purge));
        let _ = write_ledger_if_requested(ledger_cmd, &[&target], &report, &ledger);

        let loaded = history::load(&ledger);
        assert_eq!(loaded[0].command, HistoryCommand::Purge);
        assert_eq!(loaded[0].command.label(), "purge");
    }

    /// R5 的行为侧判据：不记录的命令类型**真的一行都不写**。
    ///
    /// `ledger_command_mapping_is_exhaustive_and_honest` 压的是映射返回值，这条压的是
    /// "拿着那个 `None` 去走写入路径会发生什么"——两者一起，把"映射说不记"与"于是确实没记"
    /// 都钉住。否则只要有人把写入函数改成忽略 `ledger` 一律写入，前者照旧绿。
    ///
    /// 覆盖补齐后 `None` 是**唯一**的不记录来源（四个 `ActiveCommand` 变体全都记录），
    /// 故样本只剩它一个。下面 `recording_commands_all_write_their_own_type` 是它的反向：
    /// 没有那条，本条会退化成"什么都不写也能绿"。
    #[test]
    fn non_recording_commands_write_nothing() {
        let target = ledger_item("/Users/x/anything", 100, "系统缓存");
        let mut report = CleanReport::default();
        report.add(cleaned_ok(&target, "/T/anything", 44));

        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let ledger_cmd = ledger_command_for(None);

        let run_id = write_ledger_if_requested(ledger_cmd, &[&target], &report, &ledger);

        assert!(run_id.is_none(), "None 来源不该写账本，故不该有 run_id");
        assert!(
            !ledger.exists(),
            "None 来源不该写账本，账本文件不该被创建（即便本次删除有成功项）"
        );
    }

    /// 上一条的反向：四个可信来源各自写出**自己的**类型。
    ///
    /// 没有这一条，"不记录的真的没记"可以靠"写入函数什么都不写"满足。有了它，
    /// 任何把某个变体悄悄改回不记录、或把它们混记成同一类型的改动都会红。
    #[test]
    fn recording_commands_all_write_their_own_type() {
        let target = ledger_item("/Users/x/anything", 100, "系统缓存");
        let mut report = CleanReport::default();
        report.add(cleaned_ok(&target, "/T/anything", 44));

        for (cmd, expected) in [
            (ActiveCommand::Clean, HistoryCommand::Clean),
            (ActiveCommand::Purge, HistoryCommand::Purge),
            (ActiveCommand::Uninstall, HistoryCommand::Uninstall),
            (ActiveCommand::Analyze, HistoryCommand::Analyze),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ledger = dir.path().join("history.jsonl");
            let ledger_cmd = ledger_command_for(Some(cmd));

            let run_id = write_ledger_if_requested(ledger_cmd, &[&target], &report, &ledger);
            assert!(run_id.is_some(), "{cmd:?} 应写账本并回传 run_id");

            let loaded = mc_core::history::load(&ledger);
            assert_eq!(loaded.len(), 1, "{cmd:?} 应恰好写一条");
            assert_eq!(
                loaded[0].command, expected,
                "{cmd:?} 必须记成自己的类型，不得混记"
            );
        }
    }

    // 「落点与 inode 缺一不产映射」与「无成功项不写」两条，`mc_core::history` 自己的用例已逐条
    // 覆盖（`from_report_builds_restorable_only_from_successful_captured_items` 的 d 项、
    // `record_run_at_writes_nothing_when_no_item_succeeded`）。TUI 侧只是把 command 与落点
    // 交给它，在此照抄一遍等于替 core 重测它自己的不变量，故不重复（简化评审发现）。
    // 下面这条相反：core 没有"落点不可写"的用例，是真新增覆盖。

    /// R6：账本落点不可写时，写入函数只是返回 `None`——不 panic、不返回 Err、不发事件。
    ///
    /// 落点指向一个**已存在的普通文件**下的子路径，使 `create_dir_all` 必然失败。
    #[test]
    fn unwritable_ledger_degrades_silently() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        // 父路径是个文件，create_dir_all 无法建出目录。
        let ledger = blocker.join("history.jsonl");

        let item = ledger_item("/Users/x/Library/Caches/foo", 100, "系统缓存");
        let mut report = CleanReport::default();
        report.add(cleaned_ok(&item, "/T/foo", 11));

        let ledger_cmd = ledger_command_for(Some(ActiveCommand::Clean));
        let run_id = write_ledger_if_requested(ledger_cmd, &[&item], &report, &ledger);

        assert!(
            run_id.is_none(),
            "写失败应优雅降级为 None（清理本身已成功，不得呈现为清理失败）"
        );
        assert!(!ledger.exists());
    }
}
