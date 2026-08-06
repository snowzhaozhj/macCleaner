//! macCleaner GUI（Tauri 后端）。进程内直接复用 `mc-core` 引擎，
//! 前端经 `ipc::Channel` 收流式进度、经 `invoke` 触发命令与取消。
//!
//! 分层见 `docs/plans/2026-07-07-014-feat-gui-mvp-scope-plan.md`：
//! commands（命令层）· reporter（`ProgressReporter` → `ipc::Channel` 适配）·
//! 取消用 managed `Arc<AtomicBool>`（KTD-5）。

pub mod commands;
pub mod reporter;
pub mod slot;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use mc_core::models::{DirNode, ScanResult};

use crate::slot::VersionedSlot;

/// 应用共享状态（Tauri managed state）。
/// 命令进入阻塞闭包前克隆其中的 `Arc`（KTD-5：async 命令不可持有 `State<'_,_>` 借用）。
pub struct AppState {
    /// **当前操作**的取消标志。每条命令入口经 `begin_operation` 安装一个全新 flag：
    /// 旧操作仍持有自己那份 `Arc`，不会被后续命令「反取消」（R-review：修共享 flag 反取消）。
    /// `cancel_scan` 只对**当前** flag 置位；各操作的 reporter 持有各自 flag 读 `is_cancelled`。
    pub cancel: Mutex<Arc<AtomicBool>>,
    /// **当前分析**的取消 flag，与 `cancel` 并存。`cancel` 是「最近启动的那个操作」，
    /// 会被任何后续命令的 `begin_operation` 换掉；analyze 另存一份使其取消可定向寻址
    /// （KTD8，见 `begin_analyze` / `request_cancel_analyze`）。`None` 表示本会话尚未分析过。
    pub analyze_cancel: Mutex<Option<Arc<AtomicBool>>>,
    /// 最近一次 clean 扫描结果，供 `clean` 按路径精确取项（避免前端回传完整 `ScanItem`）。
    /// `VersionedSlot`：扫描乱序完成时旧代次不覆盖新结果（见 `slot.rs`）。
    pub last_scan: VersionedSlot<ScanResult>,
    /// 最近一次 purge 扫描结果，独立于 `last_scan`（KTD2：clean/purge 隔离，
    /// 切 tab 或交替扫描时删除不会误取另一路径的项）。
    pub last_purge: VersionedSlot<ScanResult>,
    /// 最近一次 uninstall 残留审查结果（app bundle + 残留），独立槽（KTD4：与 clean/purge
    /// 隔离，切 tab 或交替操作时删除不会误取另一路径的项）。
    pub last_uninstall: VersionedSlot<ScanResult>,
    /// 最近一次 analyze 树，供 `delete_marked` 按标记路径收集 (path, size)。
    pub last_analyze: VersionedSlot<DirNode>,
    /// 最近一次 orphans 反向扫描结果，独立槽（KTD3：与 clean/purge/uninstall 隔离，
    /// 切 tab 或交替操作时删除不会误取另一路径的项）。
    pub last_orphans: VersionedSlot<ScanResult>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            analyze_cancel: Mutex::new(None),
            last_scan: VersionedSlot::default(),
            last_purge: VersionedSlot::default(),
            last_uninstall: VersionedSlot::default(),
            last_analyze: VersionedSlot::default(),
            last_orphans: VersionedSlot::default(),
        }
    }
}

impl AppState {
    /// 为一次新操作安装并返回全新取消 flag。旧 flag 被替换但旧操作仍持有其 `Arc`，
    /// 故后续命令启动不会「反取消」仍在收尾的旧操作。锁毒化无害（仅守护一个 `Arc`），恢复即用。
    pub fn begin_operation(&self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        *self.cancel.lock().unwrap_or_else(PoisonError::into_inner) = flag.clone();
        flag
    }

    /// 为一次新分析安装并返回取消 flag，同时**额外**记入 analyze 专用槽。
    ///
    /// 只用 `cancel` 单槽时，analyze 的取消是不可寻址的：analyzing 期任何命令
    /// （`delete_marked`、切 tab 后的 `scan_clean`/`scan_purge`/…）调 `begin_operation`
    /// 都会整体换掉 `cancel`，而 `request_cancel` 只对**当前** flag 置位。后果是取消按钮
    /// 变成哑按钮，且用户那一下取消实际取消了另一个操作。故 analyze 的 flag 另存一份，
    /// 由 `request_cancel_analyze` 定向置位（KTD8）。仍写 `cancel` 是为了不回退
    /// `cancel_scan` 对刚启动的分析的既有行为。
    pub fn begin_analyze(&self) -> Arc<AtomicBool> {
        let flag = self.begin_operation();
        *self.analyze_cancel.lock().unwrap_or_else(PoisonError::into_inner) = Some(flag.clone());
        flag
    }

    /// 对**当前**操作的取消 flag 置位（`cancel_scan` 用）。
    pub fn request_cancel(&self) {
        self.cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .store(true, Ordering::Relaxed);
    }

    /// 定向取消当前分析，不受其它命令启动的影响。返回是否确有分析 flag 可置位。
    pub fn request_cancel_analyze(&self) -> bool {
        let guard = self.analyze_cancel.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_ref() {
            Some(flag) => {
                flag.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            commands::clean::scan_clean,
            commands::clean::clean,
            commands::clean::cancel_scan,
            commands::purge::scan_purge,
            commands::purge::purge,
            commands::uninstall::scan_uninstall,
            commands::uninstall::resolve_leftovers,
            commands::uninstall::uninstall,
            commands::analyze::analyze,
            commands::analyze::cancel_analyze,
            commands::analyze::classify_marked,
            commands::analyze::attribute_nodes,
            commands::analyze::large_files,
            commands::analyze::delete_marked,
            commands::orphans::scan_orphans,
            commands::orphans::clean_orphans,
            commands::history::list_history,
            commands::history::probe_run,
            commands::history::probe_runs,
            commands::permission::check_fda,
            commands::permission::open_fda_settings,
            commands::trash::open_trash,
            commands::undo::undo,
            commands::reveal::reveal_in_finder,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod app_state_tests {
    use super::AppState;
    use std::sync::atomic::Ordering;

    /// 取消寻址：analyze 启动后另一条命令 `begin_operation` 顶掉共享槽，
    /// `request_cancel_analyze` 仍须命中 analyze 自己的 flag。
    ///
    /// 这是本轮新护栏。缺它时 analyzing 期切 tab 触发任何扫描，取消按钮就变成哑按钮，
    /// 且用户那一下取消实际取消了另一个操作（KTD8）。
    #[test]
    fn analyze_cancel_survives_another_operation_taking_the_shared_slot() {
        let state = AppState::default();
        let analyze_flag = state.begin_analyze();
        // 另一条命令启动（切 tab 后的扫描、delete_marked 等）：共享槽被换掉。
        let other_flag = state.begin_operation();

        assert!(state.request_cancel_analyze(), "有分析在跑时须报告已请求取消");
        assert!(
            analyze_flag.load(Ordering::Relaxed),
            "analyze 的 flag 必须被置位——否则取消按钮是哑的"
        );
        assert!(
            !other_flag.load(Ordering::Relaxed),
            "定向取消不得波及另一个操作——它是用户没有要求取消的那个"
        );
    }

    /// `cancel_scan` 的既有行为不回退：它仍对「最近启动的那个操作」置位。
    /// `begin_analyze` 同时写共享槽正是为此。
    #[test]
    fn shared_cancel_still_reaches_the_most_recent_operation() {
        let state = AppState::default();
        let analyze_flag = state.begin_analyze();
        state.request_cancel();
        assert!(
            analyze_flag.load(Ordering::Relaxed),
            "刚启动的分析仍应能被 cancel_scan 取消（不回退既有行为）"
        );
    }

    /// 本会话尚未分析过时，定向取消须诚实报告无事可取消，而非静默成功。
    #[test]
    fn analyze_cancel_reports_when_no_analysis_is_running() {
        let state = AppState::default();
        assert!(!state.request_cancel_analyze(), "从未分析过时应报告无分析可取消");
    }

    /// 第二轮分析领新 flag 后，定向取消命中的是新一轮，不是已结束的上一轮。
    #[test]
    fn analyze_cancel_targets_the_current_run_not_a_finished_one() {
        let state = AppState::default();
        let first = state.begin_analyze();
        let second = state.begin_analyze();
        assert!(state.request_cancel_analyze());
        assert!(second.load(Ordering::Relaxed), "当前一轮须被取消");
        assert!(!first.load(Ordering::Relaxed), "已结束的上一轮不应被反取消");
    }
}
