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
    // 失败说明与回根层说明都只是**追加**在同一条基础文案后的补充句，故基础文案只写一次：
    // 此前两条 format! 各写一遍"已删除 N 项，释放 X"，改一处忘一处就会让两条路径措辞漂移。
    let failure_note = if failed > 0 {
        format!("；{failed} 项失败，仍保留")
    } else {
        String::new()
    };
    app.status_message = Some(format!(
        "已删除 {count} 项，释放 {}{failure_note}{back_to_root}",
        format_size(freed, DECIMAL)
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

/// 一次跳转解析出的导航坐标：`nav_path` 是**存储**索引链，`cursor_stack`/`cursor` 与
/// 目标态的渲染坐标系一致（见 [`resolve_nav_to_path`] 的 `display_order`）。
///
/// 两套坐标混在同一结构里是刻意的——调用方要一次性把三者写进 `AppState`，
/// 分开返回反而更容易只写一半（存储序与光标坐标必须同时落地才自洽）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NavTarget {
    /// 目标**所在层**的存储索引链（不含目标本身）
    pub nav_path: Vec<usize>,
    /// 逐层下降时经过项的光标坐标（供 Backspace 逐层回退落回原项，R4）
    pub cursor_stack: Vec<usize>,
    /// 目标在其所在层的光标坐标
    pub cursor: usize,
}

/// 绝对路径 → 导航坐标（U1）。任一层匹配不到即返回 `None`，**绝不返回部分链**（KD7/KTD8）：
/// 落在一个不是目标的层比不动更危险——用户会以为屏上就是那个 12 GB 文件所在处。
///
/// `display_order` 必须与**目标态渲染时用的坐标系**一致（`render_children_list` 的 `sorted`）：
/// - `AnalyzingLive` → `true`：渲染按体积降序置换，cursor 是显示序。
/// - `Analyzing` → `false`：渲染走恒等序（`draw` 传 `sorted: false`），cursor 就是存储索引。
///
/// 曾经这里一律返回显示序，理由是"`finalize` 已按体积降序排好，稳定态置换退化为恒等"。
/// 那个前提**会被删除打破**：`prune_paths` 剪枝后重算各层 size 但不重排，此后存储序不再
/// 降序，于是跳转落错行、`Space` 标记到错误路径（评审 P1，见 lib.rs 的
/// `settled_jump_lands_on_storage_index_after_delete_broke_desc_order`）。教训是"排序过"
/// 是**时点**性质而非状态不变量，故坐标系改为由调用方按态显式指定，不再依赖那条假设。
///
/// 逐层用 `Path::starts_with`（**按组件**、天然到目录边界）找下一层，而不是把目标路径切成
/// 段逐段下降：节点路径不保证"一段一层"，按段走会在压缩过的树上假失败。当前
/// `IncrementalTreeBuilder` 按 `path.parent()` 插入故不压缩，但 GUI 侧同名翻译
/// （`navpath.ts` 的 `ancestorPathsTo`）已按前缀实现——两面对同一概念必须给同一套失效
/// 契约（R16），否则一面防、一面不防，将来引入压缩时只有一面静默假失败。
/// 遍历用显式循环而非语言递归，深链（500 层）不爆栈。
pub(crate) fn resolve_nav_to_path(
    root: &DirNode,
    target: &Path,
    display_order: bool,
) -> Option<NavTarget> {
    // 目标须**严格**在根之下：根自身不是层内项，无落点。
    if target == root.path || !target.starts_with(&root.path) {
        return None;
    }
    let mut node = root;
    let mut nav_path = Vec::new();
    let mut cursor_stack = Vec::new();

    loop {
        // 命中目标：它是所在层的一行，不入 nav_path。
        if let Some(stored) = node.children.iter().position(|c| c.path == target) {
            let cursor = cursor_coord(&node.children, stored, display_order)?;
            return Some(NavTarget { nav_path, cursor_stack, cursor });
        }
        // 否则找"是目标祖先"的那一项下降；找不到即整次失败（中间层缺失）。
        let stored = node
            .children
            .iter()
            .position(|c| target.starts_with(&c.path))?;
        let child = node.children.get(stored)?;
        // "祖先"是文件（不可下钻）→ 这条链在树里不成立。
        if child.is_file {
            return None;
        }
        nav_path.push(stored);
        cursor_stack.push(cursor_coord(&node.children, stored, display_order)?);
        node = child;
    }
}

/// 层内存储索引 → 该态的光标坐标（显示序或存储序本身），见 [`resolve_nav_to_path`]。
fn cursor_coord(children: &[DirNode], stored: usize, display_order: bool) -> Option<usize> {
    if display_order {
        crate::ui::analyzer::display_index_of(children, stored)
    } else {
        Some(stored)
    }
}

/// 两个分析态（`Analyzing` 稳定态 / `AnalyzingLive` 建树中）当下的树，及其**光标坐标系**
/// （`true` = 显示序，与该态 `render_children_list` 的 `sorted` 参数同源）；其余状态为 `None`。
///
/// 把"取当前分析树"与"该态的光标坐标系"绑成同一次返回，是为了让两者无法漂移：
/// 若取树一处、判坐标系另一处，改一个忘一个就又回到评审 P1 那个错配。
fn analyze_tree(state: &AppState) -> Option<(&DirNode, bool)> {
    match state {
        // 稳定态渲染走恒等序（`ui::analyzer::draw` 传 sorted: false）→ cursor 即存储索引。
        AppState::Analyzing { tree_root, .. } => Some((tree_root.as_ref(), false)),
        // live 态渲染按体积降序置换（`draw_live` 传 sorted: true）→ cursor 是显示序。
        AppState::AnalyzingLive { tree_root, .. } => Some((tree_root, true)),
        _ => None,
    }
}

/// 打开大文件清单面板：对当前树**收集一次快照**存入 `App.large_files`。
///
/// 快照而非每帧重算：整树递归是 O(n)，而列表渲染专门做过 O(visible) 优化，逐帧 O(n) 会掉帧。
/// 按值快照也让面板与增量流的实时重排彻底解耦（不持树引用、不依赖 children 索引）。
/// `at_file_count` 仅在 `AnalyzingLive`（树仍在生长）时给出，用于在标题标注快照时点。
pub(crate) fn open_large_files_panel(app: &mut App) {
    // 面板只需要树本身，坐标系与它无关（清单是自带降序的独立快照，无置换层）。
    let Some((tree_root, _)) = analyze_tree(&app.state) else {
        return;
    };
    let report = large_files_from_tree(tree_root, DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES);
    let at_file_count = match &app.state {
        AppState::AnalyzingLive { file_count, .. } => Some(*file_count),
        _ => None,
    };

    let mut panel = LargeFilePanel::new(report, at_file_count);
    // 回程锚点（KTD4/R8）：先按路径在**新**快照里找，找不到（多半刚被删掉）再 clamp
    // 到当时的索引——落在原位置的相邻项，而不是默默回到第一行让用户重新找位置。
    if let Some((path, idx)) = &app.large_files_anchor {
        let last_row = panel.report.files.len().saturating_sub(1);
        panel.cursor = panel
            .report
            .files
            .iter()
            .position(|f| &f.path == path)
            .unwrap_or_else(|| (*idx).min(last_row));
    }
    app.large_files = Some(panel);
}

/// 从大文件清单跳转到目标文件在树中所在层（U3）。
///
/// 成功则关闭面板、写回程锚点、把导航坐标落到两态对应的 `AppState`；目标不在当前分析树中
/// （已删除，或中间层缺失）则**一字不改导航状态**并写 `status_message` 说明原因
/// （KD7/KTD8：落在一个不是目标的地方比不动更危险）。
///
/// 无返回值：成功与否都已完整表达在 `App` 上（面板开/关 + `status_message`），调用方
/// 只有按键分发一处且不需要分支——曾返回 `bool` 却无人读，留着只会让人以为有第二条语义。
///
/// **纯只读**：不写 `marked`、不参与预选、不新增任何删除授权路径（R5）。
pub(crate) fn jump_from_large_files(app: &mut App) {
    let Some(panel) = &app.large_files else {
        return;
    };
    let Some(target) = panel.report.files.get(panel.cursor).map(|f| f.path.clone()) else {
        return;
    };
    let anchor = (target.clone(), panel.cursor);

    let Some((tree_root, display_order)) = analyze_tree(&app.state) else {
        return;
    };
    let Some(nav) = resolve_nav_to_path(tree_root, &target, display_order) else {
        // 保留面板：用户还要继续处理清单里的下一项（KD1）。
        app.status_message = Some(format!(
            "{} 已不在当前分析树中（可能已删除），未跳转",
            target.display()
        ));
        return;
    };

    // 两态各自先处理"只有自己有"的字段，再把三元导航坐标交给**同一处**写入：
    // `NavTarget` 的三个字段必须同时落地才自洽（存储序 nav_path 与显示序 cursor/cursor_stack
    // 属于两套坐标系），分两条分支各写一遍就给"只写一半"留了口子。
    let (nav_path, cursor_stack, cursor) = match &mut app.state {
        AppState::Analyzing { nav_path, cursor, cursor_stack, .. } => {
            (nav_path, cursor_stack, cursor)
        }
        AppState::AnalyzingLive {
            nav_path,
            cursor,
            cursor_stack,
            user_navigated,
            pinned_path,
            ..
        } => {
            // 跳转即视为手动导航（KTD3）：否则 follow-largest 会立刻把光标抢回显示序 0。
            *user_navigated = true;
            // 扫描期钉住目标（KD2/R11）：列表仍在实时重排，只定位一次会被长大的兄弟挤开。
            *pinned_path = Some(target);
            (nav_path, cursor_stack, cursor)
        }
        _ => return,
    };
    *nav_path = nav.nav_path;
    *cursor_stack = nav.cursor_stack;
    *cursor = nav.cursor;

    app.large_files_anchor = Some(anchor);
    app.large_files = None;
    // 跳转成功即清掉上一次失败留下的"未跳转"提示：否则用户对陈旧项按一次 Enter（失败、
    // 出提示）、再对有效项按 Enter（成功），屏上仍挂着那条"未跳转"，与眼前已经切层的
    // 界面直接矛盾。与 `transition_to_sorting` 的"进入新状态即清瞬时提示"同一姿势。
    app.status_message = None;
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

/// 位移到 `new`：**仅在光标真的动了**时才记手动导航（置 `user_navigated` + 解除钉住）。
///
/// `pinned_path` 的契约是「移动以真的发生了位移为准」（见 `AppState::AnalyzingLive` 的字段
/// 文档）：末行再按 `G`、单子项层按 `PageDown` 都被 clamp 成原地不动，此时用户并没有"移开"，
/// 钉住必须保留——否则下一次流式重排会把目标行挤走，而用户以为自己什么都没做。
///
/// 这条判定原先散落在各分支：`k`/`j` 靠 match guard 表达、滚轮靠 `scroll_cursor` 的返回值
/// （`mouse.rs`），而翻页/首末行六个分支无条件解除，成了唯一漏判的一类。收敛成一处后
/// 十个位置入口共用同一条判据，不再可能只改对其中几个。
fn move_cursor_to(
    new: usize,
    cursor: &mut usize,
    user_navigated: &mut bool,
    pinned_path: &mut Option<PathBuf>,
) {
    if new == *cursor {
        return;
    }
    *cursor = new;
    note_manual_nav(user_navigated, pinned_path);
}

/// 把 `cursor` 同步为**有效光标**（钉住时即目标此刻所在的显示行），KTD2。
///
/// 与 `note_manual_nav` 成对，且必须**先于**它：任何按位置动作（键盘位移、滚轮步进、
/// 点击命中测试）都得先把裸 cursor 拉回屏上真实高亮行，否则位移会"按一次跳两格"、
/// 命中测试的滚动窗口会与渲染错配（点第几行 ≠ 画第几行，进而误标别的项）。
/// 三个入口共用这一处，故"先同步再动"的约束只写一遍、也只可能忘在一处。
pub(crate) fn sync_cursor_to_pin(
    children: &[DirNode],
    pinned_path: Option<&PathBuf>,
    cursor: &mut usize,
) {
    *cursor = crate::ui::analyzer::effective_cursor(children, pinned_path, *cursor);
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
        sync_cursor_to_pin(&current_node.children, pinned_path.as_ref(), cursor);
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
            // 翻页：PageDown / Ctrl+d 下移、PageUp / Ctrl+u 上移。
            // 一律经 `move_cursor_to`：被 clamp 成原地不动时不解除钉住（无位移就没有"用户已移开"）。
            KeyCode::PageDown => {
                if len > 0 {
                    let new = (*cursor + PAGE_STEP).min(len - 1);
                    move_cursor_to(new, cursor, user_navigated, pinned_path);
                }
            }
            KeyCode::PageUp => {
                let new = cursor.saturating_sub(PAGE_STEP);
                move_cursor_to(new, cursor, user_navigated, pinned_path);
            }
            KeyCode::Char('d') if modifiers.contains(KeyModifiers::CONTROL) => {
                if len > 0 {
                    let new = (*cursor + PAGE_STEP).min(len - 1);
                    move_cursor_to(new, cursor, user_navigated, pinned_path);
                }
            }
            KeyCode::Char('u') if modifiers.contains(KeyModifiers::CONTROL) => {
                let new = cursor.saturating_sub(PAGE_STEP);
                move_cursor_to(new, cursor, user_navigated, pinned_path);
            }
            // 跳转：Home / g 首行、End / G 末行
            KeyCode::Home | KeyCode::Char('g') => {
                move_cursor_to(0, cursor, user_navigated, pinned_path);
            }
            KeyCode::End | KeyCode::Char('G') => {
                if len > 0 {
                    move_cursor_to(len - 1, cursor, user_navigated, pinned_path);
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
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/huge.bin"), true)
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
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/tiny.bin"), true).unwrap();
        assert_eq!(got.cursor, 1, "cursor 必须是显示序");
        assert_eq!(got.nav_path, vec![1]);
    }

    #[test]
    fn storage_order_mode_returns_stored_index_not_display_order() {
        // `display_order = false`（稳定态 `Analyzing`：渲染走恒等序）下必须返回**存储**索引。
        // 与上一条互为对照：同一棵未排序的树、同一个目标，两种坐标系给出不同的 cursor。
        // 这两条一起锁住"坐标系由调用方按态指定"，不再依赖"finalize 后恒降序"那条会被
        // 删除打破的假设（评审 P1）。
        let tree = live_tree();
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/tiny.bin"), false).unwrap();
        assert_eq!(got.cursor, 0, "存储序模式下 tiny.bin 是 children[0]");
        assert_eq!(got.nav_path, vec![1], "nav_path 恒为存储索引，不受该开关影响");
        // 逐层下降经过的 big：存储索引 1、显示序 0 —— cursor_stack 也跟随坐标系。
        assert_eq!(got.cursor_stack, vec![1], "存储序模式下 cursor_stack 也是存储索引");
    }

    #[test]
    fn resolves_through_compressed_path_nodes() {
        // 与 GUI 侧 `navpath.test.ts` 的同名回归成对（R16：两面同一套失效契约）。
        // 若某个节点的 path 一次跨了多段（如 `Library/Caches` 压成一个节点），按段逐段
        // 下降会在这种树上假失败——整次不跳转，用户只看到"路径已不在分析树中"。
        // 当前 `IncrementalTreeBuilder` 按 path.parent() 插入故不压缩，这条是**契约锚**：
        // 将来任何压缩优化都不该让跳转静默失效。
        let tree = dir(
            "/r",
            900,
            vec![dir(
                "/r/Library/Caches",
                900,
                vec![file("/r/Library/Caches/big.bin", 900)],
            )],
        );
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/Library/Caches/big.bin"), true)
            .expect("压缩路径节点也应能解析");
        assert_eq!(got.nav_path, vec![0]);
        assert_eq!(got.cursor, 0);
        // 压缩节点自身作为目标时留在根层。
        let at_root = resolve_nav_to_path(&tree, &PathBuf::from("/r/Library/Caches"), true).unwrap();
        assert!(at_root.nav_path.is_empty());
    }

    #[test]
    fn sibling_with_shared_prefix_is_not_treated_as_ancestor() {
        // 目录边界：`/r/bc.bin` 不得被当成 `/r/b` 的子项而误跳进 b 层。
        // `Path::starts_with` 按组件比较，天然到边界——这条锁住它不被换成字符串前缀。
        let tree = dir(
            "/r",
            910,
            vec![
                dir("/r/b", 10, vec![file("/r/b/x.bin", 10)]),
                file("/r/bc.bin", 900),
            ],
        );
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/bc.bin"), true).unwrap();
        assert!(got.nav_path.is_empty(), "bc.bin 是根的直接子项，不该下降进 /r/b");
        assert_eq!(got.cursor, 0, "bc.bin 最大，显示序 0");
    }

    #[test]
    fn root_direct_child_yields_empty_nav_path() {
        let tree = live_tree();
        // small 是根的直接子项：nav_path 为空（留在根层），cursor 是它在根层的显示序（1）。
        let got = resolve_nav_to_path(&tree, &PathBuf::from("/r/small"), true).unwrap();
        assert_eq!(got.nav_path, Vec::<usize>::new());
        assert!(got.cursor_stack.is_empty());
        assert_eq!(got.cursor, 1);
    }

    #[test]
    fn missing_intermediate_level_returns_none_without_partial_chain() {
        // 父目录已被剪除：/r/gone 不在树中，故 /r/gone/x.bin 整次失败（KD7，AE4）。
        let tree = live_tree();
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r/gone/x.bin"), true).is_none());
    }

    #[test]
    fn path_outside_tree_returns_none() {
        let tree = live_tree();
        // 完全不在树中（另一个根）
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/other/x.bin"), true).is_none());
        // 同层不存在的名字
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r/nope"), true).is_none());
        // 根本身不是层内项，无落点
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r"), true).is_none());
    }

    #[test]
    fn file_as_intermediate_level_returns_none() {
        // 中间段是文件（不可下钻）：树里不成立，整次失败而非落到该文件所在层。
        let tree = live_tree();
        assert!(resolve_nav_to_path(&tree, &PathBuf::from("/r/big/huge.bin/deeper"), true).is_none());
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

        let got = resolve_nav_to_path(&tree, &PathBuf::from(&leaf_path), true).expect("深链应解析成功");
        assert_eq!(got.nav_path.len(), 500, "500 层目录都应入 nav_path");
        assert_eq!(got.cursor_stack.len(), 500);
        assert_eq!(got.cursor, 0, "每层单子项，显示序恒 0");
    }

    #[test]
    fn resolve_does_not_mutate_tree() {
        // 纯函数：解析不改动树（大小/children 顺序都不动）。
        let tree = live_tree();
        let before = format!("{tree:?}");
        let _ = resolve_nav_to_path(&tree, &PathBuf::from("/r/big/huge.bin"), true);
        assert_eq!(format!("{tree:?}"), before, "解析必须无副作用");
    }
}
