//! 分析器（Analyzing / AnalyzingLive）子系统：删除后剪树+导航校正、及两态键盘处理。
//!
//! 剪树/导航校正为纯 `DirNode` 逻辑；键盘处理触碰 `App`/`AppState`。共享符号
//! `resolve_nav_node` / `toggle_marked` / `PAGE_STEP` 保留在 crate 根，
//! `cancel_analyze_to_menu` 来自 `crate::progress`。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::Receiver;
use crossterm::event::{KeyCode, KeyModifiers};
use humansize::{format_size, DECIMAL};
use mc_core::large_files::{
    large_files_from_tree, DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES,
};
use mc_core::models::DirNode;
use mc_core::progress::AnalyzeEvent;

use crate::app::{self, App, AppState, LargeFilePanel};
use crate::delete::analyzer_confirm_items;
use mc_core::IncrementalTreeBuilder;
use crate::progress::cancel_analyze_to_menu;
use crate::{resolve_nav_node, toggle_marked, PAGE_STEP};

/// 递归收集树中被标记路径的 (路径, 大小)；命中标记目录即整体计入、不再深入
pub(crate) fn collect_marked(node: &DirNode, marked: &HashSet<PathBuf>, out: &mut Vec<(PathBuf, u64)>) {
    if marked.contains(&node.path) {
        out.push((node.path.clone(), node.size));
        return;
    }
    for child in &node.children {
        collect_marked(child, marked, out);
    }
}

/// 分析器删除完成：从暂存树剪除已删路径、修正各层大小，校正导航后原地恢复 Analyzing。
pub(crate) fn restore_analyzer_after_delete(
    app: &mut App,
    ret: app::AnalyzerReturn,
    freed: u64,
    count: usize,
    deleted_paths: &[PathBuf],
) {
    let app::AnalyzerReturn {
        tree,
        mut nav_path,
        mut cursor,
        mut cursor_stack,
        deleted,
        from_live,
    } = ret;
    // 仅按**成功**删除的路径剪树：失败项（权限/SIP/占用等）保留在树中，
    // 界面显示的用量与磁盘保持一致，用户仍能看到并重试。
    let failed = deleted.len().saturating_sub(deleted_paths.len());
    let deleted_set: HashSet<PathBuf> = deleted_paths.iter().cloned().collect();
    // 剪枝前记录 nav_path 各层目标的路径快照：剪枝后按**路径**（而非裸索引）恢复导航，
    // 避免删除某祖先层靠前兄弟致索引左移后 nav_path 静默指向另一目录。
    let nav_target_paths = nav_path_target_paths(&tree, &nav_path);
    let mut tree = tree;
    {
        let root = Arc::make_mut(&mut tree);
        prune_paths(root, &deleted_set);
        clamp_nav_after_prune(
            root,
            &nav_target_paths,
            &mut nav_path,
            &mut cursor,
            &mut cursor_stack,
        );
    }
    app.state = AppState::Analyzing {
        tree_root: tree,
        nav_path,
        cursor,
        cursor_stack,
    };
    // R17（KD8 的补偿）：live 态删除必经 finalize，而 finalize 后导航被重置为根
    // （`finish_sorting`：children 已重排，discovery-order 索引失效）。用户在深层标记完提交、
    // 回来却在根层——这是既有行为而非跳转引入的，本轮不修它本体（Goal Capsule 的停止条件），
    // 但必须**明说**，否则界面像是把用户静默甩走了。顺带提示 F 可取回清单继续下一项（KD1）。
    let back_to_root = if from_live {
        "；已回到根层，按 F 可取回大文件清单继续下一项"
    } else {
        ""
    };
    if failed > 0 {
        app.status_message = Some(format!(
            "已删除 {} 项，释放 {}；{} 项失败，仍保留{}",
            count,
            format_size(freed, DECIMAL),
            failed,
            back_to_root
        ));
        return;
    }
    app.status_message = Some(format!(
        "已删除 {} 项，释放 {}{}",
        count,
        format_size(freed, DECIMAL),
        back_to_root
    ));
}

/// 递归剪除 children 中路径命中 `deleted` 的节点，并自底向上按剩余 children 重算目录 size。
pub(crate) fn prune_paths(node: &mut DirNode, deleted: &HashSet<PathBuf>) {
    node.children.retain(|c| !deleted.contains(&c.path));
    for child in &mut node.children {
        if !child.is_file {
            prune_paths(child, deleted);
        }
    }
    if !node.is_file {
        node.size = node.children.iter().map(|c| c.size).sum();
    }
}

/// 剪枝前沿 `nav_path` 逐层解析出每一层目标目录的路径快照，供剪枝后按路径恢复导航。
pub(crate) fn nav_path_target_paths(root: &DirNode, nav_path: &[usize]) -> Vec<PathBuf> {
    let mut node = root;
    let mut paths = Vec::with_capacity(nav_path.len());
    for &idx in nav_path {
        match node.children.get(idx) {
            Some(c) => {
                paths.push(c.path.clone());
                node = c;
            }
            None => break,
        }
    }
    paths
}

/// 剪枝后校正导航：按剪枝前记录的**路径**逐层重新定位索引（而非沿用可能左移的裸索引），
/// 某层目标已删或不再是目录则在该层截断，最后把 cursor 夹回当前层范围。
pub(crate) fn clamp_nav_after_prune(
    root: &DirNode,
    nav_target_paths: &[PathBuf],
    nav_path: &mut Vec<usize>,
    cursor: &mut usize,
    cursor_stack: &mut Vec<usize>,
) {
    let mut node = root;
    let mut new_nav = Vec::with_capacity(nav_target_paths.len());
    for target in nav_target_paths {
        match node
            .children
            .iter()
            .position(|c| !c.is_file && &c.path == target)
        {
            Some(idx) => {
                new_nav.push(idx);
                node = &node.children[idx];
            }
            None => break,
        }
    }
    let valid = new_nav.len();
    *nav_path = new_nav;
    cursor_stack.truncate(valid);
    let current = resolve_nav_node(root, nav_path);
    let len = current.children.len();
    *cursor = if len == 0 { 0 } else { (*cursor).min(len - 1) };
}

/// 一次跳转解析出的导航坐标：`nav_path` 是**存储**索引链，`cursor_stack`/`cursor` 是**显示**序。
///
/// 两套坐标混在同一结构里是刻意的——调用方要一次性把三者写进 `AppState`，
/// 分开返回反而更容易只写一半（存储序与显示序必须同时落地才自洽）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NavTarget {
    /// 目标**所在层**的存储索引链（不含目标本身）
    pub nav_path: Vec<usize>,
    /// 逐层下降时经过项的显示序（供 Backspace 逐层回退落回原项，R4）
    pub cursor_stack: Vec<usize>,
    /// 目标在其所在层的显示序
    pub cursor: usize,
}

/// 绝对路径 → 导航坐标（U1）。任一层匹配不到即返回 `None`，**绝不返回部分链**（KD7/KTD8）：
/// 落在一个不是目标的层比不动更危险——用户会以为屏上就是那个 12 GB 文件所在处。
///
/// 两态共用这一条翻译（KTD1）：`finalize` 已把 children 按体积降序排好，稳定态下
/// `size_desc_order` 退化为恒等置换，故无需为 `Analyzing`/`AnalyzingLive` 各写一份。
/// 遍历用显式循环而非语言递归，深链（500 层）不爆栈。
pub(crate) fn resolve_nav_to_path(root: &DirNode, target: &Path) -> Option<NavTarget> {
    // 目标须在根之下：根本身不是可定位的"行"（它是当前层容器而非层内项）。
    let rel = target.strip_prefix(&root.path).ok()?;
    let mut node = root;
    let mut nav_path = Vec::new();
    let mut cursor_stack = Vec::new();
    let mut walked = root.path.clone();
    let mut segments = rel.components().peekable();

    while let Some(seg) = segments.next() {
        walked.push(seg);
        // 按**路径**而非文件名匹配：同名兄弟不存在，但路径是权威且与清单同口径。
        let stored = node.children.iter().position(|c| c.path == walked)?;
        let display = crate::ui::analyzer::display_index_of(&node.children, stored)?;
        if segments.peek().is_none() {
            // 末段即目标：它是所在层的一行，不入 nav_path。
            return Some(NavTarget { nav_path, cursor_stack, cursor: display });
        }
        // 中间段必须是可下钻的目录，否则这条链在树里不成立。
        let child = node.children.get(stored)?;
        if child.is_file {
            return None;
        }
        nav_path.push(stored);
        cursor_stack.push(display);
        node = child;
    }
    // rel 为空（target == root）：根不是层内项，无落点。
    None
}

/// 打开大文件清单面板：对当前树**收集一次快照**存入 `App.large_files`。
///
/// 快照而非每帧重算：整树递归是 O(n)，而列表渲染专门做过 O(visible) 优化，逐帧 O(n) 会掉帧。
/// 按值快照也让面板与增量流的实时重排彻底解耦（不持树引用、不依赖 children 索引）。
/// `at_file_count` 仅在 `AnalyzingLive`（树仍在生长）时给出，用于在标题标注快照时点。
pub(crate) fn open_large_files_panel(app: &mut App) {
    let snapshot = match &app.state {
        AppState::Analyzing { tree_root, .. } => Some((
            large_files_from_tree(tree_root, DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES),
            None,
        )),
        AppState::AnalyzingLive { tree_root, file_count, .. } => Some((
            large_files_from_tree(tree_root, DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES),
            Some(*file_count),
        )),
        _ => None,
    };
    if let Some((report, at_file_count)) = snapshot {
        let mut panel = LargeFilePanel::new(report, at_file_count);
        // 回程锚点（KTD4/R8）：先按路径在**新**快照里找，找不到（多半刚被删掉）再 clamp
        // 到当时的索引——落在原位置的相邻项，而不是默默回到第一行让用户重新找位置。
        if let Some((path, idx)) = &app.large_files_anchor {
            panel.cursor = panel
                .report
                .files
                .iter()
                .position(|f| &f.path == path)
                .unwrap_or_else(|| idx.min(&panel.report.files.len().saturating_sub(1)).to_owned());
        }
        app.large_files = Some(panel);
    }
}

/// 从大文件清单跳转到目标文件在树中所在层（U3）。
///
/// 成功则关闭面板、写回程锚点、把导航坐标落到两态对应的 `AppState`，返回 `true`；
/// 目标不在当前分析树中（已删除，或中间层缺失）则**一字不改导航状态**并写 `status_message`
/// 说明原因，返回 `false`（KD7/KTD8：落在一个不是目标的地方比不动更危险）。
///
/// **纯只读**：不写 `marked`、不参与预选、不新增任何删除授权路径（R5）。
pub(crate) fn jump_from_large_files(app: &mut App) -> bool {
    let Some(panel) = &app.large_files else {
        return false;
    };
    let Some(target) = panel.report.files.get(panel.cursor).map(|f| f.path.clone()) else {
        return false;
    };
    let anchor = (target.clone(), panel.cursor);

    let resolved = match &app.state {
        AppState::Analyzing { tree_root, .. } => resolve_nav_to_path(tree_root, &target),
        AppState::AnalyzingLive { tree_root, .. } => resolve_nav_to_path(tree_root, &target),
        _ => return false,
    };
    let Some(nav) = resolved else {
        // 保留面板：用户还要继续处理清单里的下一项（KD1）。
        app.status_message = Some(format!(
            "{} 已不在当前分析树中（可能已删除），未跳转",
            target.display()
        ));
        return false;
    };

    match &mut app.state {
        AppState::Analyzing { nav_path, cursor, cursor_stack, .. } => {
            *nav_path = nav.nav_path;
            *cursor_stack = nav.cursor_stack;
            *cursor = nav.cursor;
        }
        AppState::AnalyzingLive {
            nav_path,
            cursor,
            cursor_stack,
            user_navigated,
            pinned_path,
            ..
        } => {
            *nav_path = nav.nav_path;
            *cursor_stack = nav.cursor_stack;
            *cursor = nav.cursor;
            // 跳转即视为手动导航（KTD3）：否则 follow-largest 会立刻把光标抢回显示序 0。
            *user_navigated = true;
            // 扫描期钉住目标（KD2/R11）：列表仍在实时重排，只定位一次会被长大的兄弟挤开。
            *pinned_path = Some(target);
        }
        _ => return false,
    }
    app.large_files_anchor = Some(anchor);
    app.large_files = None;
    true
}

/// 磁盘分析器键盘处理（Analyzing 状态，完成后的纯内存导航）
pub(crate) fn handle_analyzer_key(app: &mut App, key: KeyCode, modifiers: KeyModifiers) {
    // 大文件清单（F）：只读面板，先于状态借用处理——它要整树快照，不能借在某一层节点上。
    if key == KeyCode::Char('F') {
        open_large_files_panel(app);
        return;
    }
    if let AppState::Analyzing {
        tree_root,
        nav_path,
        cursor,
        cursor_stack,
        ..
    } = &mut app.state
    {
        let current_node = resolve_nav_node(tree_root, nav_path);
        let len = current_node.children.len();
        match key {
            KeyCode::Up | KeyCode::Char('k')
                if *cursor > 0 => {
                    *cursor -= 1;
                }
            KeyCode::Down | KeyCode::Char('j')
                if !current_node.children.is_empty() && *cursor < current_node.children.len() - 1 => {
                    *cursor += 1;
                }
            // 翻页：PageDown / Ctrl+d 下移、PageUp / Ctrl+u 上移
            KeyCode::PageDown => {
                if len > 0 {
                    *cursor = (*cursor + PAGE_STEP).min(len - 1);
                }
            }
            KeyCode::PageUp => {
                *cursor = cursor.saturating_sub(PAGE_STEP);
            }
            KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
                if len > 0 {
                    *cursor = (*cursor + PAGE_STEP).min(len - 1);
                }
            }
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                *cursor = cursor.saturating_sub(PAGE_STEP);
            }
            // 跳转：Home / g 首行、End / G 末行
            KeyCode::Home | KeyCode::Char('g') => {
                *cursor = 0;
            }
            KeyCode::End | KeyCode::Char('G') => {
                if len > 0 {
                    *cursor = len - 1;
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(child) = current_node.children.get(*cursor) {
                    if !child.is_file && !child.children.is_empty() {
                        cursor_stack.push(*cursor);
                        nav_path.push(*cursor);
                        *cursor = 0;
                    }
                }
            }
            KeyCode::Backspace | KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => {
                if nav_path.is_empty() {
                    app.back_to_menu();
                } else {
                    nav_path.pop();
                    *cursor = cursor_stack.pop().unwrap_or(0);
                }
            }
            // 标记（统一键位：Space，d 为别名）
            KeyCode::Char(' ' | 'd') => {
                let path = current_node.children.get(*cursor).map(|c| c.path.clone());
                if let Some(p) = path {
                    toggle_marked(&mut app.marked, p);
                }
            }
            KeyCode::Char('x') => {
                let mut list = Vec::new();
                collect_marked(tree_root, &app.marked, &mut list);
                if !list.is_empty() {
                    // 分析器项来自 DirNode，无规则元数据：按路径回查规则证据，
                    // 使 Risky 路径（Docker 卷/Xcode Archives 等）经分析器删除时也触发 type-to-confirm；
                    // 未命中规则的路径可能是用户数据，同样按 Risky 进入强确认。
                    app.confirm_delete = Some(analyzer_confirm_items(&list));
                    app.confirm_scroll = 0;
                }
            }
            _ => {}
        }
    }
}

/// 手动导航一次：置 `user_navigated` **并**解除钉住（R11 的解除时机）。
///
/// 两个字段必须同时改，故收敛成一处调用而非在每个移动分支写两行——`AnalyzingLive` 有
/// 十来个移动/进出层入口（键盘 8 个 + 鼠标滚轮 + 点击），任一处只改一个字段就会留下
/// "钉住还在但用户已经手动移开"的错行状态（计划 Risks 点名的唯一易错交界）。
pub(crate) fn note_manual_nav(user_navigated: &mut bool, pinned_path: &mut Option<PathBuf>) {
    *user_navigated = true;
    *pinned_path = None;
}

/// `AnalyzingLive` 状态键盘处理（增量构建中的可导航界面）
pub(crate) fn handle_analyzer_live_key(
    app: &mut App,
    key: KeyCode,
    modifiers: KeyModifiers,
    analyze_rx: &mut Option<Receiver<AnalyzeEvent>>,
    tree_builder: &mut Option<IncrementalTreeBuilder>,
    sort_rx: &mut Option<Receiver<DirNode>>,
) {
    // live 态现在可标记/删除（KTD2）：标记只动 App.marked（路径集合），与正在生长的树
    // 完全独立；按路径经 size_desc_order 置换翻译 + .get() 兜底，把实时重排的 TOCTOU
    // 降为安全 no-op（曾因"按位置标记误标最大项"而被 75eaa4f 一刀切封锁，此处按路径根治）。
    // 删除（x）见 confirm_accept：提交时先 finalize 部分树再删（KTD1）。
    // 大文件清单（F）：只读快照面板，扫描期同样可看（不标记故无实时重排风险）。
    if key == KeyCode::Char('F') {
        open_large_files_panel(app);
        return;
    }
    // 先提取需要的字段进行操作
    if let AppState::AnalyzingLive {
        tree_root,
        nav_path,
        cursor,
        cursor_stack,
        user_navigated,
        pinned_path,
        ..
    } = &mut app.state
    {
        let current_node = resolve_nav_node(tree_root, nav_path);
        let len = current_node.children.len();
        // 钉住（KTD2）：任何**位置动作**都先把 cursor 同步为有效光标，再在其上做位移/取值。
        // 漏掉这一步会出现"按一次键跳两格"——裸 cursor 与屏上高亮行已经不是同一行了。
        *cursor = crate::ui::analyzer::effective_cursor(
            &current_node.children,
            pinned_path.as_ref(),
            *cursor,
        );
        match key {
            KeyCode::Up | KeyCode::Char('k')
                if *cursor > 0 => {
                    *cursor -= 1;
                    note_manual_nav(user_navigated, pinned_path);
                }
            KeyCode::Down | KeyCode::Char('j')
                if !current_node.children.is_empty() && *cursor < current_node.children.len() - 1 => {
                    *cursor += 1;
                    note_manual_nav(user_navigated, pinned_path);
                }
            // 翻页：PageDown / Ctrl+d 下移、PageUp / Ctrl+u 上移（均置 user_navigated 并解除钉住）
            KeyCode::PageDown => {
                if len > 0 {
                    *cursor = (*cursor + PAGE_STEP).min(len - 1);
                    note_manual_nav(user_navigated, pinned_path);
                }
            }
            KeyCode::PageUp => {
                *cursor = cursor.saturating_sub(PAGE_STEP);
                note_manual_nav(user_navigated, pinned_path);
            }
            KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
                if len > 0 {
                    *cursor = (*cursor + PAGE_STEP).min(len - 1);
                    note_manual_nav(user_navigated, pinned_path);
                }
            }
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                *cursor = cursor.saturating_sub(PAGE_STEP);
                note_manual_nav(user_navigated, pinned_path);
            }
            // 跳转：Home / g 首行、End / G 末行
            KeyCode::Home | KeyCode::Char('g') => {
                *cursor = 0;
                note_manual_nav(user_navigated, pinned_path);
            }
            KeyCode::End | KeyCode::Char('G') => {
                if len > 0 {
                    *cursor = len - 1;
                    note_manual_nav(user_navigated, pinned_path);
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                // cursor 是显示序位置，经 order 映回底层存储索引再入 nav_path
                let order = crate::ui::analyzer::size_desc_order(&current_node.children);
                if let Some(&stored_idx) = order.get(*cursor) {
                    if current_node.children.get(stored_idx).is_some_and(|c| !c.is_file) {
                        cursor_stack.push(*cursor);
                        // 进出层同样解除钉住：钉住路径属于**离开的那一层**，带进新层只会
                        // 在那层里查不到而空转（虽退化为 no-op，但状态语义已错）。
                        note_manual_nav(user_navigated, pinned_path);
                        nav_path.push(stored_idx);
                        *cursor = 0;
                    }
                }
            }
            KeyCode::Backspace | KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') => {
                if nav_path.is_empty() {
                    cancel_analyze_to_menu(app, analyze_rx, tree_builder, sort_rx);
                } else {
                    note_manual_nav(user_navigated, pinned_path);
                    nav_path.pop();
                    *cursor = cursor_stack.pop().unwrap_or(0);
                }
            }
            // 标记（Space/d）：cursor 已同步为有效光标（钉住时即目标此刻所在行），再经
            // path_at_display_index 置换映回存储索引取 path（一律 .get()，把流式重排的
            // TOCTOU 降为 no-op，KTD2）。不移光标、不解除钉住——标记不是导航动作。
            KeyCode::Char(' ' | 'd') => {
                let path = crate::ui::analyzer::path_at_display_index(&current_node.children, *cursor);
                if let Some(p) = path {
                    toggle_marked(&mut app.marked, p);
                }
            }
            // 删除（x）：与 Analyzing 同款按路径回查规则证据（Risky 触发 type-to-confirm）；
            // 提交在 confirm_accept 走 finalize→delete（KTD1）。
            KeyCode::Char('x') => {
                let mut list = Vec::new();
                collect_marked(tree_root, &app.marked, &mut list);
                if !list.is_empty() {
                    app.confirm_delete = Some(analyzer_confirm_items(&list));
                    app.confirm_scroll = 0;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve_nav_to_path, NavTarget};
    use crate::delete::analyzer_confirm_items;
    use mc_core::models::{DirNode, SafetyLevel};
    use std::path::PathBuf;

    #[test]
    fn unknown_analyzer_path_requires_risky_confirmation_with_evidence() {
        let path = PathBuf::from("/unknown-user-data/notes.txt");
        let items = analyzer_confirm_items(&[(path.clone(), 42)]);

        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.path, path);
        assert_eq!(item.safety, SafetyLevel::Risky);
        assert!(!item.impact.trim().is_empty(), "未知路径必须说明删除影响");
        assert!(!item.recovery.trim().is_empty(), "未知路径必须说明恢复方式");
    }

    // --- U1 路径 → 导航坐标解析 ---

    fn dir(path: &str, size: u64, children: Vec<DirNode>) -> DirNode {
        let name = PathBuf::from(path)
            .file_name()
            .map_or_else(|| path.to_string(), |n| n.to_string_lossy().to_string());
        let mut d = DirNode::new_dir(PathBuf::from(path), name);
        d.size = size;
        d.children = children;
        d
    }

    fn file(path: &str, size: u64) -> DirNode {
        let name = PathBuf::from(path)
            .file_name()
            .map_or_else(|| path.to_string(), |n| n.to_string_lossy().to_string());
        DirNode::new_file(PathBuf::from(path), name, size)
    }

    /// 一棵**未排序**（存储序 ≠ 显示序）的 live 形状树：
    /// 根下 [small(10), big(900)]，big 下 [tiny(1), huge(800)]。
    fn live_tree() -> DirNode {
        dir(
            "/r",
            910,
            vec![
                dir("/r/small", 10, vec![file("/r/small/s.bin", 10)]),
                dir(
                    "/r/big",
                    900,
                    vec![file("/r/big/tiny.bin", 1), file("/r/big/huge.bin", 800)],
                ),
            ],
        )
    }

    #[test]
    fn resolves_deep_file_to_nav_path_and_display_cursor() {
        let tree = live_tree();
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/huge.bin"))
            .expect("目标在树中应解析成功");
        assert_eq!(
            got,
            NavTarget {
                // big 的**存储**索引是 1
                nav_path: vec![1],
                // big 的**显示**序是 0（900 > 10），逐层回退时光标落回它（R4）
                cursor_stack: vec![0],
                // huge.bin 的显示序是 0（800 > 1），而存储索引是 1
                cursor: 0,
            }
        );
    }

    #[test]
    fn cursor_is_display_order_not_stored_index_on_unsorted_tree() {
        let tree = live_tree();
        // tiny.bin 存储索引 0，但显示序 1（1 < 800）——必须返回显示序，否则跳转会落错行。
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/tiny.bin")).unwrap();
        assert_eq!(got.cursor, 1, "cursor 必须是显示序");
        assert_eq!(got.nav_path, vec![1]);
    }

    #[test]
    fn root_direct_child_yields_empty_nav_path() {
        let tree = live_tree();
        // small 是根的直接子项：nav_path 为空（留在根层），cursor 是它在根层的显示序（1）。
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/small")).unwrap();
        assert_eq!(got.nav_path, Vec::<usize>::new());
        assert!(got.cursor_stack.is_empty());
        assert_eq!(got.cursor, 1);
    }

    #[test]
    fn missing_intermediate_level_returns_none_without_partial_chain() {
        // 父目录已被剪除：/r/gone 不在树中，故 /r/gone/x.bin 整次失败（KD7，AE4）。
        let tree = live_tree();
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r/gone/x.bin")).is_none());
    }

    #[test]
    fn path_outside_tree_returns_none() {
        let tree = live_tree();
        // 完全不在树中（另一个根）
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/other/x.bin")).is_none());
        // 同层不存在的名字
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r/nope")).is_none());
        // 根本身不是层内项，无落点
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r")).is_none());
    }

    #[test]
    fn file_as_intermediate_level_returns_none() {
        // 中间段是文件（不可下钻）：树里不成立，整次失败而非落到该文件所在层。
        let tree = live_tree();
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r/big/huge.bin/deeper")).is_none());
    }

    #[test]
    fn deep_chain_does_not_overflow_stack() {
        // 与 IncrementalTreeBuilder 的既有深链测试同形状：500 层自底向上构造，
        // 解析走显式循环故不爆栈。
        let mut path = String::from("/r");
        let mut segments = Vec::new();
        for i in 0..500 {
            path = format!("{path}/d{i}");
            segments.push(path.clone());
        }
        let leaf_path = format!("{path}/leaf");
        let mut node = file(&leaf_path, 7);
        for p in segments.iter().rev() {
            node = dir(p, 7, vec![node]);
        }
        let tree = dir("/r", 7, vec![node]);

        let got = resolve_nav_to_path(&tree, &PathBuf::from(&leaf_path)).expect("深链应解析成功");
        assert_eq!(got.nav_path.len(), 500, "500 层目录都应入 nav_path");
        assert_eq!(got.cursor_stack.len(), 500);
        assert_eq!(got.cursor, 0, "每层单子项，显示序恒 0");
    }

    #[test]
    fn resolve_does_not_mutate_tree() {
        // 纯函数：解析不改动树（大小/children 顺序都不动）。
        let tree = live_tree();
        let before = format!("{tree:?}");
        let _ = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/huge.bin"));
        assert_eq!(format!("{tree:?}"), before, "解析必须无副作用");
    }
}
