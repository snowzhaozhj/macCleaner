//! 大文件清单面板（只读模态覆盖层）。
//!
//! 目录体积树擅长回答「哪个目录大」，回答不了「哪个单文件大」——后者天然分布在深处
//! （VM 镜像、模型权重、Xcode 产物、容器数据库、录屏）。本面板跨层列出超阈值文件。
//!
//! **纯只读**：不渲染复选框、不接受标记键、不提供删除入口（见 `App::large_files` 的契约）。
//! 归因只对**当前可见窗口**的路径查一次内置规则，与既有 analyzer 行的做法一致。

use crate::app::{App, LargeFilePanel};
use crate::theme;
use crate::ui::rows::{self, ATTRIBUTION_COL_WIDTH};
use crate::ui::{chrome, text};
use humansize::{format_size, DECIMAL};
use mc_core::rules::attributions_for_paths;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};
use ratatui::Frame;
use std::path::PathBuf;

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
    out.push_str(" (Enter 跳到所在层 · F/Esc 关闭) ");
    out
}

pub fn draw(f: &mut Frame, app: &App) {
    let Some(panel) = &app.large_files else {
        return;
    };

    let screen = f.area();
    // 极窄/极矮终端下直接不画：覆盖层至少要容下上下边框 + 一行内容，否则宁可让下层界面
    // 保持完整，也不要画一个溢出屏幕的框（`.max(3)` 那种下限会算出比屏幕还高的 area）。
    if screen.height < 3 || screen.width < 4 {
        return;
    }
    let width = (screen.width * 9 / 10).max(20).min(screen.width);
    let rows = u16::try_from(panel.report.files.len().max(1)).unwrap_or(u16::MAX);
    let height = rows.saturating_add(2).min(screen.height);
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

            ListItem::new(Line::from(vec![
                Span::styled(
                    format!(" {:>SIZE_COL_WIDTH$} ", format_size(file.size, DECIMAL)),
                    Style::default().fg(theme::ink_muted()),
                ),
                // 归因单元格与 analyzer 节点行共用同一构造（命中 = 字形 + 分类名，未命中留空）。
                rows::attribution_span(attribution),
                // 完整路径（home 缩写为 ~、过长中段省略）：清单跨层列出，路径是"它在哪"的
                // 唯一线索，故给完整路径而非仅文件名（Enter 可据此跳到所在层）。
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
    fn title_advertises_the_jump_key() {
        // 跳转是本轮新增能力：面板标题必须把 Enter 说出来，否则用户发现不了它。
        let t = title(&LargeFilePanel::new(report(3, 3), None));
        assert!(t.contains("Enter"), "标题应告知 Enter 可跳转：{t}");
    }

    /// 在给定尺寸的终端里真渲染一次面板，返回屏幕文本（尺寸过小的情况只验不 panic）。
    fn render_at(width: u16, height: u16, panel: LargeFilePanel) -> String {
        use crate::app::App;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut app = App::new();
        app.large_files = Some(panel);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, &app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    }

    #[test]
    fn renders_rows_with_size_and_path() {
        // 注：TestBackend 缓冲里宽字符后会补一个空格单元（"大 文 件"），故与既有 analyzer
        // 渲染测试一致——只对 ASCII 与字形断言，中文文案由 `title()` 的三条单测覆盖。
        let screen = render_at(100, 20, LargeFilePanel::new(report(2, 2), None));
        assert!(screen.contains("f0.bin"), "应渲染出清单里的文件名");
        assert!(screen.contains("104.86 MB"), "应渲染出人类可读的大小列");
    }

    #[test]
    fn renders_shared_attribution_cell_for_rule_hit() {
        // 命中内置规则的路径应出现安全字形——证明面板确实接上了与 analyzer 行共用的
        // `rows::attribution_span`，而不是把归因列漏掉或另写一份。
        let hit = mc_core::platform::get_home_dir().join("Library/Caches/big.bin");
        let panel = LargeFilePanel::new(
            LargeFileReport {
                files: vec![LargeFile { path: hit, size: DEFAULT_LARGE_FILE_THRESHOLD }],
                total_matched: 1,
                threshold: DEFAULT_LARGE_FILE_THRESHOLD,
            },
            None,
        );
        let screen = render_at(100, 20, panel);
        assert!(screen.contains('●'), "命中 Safe 规则的大文件应显示安全字形 ●");
    }

    #[test]
    fn tiny_terminal_does_not_overflow_or_panic() {
        // 覆盖层至少要容下上下边框 + 一行内容；比这更矮的终端直接不画，
        // 而不是算出一个比屏幕还高的 area（会溢出/panic）。
        for (w, h) in [(80_u16, 2_u16), (80, 1), (3, 10), (1, 1)] {
            let _ = render_at(w, h, LargeFilePanel::new(report(5, 5), None));
        }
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
