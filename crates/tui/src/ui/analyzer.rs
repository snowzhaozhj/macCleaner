use crate::app::{App, AppState};
use crate::theme;
use crate::ui::rows::{self, ATTRIBUTION_COL_WIDTH};
use crate::ui::{chrome, text};
use humansize::{format_size, DECIMAL};
use mc_core::models::DirNode;
use mc_core::rules::attributions_for_paths;
use std::collections::HashSet;
use std::path::PathBuf;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Frame;
/// 行内大文件高亮阈值——引用 core 单一真源，与大文件清单面板同口径（改一处三面一致）。
const LARGE_FILE_THRESHOLD: u64 = mc_core::large_files::DEFAULT_LARGE_FILE_THRESHOLD;

/// 按 size 降序返回 children 的**显示顺序索引排列**（稳定排序，等大小保持插入序）。
///
/// 用于 `AnalyzingLive`：增量树以 jwalk 的发现顺序追加，实时排序若原地改动
/// `children` 会破坏 `IncrementalTreeBuilder` 的 `depth_stack` 索引与 `nav_path`。
/// 因此排序仅作用于**渲染层**——本函数返回一个不改动底层树的显示排列，
/// 光标在显示序空间中解释，落到底层树时再经此排列映回存储索引。
pub(crate) fn size_desc_order(children: &[DirNode]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..children.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(children[i].size));
    order
}

/// 显示序索引 → 底层 child 路径（经 `size_desc_order` 置换 + `.get()` 兜底）。
/// `AnalyzingLive` 的键盘标记与鼠标点击共用，避免置换取值路径写两遍、演进时漏改一处。
pub(crate) fn path_at_display_index(children: &[DirNode], display_idx: usize) -> Option<PathBuf> {
    size_desc_order(children)
        .get(display_idx)
        .and_then(|&stored| children.get(stored))
        .map(|c| c.path.clone())
}

/// 底层存储索引 → 显示序索引（`size_desc_order` 的**逆**置换）。
///
/// 与 `path_at_display_index` 成对：那条是"屏上第几行是谁"，这条是"这一项画在第几行"。
/// 从清单跳转（U1）持有的是路径/存储索引，而 cursor 一律是显示坐标，故需要这条反向翻译。
/// 存储索引越界返回 `None`（沿用跨系翻译一律兜底的姿势）。
pub(crate) fn display_index_of(children: &[DirNode], stored_idx: usize) -> Option<usize> {
    size_desc_order(children)
        .iter()
        .position(|&stored| stored == stored_idx)
}

/// **有效光标**：钉住路径命中当前层则返回它此刻的显示序，否则返回原 `cursor`（KTD2）。
///
/// 这是钉住的全部实现——渲染与按键各调用一次，故流式重排后目标"自己"移到新行，
/// 不需要在 `handle_analyze_entry` 里逐事件改写 cursor（那条路径每个目录项都跑一次）。
/// 钉住路径已切层或已被剪除时自然退化为 no-op（延续跨系取值一律兜底、把 TOCTOU 降为
/// no-op 的既有教训）。
pub(crate) fn effective_cursor(
    children: &[DirNode],
    pinned: Option<&PathBuf>,
    cursor: usize,
) -> usize {
    let Some(pinned) = pinned else {
        return cursor;
    };
    children
        .iter()
        .position(|c| &c.path == pinned)
        .and_then(|stored| display_index_of(children, stored))
        .unwrap_or(cursor)
}

pub(crate) fn resolve_node<'a>(root: &'a DirNode, nav_path: &[usize]) -> &'a DirNode {
    let mut node = root;
    for &idx in nav_path {
        if let Some(child) = node.children.get(idx) {
            node = child;
        } else {
            break;
        }
    }
    node
}

fn build_breadcrumb_names(root: &DirNode, nav_path: &[usize]) -> Vec<String> {
    let mut names = vec![root.name.clone()];
    let mut node = root;
    for &idx in nav_path {
        if let Some(child) = node.children.get(idx) {
            node = child;
            names.push(node.name.clone());
        } else {
            break;
        }
    }
    names
}

/// 共享的子项列表渲染函数，供 `draw()` 和 `draw_live()` 复用
///
/// 视口优化：只为可见行构建 ListItem，从 O(n) 降到 O(visible)。
/// 滚动逻辑复刻 ratatui ListState(offset=0) 的默认行为，无用户可感知变化。
fn render_children_list(
    f: &mut Frame,
    node: &DirNode,
    cursor: usize,
    marked: &HashSet<PathBuf>,
    area: Rect,
    title: &str,
    sorted: bool,
) {
    let total = node.children.len();
    if total == 0 {
        // 空列表：渲染带标题的空 block
        let empty = List::new(Vec::<ListItem>::new()).block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::accent_explore())),
        );
        f.render_widget(empty, area);
        return;
    }

    let parent_size = if node.size > 0 { node.size } else { 1 };
    // 固定列预算：导航符 2 + 复选框 4 + 名称 24 + 大小 11 + 百分比 5 + 归因列 + 边距 ≈ 54 + 归因。
    let bar_width = (area.width as usize)
        .saturating_sub(54 + ATTRIBUTION_COL_WIDTH)
        .max(10);

    // Block 边框占 2 行（上下各 1）——走 chrome 单一真源，与命中测试同源
    let visible_height = chrome::list_visible_height(area);
    if visible_height == 0 {
        return;
    }

    // 防御性 clamp
    let cursor = cursor.min(total.saturating_sub(1));

    // 显示排列：AnalyzingLive 按 size 降序（仅渲染层，不改底层树）；
    // Analyzing 已在 finalize 排好序，用恒等排列零开销。
    let order: Vec<usize> = if sorted {
        size_desc_order(&node.children)
    } else {
        (0..total).collect()
    };

    // 视口起始行走 chrome::window_start 单一真源，与鼠标命中测试同源（避免公式漂移）。
    let window_start = chrome::window_start(cursor, visible_height);
    let window_end = (window_start + visible_height).min(total);

    // 归因（U3 只读）：只对**当前可见窗口**的节点按路径查询一次内置规则（attributions_for_paths
    // 内部只加载一次 builtin_rules），避免整树或逐帧逐节点重解析 TOML。结果按 path 索引，
    // 与显示序置换解耦（R6）。派生自规则表的展示信息，不新增权威状态、不触碰 marked/光标。
    let visible_paths: Vec<PathBuf> = (window_start..window_end)
        .map(|abs_idx| node.children[order[abs_idx]].path.clone())
        .collect();
    let attributions = attributions_for_paths(&visible_paths);

    // 仅为可见区间构建 ListItem（经 order 映射到底层 children）
    let items: Vec<ListItem> = (window_start..window_end)
        .map(|abs_idx| {
            let child = &node.children[order[abs_idx]];
            let attribution = attributions[abs_idx - window_start].as_ref();
            let is_cursor = abs_idx == cursor;
            let is_marked = marked.contains(&child.path);
            // 大文件高亮**只作用于文件**：目录天然大（体积降序下首屏几乎全 ≥100MiB），
            // 若也高亮会让首屏满屏黄、颜色沦为噪音（KTD8）。目录保持 accent 目录色（可下钻）。
            let is_large = child.is_file && child.size >= LARGE_FILE_THRESHOLD;

            // 导航符独占三角家族：目录可进入→`▶`，文件为叶子→留空（与 Results 的 ▶/▼ 同族同义）。
            let chevron = if child.is_file { "  " } else { "▶ " };
            // 选择统一为复选框（四功能一致的选择词汇）；marked 再叠 danger 色 + 删除线做强化。
            let check = if is_marked { "[x] " } else { "[ ] " };
            let percent = if parent_size > 0 {
                (child.size as f64 / parent_size as f64 * 100.0) as u16
            } else {
                0
            };

            let filled = (bar_width as f64 * child.size as f64 / parent_size as f64) as usize;
            let bar: String = format!(
                "{}{}",
                "█".repeat(filled.min(bar_width)),
                "░".repeat(bar_width.saturating_sub(filled)),
            );

            // 名称色语义：待删=danger、超大文件=warning、普通文件=ink、目录=accent(可下钻)
            let name_color = if is_marked {
                theme::danger()
            } else if is_large {
                theme::warning()
            } else if child.is_file {
                theme::ink()
            } else {
                theme::accent()
            };

            let mut name_style = Style::default().fg(name_color);
            let mut bar_style = Style::default().fg(theme::accent_explore());
            if is_cursor {
                name_style = theme::cursor_highlight(name_style.add_modifier(Modifier::BOLD));
                bar_style = theme::cursor_highlight(bar_style);
            }
            if is_marked {
                name_style = name_style.add_modifier(Modifier::CROSSED_OUT);
            }

            // 大文件 `⚠ ` 前缀移到名字列（KTD8 第二通道）——与导航符 `▶` 分列，互不占位。
            let name_col = if is_large {
                format!("⚠ {}", child.name)
            } else {
                child.name.clone()
            };

            // 归因列（只读）：命中显示 `● 分类名`（字形 + 分类名，安全色），未命中留空。
            // 光标行不覆盖归因色——归因是独立认知通道，光标高亮只作用于名称/条形。
            // 单元格构造与大文件面板共用 `rows::attribution_span`（两处曾各写一份相同代码）。
            let attribution_span = rows::attribution_span(attribution);

            ListItem::new(Line::from(vec![
                // 统一行左段：导航符 + 复选框（marked 时 name_style 已叠 danger + 删除线）。
                Span::styled(format!("{chevron}{check}"), name_style),
                // 名称列按**显示宽度**裁剪并右填充到 24 列（`{:<24}` 按 char 数填充会因 CJK
                // 双宽错位，KTD9）。
                Span::styled(text::fit_width(&name_col, 24), name_style),
                attribution_span,
                Span::styled(
                    // {:>9}：humansize DECIMAL 最长 9 字符（如 `406.73 MB`），{:>8} 会被溢出
                    // 挤歪后续 %/体积条整行漂移 1 格（KTD9）。
                    format!(" {:>9} ", format_size(child.size, DECIMAL)),
                    Style::default().fg(theme::ink_muted()),
                ),
                Span::styled(
                    format!("{percent:>3}% "),
                    Style::default().fg(theme::ink_muted()),
                ),
                Span::styled(bar, bar_style),
            ]))
        })
        .collect();

    let list = List::new(items).block(
        Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::accent_explore())),
    );

    // 使用相对索引：cursor 在窗口切片中的位置
    let mut state = ListState::default();
    state.select(Some(cursor - window_start));
    f.render_stateful_widget(list, area, &mut state);

    // 右侧滚动条（内容超出一屏时才绘制）
    chrome::render_scrollbar(f, area, total, cursor);
}

/// 已完成分析的磁盘浏览器渲染（Analyzing 状态）
pub fn draw(f: &mut Frame, app: &App) {
    let (tree_root, nav_path, cursor) = match &app.state {
        AppState::Analyzing {
            tree_root,
            nav_path,
            cursor,
            ..
        } => (tree_root, nav_path, *cursor),
        _ => return,
    };
    let marked = &app.marked;

    let node = resolve_node(tree_root, nav_path);
    let breadcrumb_names = build_breadcrumb_names(tree_root, nav_path);

    // 3 段布局：header(3) / 列表(Min) / footer(1)
    let [header_area, list_area, footer_area] = chrome::three_row_layout(f.area());

    // header 左侧：面包屑；右侧：总大小 | 子项 | 已标记
    let left = build_breadcrumb_spans(&breadcrumb_names);
    let mut right = vec![
        Span::styled("总大小: ", Style::default().fg(theme::ink_muted())),
        Span::styled(
            format_size(node.size, DECIMAL),
            Style::default()
                .fg(theme::success())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  |  {} 个子项", node.children.len()),
            Style::default().fg(theme::ink_muted()),
        ),
    ];
    if !marked.is_empty() {
        right.push(Span::styled(
            format!("  |  已标记删除: {} 项", marked.len()),
            Style::default().fg(theme::danger()),
        ));
    }
    chrome::render_header(f, header_area, " 磁盘分析 ", &left, right);

    render_children_list(
        f,
        node,
        cursor,
        marked,
        list_area,
        " 文件列表 (按大小排序) ",
        false,
    );

    chrome::render_footer(f, footer_area, &crate::keymap::footer_line(&app.state, footer_area.width as usize));
}

/// `AnalyzingLive` 状态渲染：增量构建中的可导航界面
pub fn draw_live(f: &mut Frame, app: &App) {
    let (tree_root, nav_path, cursor, file_count, total_size, pinned_path) = match &app.state {
        AppState::AnalyzingLive {
            tree_root,
            nav_path,
            cursor,
            file_count,
            total_size,
            pinned_path,
            ..
        } => (tree_root, nav_path, *cursor, *file_count, *total_size, pinned_path.as_ref()),
        _ => return,
    };
    let marked = &app.marked;

    let node = resolve_node(tree_root, nav_path);
    let breadcrumb_names = build_breadcrumb_names(tree_root, nav_path);
    // 钉住：高亮行与滚动窗口都用**有效光标**，故流式重排时目标行自己移到新位置（KTD2/R11）。
    // 窗口起点必须同源——否则目标行会滑出视野，用户仍然看不到它。
    let cursor = effective_cursor(&node.children, pinned_path, cursor);

    // 3 段布局：header(3) / 列表(Min) / footer(1)
    let [header_area, list_area, footer_area] = chrome::three_row_layout(f.area());

    // header 左侧：面包屑
    let left = build_breadcrumb_spans(&breadcrumb_names);

    // header 右侧：spinner+扫描统计 | 总大小 | 子项 | (扫描中) | 已标记
    let spinner = chrome::spinner(app.tick);
    let mut right: Vec<Span> = vec![Span::styled(
        format!("{spinner} "),
        Style::default().fg(theme::activity()),
    )];
    if nav_path.is_empty() {
        right.push(Span::styled(
            format!(
                "已发现 {} 个文件, {}  |  ",
                file_count,
                format_size(total_size, DECIMAL),
            ),
            Style::default()
                .fg(theme::activity())
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        right.push(Span::styled(
            "扫描中...  |  ",
            Style::default()
                .fg(theme::activity())
                .add_modifier(Modifier::BOLD),
        ));
    }
    right.push(Span::styled(
        "总大小: ",
        Style::default().fg(theme::ink_muted()),
    ));
    right.push(Span::styled(
        format_size(node.size, DECIMAL),
        Style::default()
            .fg(theme::success())
            .add_modifier(Modifier::BOLD),
    ));
    right.push(Span::styled(
        format!("  |  {} 个子项", node.children.len()),
        Style::default().fg(theme::ink_muted()),
    ));
    right.push(Span::styled("  (扫描中)", Style::default().fg(theme::activity())));
    if !marked.is_empty() {
        right.push(Span::styled(
            format!("  |  已标记删除: {} 项", marked.len()),
            Style::default().fg(theme::danger()),
        ));
    }
    chrome::render_header(f, header_area, " 磁盘分析 ", &left, right);

    // 子项列表或空目录提示
    if node.children.is_empty() {
        let empty_hint = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                "  正在扫描此目录...",
                Style::default().fg(theme::ink_muted()),
            )),
        ])
        .block(
            Block::default()
                .title(" 文件列表 (实时更新) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::accent_explore())),
        );
        f.render_widget(empty_hint, list_area);
    } else {
        render_children_list(
            f,
            node,
            cursor,
            marked,
            list_area,
            " 文件列表 (实时更新, 按大小排序) ",
            true,
        );
    }

    chrome::render_footer(f, footer_area, &crate::keymap::footer_line(&app.state, footer_area.width as usize));
}

/// Sorting 过渡状态渲染：居中显示 spinner + "正在排序..."
pub fn draw_sorting(f: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(3),
        ])
        .split(f.area());

    let spinner = chrome::spinner(app.tick);

    let text = format!("{spinner} 正在排序...");
    let para = Paragraph::new(text)
        .block(
            Block::default()
                .title(" 磁盘分析 ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::accent())),
        )
        .style(
            Style::default()
                .fg(theme::activity())
                .add_modifier(Modifier::BOLD),
        )
        .alignment(ratatui::layout::Alignment::Center);
    f.render_widget(para, chunks[0]);

    chrome::render_footer(f, chunks[1], &crate::keymap::footer_line(&app.state, chunks[1].width as usize));
}

/// 构建面包屑导航 span 列表（供 header 左侧使用）
fn build_breadcrumb_spans(breadcrumb_names: &[String]) -> Vec<Span<'static>> {
    let mut breadcrumb_parts: Vec<Span> = Vec::new();
    for (i, name) in breadcrumb_names.iter().enumerate() {
        if i > 0 {
            breadcrumb_parts.push(Span::styled(
                " / ",
                Style::default().fg(theme::ink_muted()),
            ));
        }
        let is_last = i == breadcrumb_names.len() - 1;
        let style = if is_last {
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::accent())
        };
        breadcrumb_parts.push(Span::styled(name.clone(), style));
    }
    breadcrumb_parts
}

#[cfg(test)]
mod tests {
    use super::size_desc_order;
    use mc_core::models::DirNode;
    use std::path::PathBuf;

    fn file(name: &str, size: u64) -> DirNode {
        DirNode::new_file(PathBuf::from(name), name.to_string(), size)
    }

    #[test]
    fn size_desc_order_sorts_descending_and_is_stable() {
        // 大小 [10, 30, 20, 30]：等大小的 idx1 与 idx3 应保持插入序（稳定）
        let children = vec![
            file("a", 10),
            file("b", 30),
            file("c", 20),
            file("d", 30),
        ];
        let order = size_desc_order(&children);
        // 期望显示序：b(30@1), d(30@3), c(20@2), a(10@0)
        assert_eq!(order, vec![1, 3, 2, 0]);
    }

    #[test]
    fn size_desc_order_is_a_valid_permutation() {
        let children = vec![file("a", 5), file("b", 1), file("c", 9), file("d", 1)];
        let mut sorted = size_desc_order(&children);
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2, 3]); // 恰好是 0..n 的排列
    }

    #[test]
    fn size_desc_order_empty() {
        assert!(size_desc_order(&[]).is_empty());
    }

    // --- U2 钉住：按路径求有效光标 ---

    use super::{display_index_of, effective_cursor};

    #[test]
    fn display_index_of_is_inverse_of_size_desc_order() {
        // 存储序 [10, 30, 20] → 显示序 [b(1), c(2), a(0)]。
        let children = vec![file("a", 10), file("b", 30), file("c", 20)];
        assert_eq!(display_index_of(&children, 1), Some(0), "最大项画在第 0 行");
        assert_eq!(display_index_of(&children, 2), Some(1));
        assert_eq!(display_index_of(&children, 0), Some(2));
        assert_eq!(display_index_of(&children, 9), None, "越界存储索引应兜底 None");
    }

    #[test]
    fn effective_cursor_without_pin_returns_raw_cursor() {
        let children = vec![file("a", 10), file("b", 30)];
        assert_eq!(effective_cursor(&children, None, 1), 1, "未钉住时原样返回");
    }

    #[test]
    fn effective_cursor_follows_pinned_path_across_rearrange() {
        // AE2：跳转后目标在第 0 行；同层另一项体积增长排到它之前，有效光标随目标下移。
        let target = PathBuf::from("target");
        let mut children = vec![file("target", 500), file("sibling", 10)];
        assert_eq!(
            effective_cursor(&children, Some(&target), 0),
            0,
            "初始：target 最大，显示序 0"
        );

        // sibling 长大到 900：显示序变为 [sibling, target]
        children[1] = file("sibling", 900);
        assert_eq!(
            effective_cursor(&children, Some(&target), 0),
            1,
            "重排后有效光标应随 target 下移到第 1 行，而非仍指第 0 行的 sibling"
        );
    }

    #[test]
    fn effective_cursor_degrades_to_noop_for_stale_pin() {
        // 钉住路径不在当前层（已切层或已被剪除）→ 退化为原 cursor，不 panic。
        let children = vec![file("a", 10), file("b", 30)];
        let gone = PathBuf::from("removed");
        assert_eq!(effective_cursor(&children, Some(&gone), 1), 1);
        // 空层同样兜底
        assert_eq!(effective_cursor(&[], Some(&gone), 0), 0);
    }

    // --- U3 归因渲染（只读认知标注）---

    /// 渲染 `draw_live` 一次，返回被**高亮**（光标行）的那一行所含的文本。
    ///
    /// 靠 `theme::cursor_highlight` 的两种表达定位：有色终端下它设背景色，`NO_COLOR` 下
    /// 改用 `REVERSED` 修饰符——两者都认，故本测试不受环境色彩开关影响。
    /// 比断言整屏文本更精确：它回答的正是"用户眼里高亮的是哪一项"。
    fn highlighted_row_of_live(app: &App) -> String {
        use ratatui::style::{Color, Modifier};

        let backend = TestBackend::new(100, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw_live(f, app)).unwrap();
        let buf = terminal.backend().buffer().clone();
        for y in 0..buf.area.height {
            // 判据取 `theme::cursor_highlight` 的两种表达：有色终端设 DarkGray 背景，
            // `NO_COLOR` 下改用 REVERSED——两者都认，故不受环境色彩开关影响。
            // 不能只判"背景非默认"：ratatui 把普通单元格写成 `bg(Color::Reset)`，
            // 它与 `Style::default().bg`（None）并不相等，会把标题行也误判成光标行。
            let is_cursor_row = (0..buf.area.width).any(|x| {
                let style = buf[(x, y)].style();
                style.bg == Some(Color::DarkGray)
                    || style.add_modifier.contains(Modifier::REVERSED)
            });
            if is_cursor_row {
                return (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>();
            }
        }
        String::new()
    }

    /// live 态 app：根下给定 children，`pinned_path` 钉住某路径，裸 cursor 恒 0。
    fn live_app_pinned(children: Vec<DirNode>, pinned: Option<PathBuf>) -> App {
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".to_string());
        root.size = children.iter().map(|c| c.size).sum();
        root.children = children;
        let mut app = App::new();
        app.state = AppState::AnalyzingLive {
            tree_root: root,
            nav_path: Vec::new(),
            cursor: 0,
            cursor_stack: Vec::new(),
            file_count: 0,
            total_size: 0,
            user_navigated: true,
            pinned_path: pinned,
        };
        app
    }

    #[test]
    fn draw_live_highlights_pinned_row_after_rearrange() {
        // 评审发现的覆盖缺口：`draw_live` 消费 `effective_cursor` 这一行此前无任何测试，
        // 把它改回裸 cursor 全部单测照样绿——而它正是"用户眼里高亮在哪"的唯一决定者。
        // AE2 的渲染侧证据：目标被长大的兄弟挤到下方后，高亮必须跟着目标走。
        let target = PathBuf::from("/r/target.bin");

        // 重排前：target 最大 → 高亮就在它身上。
        let before = live_app_pinned(
            vec![file("/r/target.bin", 500), file("/r/sibling.bin", 10)],
            Some(target.clone()),
        );
        assert!(
            highlighted_row_of_live(&before).contains("target.bin"),
            "重排前高亮应在钉住的目标上"
        );

        // 重排后：sibling 长大到 900，显示序变 [sibling, target]，裸 cursor 仍是 0。
        let after = live_app_pinned(
            vec![file("/r/target.bin", 500), file("/r/sibling.bin", 900)],
            Some(target),
        );
        let row = highlighted_row_of_live(&after);
        assert!(
            row.contains("target.bin"),
            "重排后高亮必须仍在目标上，实际高亮行：{row}"
        );
        assert!(
            !row.contains("sibling.bin"),
            "不得高亮挤到第 0 行的 sibling，实际高亮行：{row}"
        );
    }

    #[test]
    fn draw_live_without_pin_highlights_bare_cursor_row() {
        // 对照：未钉住时高亮就是裸 cursor 所指的显示行（此处 0 → 当前最大项）。
        let app = live_app_pinned(
            vec![file("/r/target.bin", 500), file("/r/sibling.bin", 900)],
            None,
        );
        assert!(
            highlighted_row_of_live(&app).contains("sibling.bin"),
            "未钉住时高亮应落在显示序 0（当前最大项）"
        );
    }

    use super::{draw, draw_live, ATTRIBUTION_COL_WIDTH};

    use crate::app::{App, AppState};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn dir(path: PathBuf, name: &str, size: u64) -> DirNode {
        let mut d = DirNode::new_dir(path, name.to_string());
        d.size = size;
        d
    }

    /// 构造一棵 finalized（Analyzing）树，根下含一个命中内置规则的缓存目录和一个未识别目录。
    fn analyzing_app_with(children: Vec<DirNode>) -> App {
        let home = mc_core::platform::get_home_dir();
        let mut root = dir(home.clone(), "home", 0);
        root.size = children.iter().map(|c| c.size).sum();
        root.children = children;
        let mut app = App::new();
        app.state = AppState::Analyzing {
            tree_root: root.into(),
            nav_path: Vec::new(),
            cursor: 0,
            cursor_stack: Vec::new(),
        };
        app
    }

    fn render_text(app: &App) -> String {
        let backend = TestBackend::new(100, 44);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    }

    #[test]
    fn analyzer_renders_attribution_for_rule_hit_node() {
        // Library/Caches 命中内置系统缓存规则（Safe）→ 行内应出现安全字形 ● + 分类名。
        let home = mc_core::platform::get_home_dir();
        let caches = dir(home.join("Library/Caches"), "Caches", 100);
        let app = analyzing_app_with(vec![caches]);
        let text = render_text(&app);
        assert!(text.contains('●'), "命中 Safe 规则的目录应显示安全字形 ●");
    }

    #[test]
    fn analyzer_renders_neutral_for_unrecognized_node() {
        // 未命中任何内置规则的目录（Documents）→ 归因列留空，不出现任何安全字形。
        let home = mc_core::platform::get_home_dir();
        let docs = dir(home.join("Documents"), "Documents", 100);
        let app = analyzing_app_with(vec![docs]);
        let text = render_text(&app);
        assert!(
            !text.contains('●') && !text.contains('◆') && !text.contains('✕'),
            "未识别目录不应渲染任何安全字形（中性态）"
        );
    }

    #[test]
    fn attribution_rendering_does_not_touch_marked_or_cursor() {
        // 只读不变量（R5）：渲染归因不修改 marked / cursor / 状态。
        let home = mc_core::platform::get_home_dir();
        let caches = dir(home.join("Library/Caches"), "Caches", 100);
        let app = analyzing_app_with(vec![caches]);
        assert!(app.marked.is_empty(), "渲染前 marked 为空");
        let _ = render_text(&app);
        assert!(app.marked.is_empty(), "渲染归因绝不写入 marked");
        if let AppState::Analyzing { cursor, .. } = &app.state {
            assert_eq!(*cursor, 0, "渲染归因不移动光标");
        } else {
            panic!("状态应仍为 Analyzing");
        }
    }

    #[test]
    fn attribution_col_width_is_reserved() {
        // 归因列宽为固定预算，保证 bar_width 计算减去它、列不漂移（KTD9 同源约束）。
        assert_eq!(ATTRIBUTION_COL_WIDTH, 12);
    }
}
