//! 大文件清单面板（只读模态覆盖层）。
//!
//! 目录体积树擅长回答「哪个目录大」，回答不了「哪个单文件大」——后者天然分布在深处
//! （VM 镜像、模型权重、Xcode 产物、容器数据库、录屏）。本面板跨层列出超阈值文件。
//!
//! **纯只读**：不渲染复选框、不接受标记键、不提供删除入口（见 `App::large_files` 的契约）。
//! 归因只对**当前可见窗口**的路径查一次内置规则，与既有 analyzer 行的做法一致。

use crate::app::{App, LargeFilePanel};
use crate::theme;
use crate::ui::{chrome, text};
use humansize::{format_size, DECIMAL};
use mc_core::rules::attributions_for_paths;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};
use ratatui::Frame;
use std::path::PathBuf;

/// 归因列宽（字形 + 空格 + 分类名裁剪宽度），与 analyzer 行的归因列同宽。
const ATTRIBUTION_COL_WIDTH: usize = 12;
/// 大小列宽：humansize DECIMAL 最长 9 字符（如 `406.73 MB`）。
const SIZE_COL_WIDTH: usize = 9;

/// 面板标题：阈值 + 计数 + （扫描期）快照时点。
///
/// 截断时**必须**带上未截断的真实总数——否则用户会把「显示的 200 个」当成全部大文件。
fn title(panel: &LargeFilePanel) -> String {
    let report = &panel.report;
    let threshold = format_size(report.threshold, DECIMAL);
    let mut out = if report.is_truncated() {
        format!(
            " 大文件 ≥ {threshold} · 共 {} 个，显示最大 {} 个",
            report.total_matched,
            report.files.len()
        )
    } else {
        format!(" 大文件 ≥ {threshold} · {} 个", report.files.len())
    };
    if let Some(count) = panel.at_file_count {
        // 扫描仍在进行：内容是快照而非实时，标注时点以免被误认为实时。
        use std::fmt::Write as _;
        let _ = write!(out, " · 快照于 {count} 个文件");
    }
    out.push_str(" (F/Esc 关闭) ");
    out
}

pub fn draw(f: &mut Frame, app: &App) {
    let Some(panel) = &app.large_files else {
        return;
    };

    let screen = f.area();
    let width = (screen.width * 9 / 10).max(20).min(screen.width);
    let rows = u16::try_from(panel.report.files.len().max(1)).unwrap_or(u16::MAX);
    let height = rows.saturating_add(2).min(screen.height).max(3);
    let area = Rect {
        x: screen.x + (screen.width.saturating_sub(width)) / 2,
        y: screen.y + (screen.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(Clear, area);

    let block = Block::default()
        .title(title(panel))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent_explore()));

    if panel.report.files.is_empty() {
        // 空态中性表达：没有大文件是好消息，不该渲染成异常。
        let threshold = format_size(panel.report.threshold, DECIMAL);
        f.render_widget(
            Paragraph::new(format!("\n  未发现超过 {threshold} 的文件"))
                .style(Style::default().fg(theme::ink_muted()))
                .block(block),
            area,
        );
        return;
    }

    let total = panel.report.files.len();
    let visible_height = chrome::list_visible_height(area);
    if visible_height == 0 {
        f.render_widget(block, area);
        return;
    }
    let cursor = panel.cursor.min(total.saturating_sub(1));
    let window_start = chrome::window_start(cursor, visible_height);
    let window_end = (window_start + visible_height).min(total);

    // 归因只查可见窗口（`attributions_for_paths` 内部只加载一次内置规则），不整表不逐帧全查。
    let visible_paths: Vec<PathBuf> = panel.report.files[window_start..window_end]
        .iter()
        .map(|file| file.path.clone())
        .collect();
    let attributions = attributions_for_paths(&visible_paths);

    // 路径列吃掉剩余宽度：边框 2 + 大小列 + 空格 + 归因列 + 两侧留白。
    let path_width = (area.width as usize)
        .saturating_sub(SIZE_COL_WIDTH + ATTRIBUTION_COL_WIDTH + 6)
        .max(12);

    let items: Vec<ListItem> = (window_start..window_end)
        .map(|idx| {
            let file = &panel.report.files[idx];
            let attribution = attributions[idx - window_start].as_ref();
            let mut path_style = Style::default().fg(theme::warning());
            if idx == cursor {
                path_style = theme::cursor_highlight(path_style.add_modifier(Modifier::BOLD));
            }

            // 归因列：命中显示 `● 分类名`（安全色），未命中留空——不能用留白暗示「安全可删」，
            // 也不能渲染成负面提示；标题里的「未识别」语义由留空 + 无字形共同表达。
            let attribution_span = match attribution {
                Some(attr) => Span::styled(
                    text::fit_width(
                        &format!("{} {}", theme::safety_symbol(attr.safety), attr.category),
                        ATTRIBUTION_COL_WIDTH,
                    ),
                    Style::default().fg(theme::safety_color(attr.safety)),
                ),
                None => Span::raw(" ".repeat(ATTRIBUTION_COL_WIDTH)),
            };

            ListItem::new(Line::from(vec![
                Span::styled(
                    format!(" {:>SIZE_COL_WIDTH$} ", format_size(file.size, DECIMAL)),
                    Style::default().fg(theme::ink_muted()),
                ),
                attribution_span,
                // 完整路径（home 缩写为 ~、过长中段省略）：只读面板不提供跳转，路径是用户
                // 手动导航过去的唯一线索，故给完整路径而非仅文件名。
                Span::styled(text::ellipsize_path(&file.path, path_width), path_style),
            ]))
        })
        .collect();

    let mut state = ListState::default();
    state.select(Some(cursor - window_start));
    f.render_stateful_widget(List::new(items).block(block), area, &mut state);
    chrome::render_scrollbar(f, area, total, cursor);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::large_files::{LargeFile, LargeFileReport, DEFAULT_LARGE_FILE_THRESHOLD};

    fn report(files: usize, total_matched: usize) -> LargeFileReport {
        LargeFileReport {
            files: (0..files)
                .map(|i| LargeFile {
                    path: PathBuf::from(format!("/tmp/f{i}.bin")),
                    size: DEFAULT_LARGE_FILE_THRESHOLD + i as u64,
                })
                .collect(),
            total_matched,
            threshold: DEFAULT_LARGE_FILE_THRESHOLD,
        }
    }

    #[test]
    fn title_omits_count_disclosure_when_not_truncated() {
        let panel = LargeFilePanel::new(report(3, 3), None);
        let t = title(&panel);
        assert!(t.contains("3 个"));
        assert!(!t.contains("共 "), "未截断时不该出现「共 M 个」");
        assert!(!t.contains("快照于"), "完整树快照不标注时点");
    }

    #[test]
    fn title_discloses_real_total_when_truncated() {
        let panel = LargeFilePanel::new(report(2, 57), None);
        let t = title(&panel);
        assert!(t.contains("共 57 个"), "必须披露未截断的真实总数");
        assert!(t.contains("显示最大 2 个"));
    }

    #[test]
    fn title_marks_snapshot_point_during_live_scan() {
        let panel = LargeFilePanel::new(report(1, 1), Some(123_456));
        assert!(
            title(&panel).contains("快照于 123456 个文件"),
            "扫描期必须标注快照时点，避免被误认为实时"
        );
    }

    #[test]
    fn cursor_clamps_on_empty_and_single_item() {
        let mut empty = LargeFilePanel::new(report(0, 0), None);
        empty.cursor_down(5);
        empty.cursor_bottom();
        assert_eq!(empty.cursor, 0, "空清单光标恒 0，不得下溢");

        let mut one = LargeFilePanel::new(report(1, 1), None);
        one.cursor_down(9);
        assert_eq!(one.cursor, 0);
        one.cursor_up(9);
        assert_eq!(one.cursor, 0);
    }

    #[test]
    fn cursor_moves_within_bounds() {
        let mut panel = LargeFilePanel::new(report(10, 10), None);
        panel.cursor_down(3);
        assert_eq!(panel.cursor, 3);
        panel.cursor_up(1);
        assert_eq!(panel.cursor, 2);
        panel.cursor_bottom();
        assert_eq!(panel.cursor, 9, "G 到末项");
        panel.cursor_down(100);
        assert_eq!(panel.cursor, 9, "末项之后不越界");
        panel.cursor_top();
        assert_eq!(panel.cursor, 0);
        panel.cursor_up(100);
        assert_eq!(panel.cursor, 0, "首项之前不下溢");
    }
}
