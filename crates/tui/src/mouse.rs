//! 鼠标/触控板事件处理：滚轮步进 + 左键点击定位/标记。
//!
//! 与渲染同源做命中测试（重跑纯布局函数），故重度依赖 `crate::ui::chrome` 的布局辅助。
//! 共享符号 `toggle_marked` / `resolve_nav_node` / `CONFIRM_ROWS_PER_ITEM` 保留在 `crate` 根。

use std::path::PathBuf;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::analyzer_ops;
use crate::app::{App, AppState, FlatRow};
use crate::{resolve_nav_node, toggle_marked, CONFIRM_ROWS_PER_ITEM};

/// 滚轮/触控板单次滚动移动的行数（固定步进，跨终端一致，取代终端惯性放大导致的"飞行"）。
const MOUSE_SCROLL_STEP: usize = 3;

/// 处理鼠标事件：滚轮步进 + 左键点击（定位光标 + 切换标记）。
///
/// `term_area` 为事件时的终端全区，用于重算与渲染同源的 list 布局做命中测试
/// （渲染函数签名为 `&App` 不可变，改成 `&mut` 过度侵入，故按当前尺寸重跑纯布局函数）。
pub(crate) fn handle_mouse(app: &mut App, mouse: MouseEvent, term_area: Rect) {
    // Cleaning / Undoing 吞掉所有鼠标（对齐键盘侧的"进行中不响应"守卫）。
    //
    // `Undoing` 必须列在这里：键盘侧已按 R16 拦住 q/Esc，但鼠标是另一个入口——滚轮/点击
    // 若透传下去会在文件移动期间改变界面状态。只锁键盘等于只锁一半入口，与大文件面板当年
    // 那个"鼠标点击穿透只读覆盖层"是同一形态的缺陷。
    if matches!(app.state, AppState::Cleaning { .. } | AppState::Undoing { .. }) {
        return;
    }
    // 删除确认覆盖层：仅滚轮调 confirm_scroll，点击忽略（type-to-confirm 保持键盘）。
    if app.confirm_delete.is_some() {
        let cap = app
            .confirm_delete
            .as_ref()
            .map_or(0, Vec::len)
            .saturating_mul(CONFIRM_ROWS_PER_ITEM);
        match mouse.kind {
            MouseEventKind::ScrollDown => {
                app.confirm_scroll = (app.confirm_scroll + MOUSE_SCROLL_STEP).min(cap);
            }
            MouseEventKind::ScrollUp => {
                app.confirm_scroll = app.confirm_scroll.saturating_sub(MOUSE_SCROLL_STEP);
            }
            _ => {}
        }
        return;
    }
    // 帮助/过滤/大文件覆盖层：忽略鼠标，保持键盘语义。
    //
    // 大文件面板必须列在这里：它是**只读**面板，而下层 analyzer 列表的左键点击会 toggle 标记
    // （`mouse_click` → `toggle_marked`，与键盘标记共用同一条路径）。只在按键分发处拦截等于
    // 只锁住一半入口——鼠标点击会穿透覆盖层去标记它下面那一行，只读边界从鼠标侧漏空。
    if app.show_help || app.filter_active || app.large_files.is_some() {
        return;
    }

    match mouse.kind {
        MouseEventKind::ScrollDown => mouse_scroll(app, true),
        MouseEventKind::ScrollUp => mouse_scroll(app, false),
        MouseEventKind::Down(MouseButton::Left) => {
            mouse_click(app, term_area, mouse.column, mouse.row);
        }
        _ => {}
    }
}

/// 对显示序/存储序光标做步进 clamp；返回是否有变化（供 Live 置 `user_navigated`）。
pub(crate) fn scroll_cursor(cursor: &mut usize, len: usize, down: bool) -> bool {
    if len == 0 {
        return false;
    }
    let new = if down {
        (*cursor + MOUSE_SCROLL_STEP).min(len - 1)
    } else {
        cursor.saturating_sub(MOUSE_SCROLL_STEP)
    };
    let changed = new != *cursor;
    *cursor = new;
    changed
}

/// 滚轮移动光标（按当前状态）。语义与键盘方向键一致（含 clamp / 分隔行跳过）。
fn mouse_scroll(app: &mut App, down: bool) {
    // Results/Scanning 复用既有翻页方法（含分隔行跳过 + clamp，且每次只 build 一次 flat_rows，
    // 避免逐行 move ×N 重复重建）——需整体 `&mut app`，故先用 matches! 判定（不持借用）再处理，
    // 避免与下方 `&mut app.state` 借用冲突。
    if matches!(app.state, AppState::Results | AppState::Scanning { .. }) {
        if down {
            app.move_cursor_page_down(MOUSE_SCROLL_STEP);
        } else {
            app.move_cursor_page_up(MOUSE_SCROLL_STEP);
        }
        return;
    }
    // History 列表滚轮：只改显示坐标（与键盘 j/k 同一条 clamp 路径），不解析 run_id、
    // 不触发探测——滚动是纯导航。
    if matches!(app.state, AppState::History) {
        if down {
            crate::history::cursor_down(app, MOUSE_SCROLL_STEP);
        } else {
            crate::history::cursor_up(app, MOUSE_SCROLL_STEP);
        }
        return;
    }
    match &mut app.state {
        AppState::Analyzing {
            tree_root,
            nav_path,
            cursor,
            ..
        } => {
            let len = resolve_nav_node(tree_root, nav_path).children.len();
            scroll_cursor(cursor, len, down);
        }
        AppState::AnalyzingLive {
            tree_root,
            nav_path,
            cursor,
            user_navigated,
            pinned_path,
            ..
        } => {
            let node = resolve_nav_node(tree_root, nav_path);
            let len = node.children.len();
            // 滚轮与键盘同款（KTD2）：先同步为有效光标再步进，否则钉住时滚一格会跳两格。
            analyzer_ops::sync_cursor_to_pin(&node.children, pinned_path.as_ref(), cursor);
            if scroll_cursor(cursor, len, down) {
                analyzer_ops::note_manual_nav(user_navigated, pinned_path);
            }
        }
        _ => {}
    }
}

/// 命中测试：全局 (col,row) → 列表数据的显示序索引。边框/区域外/超出数据 → None。
/// `cursor`/`total` 用于复算与渲染**同源**的 `window_start`（`chrome::window_start`），
/// 保证"点击落在第几行"与"实际画在第几行"一致。
pub(crate) fn hit_row(list_area: Rect, col: u16, row: u16, cursor: usize, total: usize) -> Option<usize> {
    if total == 0 {
        return None;
    }
    // 水平：落在列表区域外忽略（不细分列，整行选中）。
    if col < list_area.x || col >= list_area.x.saturating_add(list_area.width) {
        return None;
    }
    // 垂直：排除上下边框（各 1 行）。
    let top = list_area.y;
    let bottom = list_area.y.saturating_add(list_area.height.saturating_sub(1));
    if row <= top || row >= bottom {
        return None;
    }
    let visible_height = crate::ui::chrome::list_visible_height(list_area);
    if visible_height == 0 {
        return None;
    }
    let cursor = cursor.min(total - 1);
    let window_start = crate::ui::chrome::window_start(cursor, visible_height);
    let visible_row = (row - top - 1) as usize;
    let idx = window_start + visible_row;
    // 点击落在最后一项之后的空白区（idx>=total）视为 no-op。
    if idx < total {
        Some(idx)
    } else {
        None
    }
}

/// 左键点击：命中测试定位到项 → 移动光标 + 切换标记（分隔行/区域外 no-op）。
fn mouse_click(app: &mut App, term_area: Rect, col: u16, row: u16) {
    let [_, body, _] = crate::ui::chrome::three_row_layout(term_area);

    // History：点击**只移动显示光标**，不展开、不探测、更不撤销。
    //
    // 与 Results 的点击语义（移光标 + 切换标记）刻意不同：那边标记是可逆的纯 UI 状态，
    // 而这里"展开"会发起后台探测、"撤销"会移动文件。恢复动作只经键盘 `u`，且还要过
    // `start_undo_at_cursor` 的展开 + 探测确认三道前置——鼠标不是第二条授权路径。
    if matches!(app.state, AppState::History) {
        let list_area = crate::ui::history::split_body(body).0;
        let (cursor, total) = app
            .history
            .as_ref()
            .map_or((0, 0), |v| (v.cursor, v.len()));
        if let Some(idx) = hit_row(list_area, col, row, cursor, total) {
            if let Some(view) = app.history.as_mut() {
                view.cursor = idx;
                view.clamp_cursor();
            }
        }
        return;
    }

    // Results/Scanning：走 flat_rows + toggle_selection（需整体 &mut app，用 matches! 判分支）。
    if matches!(app.state, AppState::Results | AppState::Scanning { .. }) {
        // Results 与 Scanning 现已同源渲染：body 均再分列表+详情，故命中测试必须用同一
        // split_body 复算出的 list_area（与渲染同源）——否则详情面板占据的高度会让
        // 可见行数/滚动窗口错配，点击行→索引映射错位（点详情区还会误标项）。
        let list_area = crate::ui::results::split_body(body).0;
        let flat_rows = app.build_flat_rows();
        if let Some(idx) = hit_row(list_area, col, row, app.result_cursor, flat_rows.len()) {
            if let Some(fr) = flat_rows.get(idx) {
                if matches!(fr, FlatRow::Separator { .. }) {
                    return; // 分隔行不可选
                }
                let fr = fr.clone();
                app.result_cursor = idx;
                app.toggle_selection(&fr);
            }
        }
        return;
    }

    // Analyzer/Live：命中后先 clone path（结束对 tree_root 的借用）再改 marked。
    let clicked_path: Option<PathBuf> = match &mut app.state {
        AppState::Analyzing {
            tree_root,
            nav_path,
            cursor,
            ..
        } => {
            let node = resolve_nav_node(tree_root, nav_path);
            let total = node.children.len();
            if let Some(idx) = hit_row(body, col, row, *cursor, total) {
                node.children.get(idx).map(|c| {
                    let p = c.path.clone();
                    *cursor = idx;
                    p
                })
            } else {
                None
            }
        }
        AppState::AnalyzingLive {
            tree_root,
            nav_path,
            cursor,
            user_navigated,
            pinned_path,
            ..
        } => {
            let node = resolve_nav_node(tree_root, nav_path);
            let total = node.children.len();
            // 命中测试的 window_start 与渲染同源，故须先同步为**有效光标**——钉住时渲染窗口
            // 是按有效光标算的，用裸 cursor 会让"点第几行"与"画第几行"错配（误标别的项）。
            analyzer_ops::sync_cursor_to_pin(&node.children, pinned_path.as_ref(), cursor);
            if let Some(idx) = hit_row(body, col, row, *cursor, total) {
                // idx 是显示序，经 size_desc_order 映回存储索引再取 path（与键盘标记同源）。
                let path = crate::ui::analyzer::path_at_display_index(&node.children, idx);
                if path.is_some() {
                    *cursor = idx;
                    analyzer_ops::note_manual_nav(user_navigated, pinned_path);
                }
                path
            } else {
                None
            }
        }
        _ => None,
    };
    if let Some(p) = clicked_path {
        toggle_marked(&mut app.marked, p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AppState, FlatRow};
    use mc_core::models::{CategoryGroup, SafetyLevel, ScanItem, ScanResult};
    use ratatui::layout::Rect;
    use std::path::PathBuf;

    const TERM: Rect = Rect {
        x: 0,
        y: 0,
        width: 90,
        height: 44,
    };

    /// 构造一个含 n 个 Item、单分类展开的 Scanning 态 App。项数取大，保证详情面板区域
    /// 落在整块 body 内可映射到合法行——否则回归测试会因越界 no-op 而假通过。
    fn scanning_app(n: usize) -> App {
        let items = (0..n)
            .map(|i| {
                ScanItem::new(
                    PathBuf::from(format!("/x/nm{i}")),
                    10,
                    SafetyLevel::Moderate,
                    "c".into(),
                )
            })
            .collect();
        let cat = CategoryGroup::new("c".into(), items);
        let mut app = App::new();
        app.scan_result = Some(ScanResult::from_categories(vec![cat]));
        app.expanded = vec![true];
        app.state = AppState::Scanning {
            progress_text: String::new(),
            rule_current: 0,
            rule_total: 0,
            rule_name: String::new(),
        };
        app
    }

    /// 回归：扫描态渲染已切出详情面板，命中测试须与渲染同源（复用 `split_body`）。
    /// 点击详情面板区域不得被当成列表点击而误标项——修复前用整块 body 会误命中。
    #[test]
    fn scanning_click_in_detail_panel_is_noop() {
        let mut app = scanning_app(50);
        let body = crate::ui::chrome::three_row_layout(TERM)[1];
        let (list_area, detail_area) = crate::ui::results::split_body(body);
        let detail = detail_area.expect("90x44 应切出详情面板");
        mouse_click(&mut app, TERM, list_area.x + 1, detail.y + 1);
        assert!(app.marked.is_empty(), "点击详情面板区不应标记任何项");
        assert_eq!(app.result_cursor, 0, "点击详情面板区不应移动光标");
    }

    /// 对照：点击列表区的 Item 行仍正常移光标 + 切换标记。
    #[test]
    fn scanning_click_in_list_selects_item() {
        let mut app = scanning_app(50);
        let body = crate::ui::chrome::three_row_layout(TERM)[1];
        let (list_area, _) = crate::ui::results::split_body(body);
        let item_idx = app
            .build_flat_rows()
            .iter()
            .position(|r| matches!(r, FlatRow::Item { .. }))
            .expect("应有 Item 行");
        // cursor=0 时 window_start=0；hit_row 排除顶部边框，故行坐标 = list_area.y + 1 + 行索引。
        mouse_click(&mut app, TERM, list_area.x + 1, list_area.y + 1 + item_idx as u16);
        assert_eq!(app.result_cursor, item_idx, "点击应把光标移到该 Item 行");
        assert!(!app.marked.is_empty(), "点击 Item 应切换标记");
    }
}
