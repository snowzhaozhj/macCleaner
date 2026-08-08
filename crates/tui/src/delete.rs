//! 删除执行子系统：确认接受 → 后台废纸篓线程 → 启动清理（Results / 分析器两条发起路径）。
//!
//! `CONFIRM_TOKEN`（type-to-confirm 令牌）与删除线程收敛于此；live 删除先收尾建树再删，
//! 经 `crate::progress::transition_to_sorting` 过渡到 Sorting。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::Receiver;
use mc_core::engine::Engine;
use mc_core::models::{DeleteMode, DirNode, SafetyLevel, ScanItem};
use mc_core::progress::{AnalyzeEvent, ProgressEvent, ProgressReporter};
use mc_core::rules::deletion_evidence_for_paths;

use crate::app::{self, App, AppState, ConfirmItem, PendingAnalyzerDelete};
use crate::event::EventHandler;
use crate::reporter::TuiReporter;
use mc_core::IncrementalTreeBuilder;
use crate::progress::transition_to_sorting;

/// 后台删除线程：把 (路径, 大小) 清单移入废纸篓，完成后 send `CleaningDone`。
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

/// 对 Analyze 待删路径重新取核心层证据。批量入口只解析一次内置规则，且未知路径统一为 Risky。
pub(crate) fn analyzer_confirm_items(items: &[(PathBuf, u64)]) -> Vec<ConfirmItem> {
    let paths: Vec<PathBuf> = items.iter().map(|(path, _)| path.clone()).collect();
    items
        .iter()
        .zip(deletion_evidence_for_paths(&paths))
        .map(|((path, size), (safety, impact, recovery))| ConfirmItem {
            path: path.clone(),
            size: *size,
            safety,
            category: String::new(),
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

/// 执行已确认的删除：把确认项映射回 (path, size) 交给删除线程（KTD8：线程签名不变）。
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
        // 分析器发起的删除：删后原地留在树内（暂存树剪枝恢复）；其余（Results）：删后走 Done → 菜单。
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
        } else if matches!(app.state, AppState::Sorting) {
            // 竞态：确认框展示期间扫描自然完成已进入 Sorting（finalize 进行中）。此确认必来自
            // live 态（Sorting 仅由 AnalyzingLive 进入，且 live 删除的 transition 已消费过
            // confirm_delete），故仍属 live 删除——暂存待删让 SortDone 统一在稳定树上执行，
            // 不落入 Results 删除路径（否则违背 R3 且丢弃已排序树，审查条目 #1）。
            app.clean_request = Vec::new();
            app.pending_analyzer_delete = Some(PendingAnalyzerDelete {
                items,
                confirmed_risky_paths,
            });
        } else {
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
        }
    }
}

fn spawn_trash_thread(items: Vec<ScanItem>, events: &EventHandler) {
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
            Ok(Ok(_report)) => {}
            Ok(Err(e)) => {
                reporter.on_event(ProgressEvent::Error(e.to_string()));
            }
            Err(_) => {
                reporter.on_event(ProgressEvent::Error("删除线程内部错误（panic）".into()));
            }
        }
    });
}

/// 启动清理（Results 页发起）：转入 Cleaning，完成后走 Done → 菜单。
fn start_cleaning(app: &mut App, items: Vec<ScanItem>, events: &EventHandler) {
    if items.is_empty() {
        return;
    }
    app.marked.clear();
    app.state = AppState::Cleaning {
        progress_text: "准备清理...".into(),
    };
    spawn_trash_thread(items, events);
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
    // 复核顺带交回带真 safety/证据的确认项：分析器项无规则分类，category 留空——空在这里是
    // **准确**的（它确实没有规则分类），而不是被拍平丢掉的假值；且本轮分析器删除不写账本
    // （KTD1，见 `ledger_command_for`），故这个空 category 不会流进任何账本条目。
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
    app.marked.clear();
    spawn_trash_thread(scan_items, events);
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(
            items[0].category.is_empty(),
            "分析器项确实无规则分类，空在这里是准确的——且它不写账本（KTD1）"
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
}
