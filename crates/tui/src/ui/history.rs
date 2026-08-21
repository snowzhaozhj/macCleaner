//! History 页渲染：账本摘要列表 + 当前行详情（物理状态、覆盖声明、撤销结果）。
//!
//! 布局沿用 `results.rs` 的 [header(3), body(Min), footer(1)] 再把 body 切成列表 + 详情；
//! 滚动窗口与滚动条走 `chrome` 的同一真源，故与鼠标命中测试天然同源。
//!
//! **诚实呈现的三条纪律**（本页最容易出错的地方）：
//! - 五类物理状态各有独立文案，未知只说"无法判断"，绝不落进"已无法放回"这种具体断言（R7）。
//! - 探测是**时点快照**，文案不把它写成"可以恢复"的承诺；列表标注快照时点（R4）。
//! - 覆盖声明必须点名两类缺口，不给"所有清理都会记录"这类会被证伪的笼统承诺（R15）。

use crate::app::{App, HistoryView, ProbeState, UndoOutcome};
use crate::history::{humanize_age, now_unix_secs, LEDGER_COVERAGE_NOTE, LEDGER_SCOPE_DETAIL};
use crate::theme;
use crate::ui::{chrome, text};
use humansize::{format_size, DECIMAL};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use ratatui::Frame;

/// 详情面板高度（含上下边框）。比 Results 的 5 高：这里要放分类构成、五类物理状态、
/// 覆盖声明与撤销结果，挤在 3 行内会让状态文案被裁掉——而那正是本页最不该省的信息。
const DETAIL_HEIGHT: u16 = 11;

/// 把 body 切成 (列表, 详情)。高度不足时折叠详情，只保留列表（窄终端降级，R3/U3）。
pub(crate) fn split_body(body: Rect) -> (Rect, Option<Rect>) {
    if body.height <= DETAIL_HEIGHT + 3 {
        return (body, None);
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(DETAIL_HEIGHT)])
        .split(body);
    (chunks[0], Some(chunks[1]))
}

/// 按当前状态渲染底部键位提示。三个屏（加载/恢复中/浏览）共用，避免同一条
/// `keymap::footer_line(&app.state, width)` 调用散落成三份而各自漂移。
fn render_state_footer(f: &mut Frame, area: Rect, app: &App) {
    chrome::render_footer(
        f,
        area,
        &crate::keymap::footer_line(&app.state, area.width as usize),
    );
}

/// 两个过渡屏（加载中 / 恢复中）的共用骨架：header + 单个边框盒 + footer。
///
/// 抽出来是因为二者除了文案与边框色之外逐字相同；分开写会让"加载屏改了布局、恢复屏没改"
/// 成为可能，而它们本该是同一种屏的两个实例。差异全部收在参数里，读参数就能看出区别。
fn draw_transient_screen(
    f: &mut Frame,
    app: &App,
    header_title: &str,
    header_note: &str,
    body_title: &str,
    body_lines: Vec<Line<'static>>,
    border: ratatui::style::Color,
) {
    let [header, body, footer] = chrome::three_row_layout(f.area());
    chrome::render_header(
        f,
        header,
        header_title,
        &[Span::styled(
            header_note.to_string(),
            Style::default().fg(theme::ink_muted()),
        )],
        vec![],
    );
    f.render_widget(
        Paragraph::new(body_lines).block(
            Block::default()
                .title(body_title.to_string())
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border)),
        ),
        body,
    );
    render_state_footer(f, footer, app);
}

/// spinner + 一行说明，两个过渡屏的首行同款。
fn spinner_line(app: &App, text: &str, bold: bool) -> Line<'static> {
    let mut style = Style::default().fg(theme::ink());
    if bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    Line::from(vec![
        Span::styled(
            format!("  {} ", chrome::spinner(app.tick)),
            Style::default().fg(theme::activity()),
        ),
        Span::styled(text.to_string(), style),
    ])
}

/// 加载中：单行提示 + spinner。按 q/Esc 可退出（只读任务的结果由代次丢弃）。
pub fn draw_loading(f: &mut Frame, app: &App) {
    draw_transient_screen(
        f,
        app,
        " 清理历史 ",
        "读取账本…",
        " 清理历史 ",
        vec![spinner_line(app, "正在读取清理账本…", false)],
        theme::accent(),
    );
}

/// 撤销进行中：明确告知正在移动文件、且退出会等待（R16 的渲染侧表达）。
pub fn draw_undoing(f: &mut Frame, app: &App) {
    let run_id = match &app.state {
        crate::app::AppState::Undoing { run_id } => run_id.clone(),
        _ => String::new(),
    };
    draw_transient_screen(
        f,
        app,
        " 清理历史 · 恢复中 ",
        "正在从废纸篓放回…",
        " 恢复中 ",
        vec![
            spinner_line(app, "正在把这次清理的项放回原址…", true),
            Line::from(""),
            Line::from(Span::styled(
                format!("  运行 ID: {run_id}"),
                Style::default().fg(theme::ink_muted()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  文件正在移动，此时退出会等待其完成，不会中途终止。",
                Style::default().fg(theme::warning()),
            )),
        ],
        theme::warning(),
    );
}

/// 浏览态主渲染。
pub fn draw(f: &mut Frame, app: &App) {
    let [header_area, body_area, footer_area] = chrome::three_row_layout(f.area());
    let (list_area, detail_area) = split_body(body_area);
    let Some(view) = app.history.as_ref() else {
        // 理论不可达（History 态恒有视图），但渲染层不为此 panic。
        f.render_widget(
            Paragraph::new("  没有历史快照").block(Block::default().borders(Borders::ALL)),
            body_area,
        );
        return;
    };

    render_header(f, header_area, view);
    render_list(f, list_area, view);
    if let Some(area) = detail_area {
        render_detail(f, area, view);
    }
    render_state_footer(f, footer_area, app);
}

fn render_header(f: &mut Frame, area: Rect, view: &HistoryView) {
    let now = now_unix_secs();
    let snapshot_age = humanize_age(now.saturating_sub(view.loaded_at));
    let left = vec![
        Span::styled("账本: ", Style::default().fg(theme::ink_muted())),
        Span::styled(view.listing.ledger_path.clone(), Style::default().fg(theme::ink())),
    ];
    // 快照时点必须标出来（R4）：这不是实时视图，用户看到的是取样那一刻的账本。
    let right = vec![
        Span::styled("快照于 ", Style::default().fg(theme::ink_muted())),
        Span::styled(snapshot_age, Style::default().fg(theme::accent())),
        Span::styled("  (r 刷新)", Style::default().fg(theme::ink_muted())),
    ];
    chrome::render_header(f, area, " 清理历史 ", &left, right);
}

/// 列表标题：条数 + 截断披露 + 坏行披露（R3）。两类披露都只在真的发生时出现。
fn list_title(view: &HistoryView) -> String {
    use std::fmt::Write as _;

    let mut title = format!(" 清理记录 ({} 条", view.len());
    if view.listing.truncated() {
        let _ = write!(title, "，共 {} 条", view.listing.total_matched);
    }
    if view.listing.skipped_lines > 0 {
        let _ = write!(title, "，{} 行无法解析已跳过", view.listing.skipped_lines);
    }
    title.push_str(") ");
    title
}

fn render_list(f: &mut Frame, area: Rect, view: &HistoryView) {
    let block = Block::default()
        .title(list_title(view))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()));

    // 加载失败：把原因显示出来，不伪装成"暂无记录"。
    if let Some(err) = &view.load_error {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!("  {err}"),
                Style::default().fg(theme::danger()),
            )))
            .block(block)
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }
    // 正常空态（R3/AE2）：账本不存在或为空都走这里，且顺带给出覆盖声明——
    // 空列表最容易被误读成"我的清理都没被记录"，此处必须说清记录了什么。
    if view.len() == 0 {
        let lines = vec![
            Line::from(Span::styled(
                "  暂无清理记录。",
                Style::default().fg(theme::ink()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                // 不再只提 Clean 与 Purge：五类命令现在全都记账，只列两类会让用过卸载或
                // 分析器删除的用户以为自己那次不算。这一句独立于覆盖声明常量，是第二个
                // 说谎点——改常量而漏改它，同一页就会自相矛盾。
                "  运行任一清理命令后，记录会在此累计。",
                Style::default().fg(theme::ink_muted()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                format!("  {LEDGER_COVERAGE_NOTE}"),
                Style::default().fg(theme::ink_muted()),
            )),
            Line::from(""),
            // 补充说明只在空态给：这里有版面，而列表头没有。内容是主声明装不下、
            // 但不说就会被证伪的三件事（卸载的按面语义差异、analyze 的来源、账本记什么且可整份删除）。
            Line::from(Span::styled(
                format!("  {LEDGER_SCOPE_DETAIL}"),
                Style::default().fg(theme::ink_muted()),
            )),
        ];
        f.render_widget(
            Paragraph::new(lines).block(block).wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let total = view.len();
    let cursor = view.cursor.min(total.saturating_sub(1));
    let visible = chrome::list_visible_height(area);
    let start = chrome::window_start(cursor, visible);
    let end = (start + visible).min(total);
    let now = now_unix_secs();
    // 类型列宽是**列**属性，与 `now` 一样在循环外算一次。取最长命令标签 + 1 空格分隔，
    // 不写魔数：写死的 8 会把 `uninstall`（9 宽）截成 `uninstal…`，且下一次新增变体时
    // 又会静默截断一次。
    let cmd_col_w = mc_core::history::command_label_width() + 1;

    let items: Vec<ListItem> = (start..end)
        .filter_map(|display_idx| {
            // 一律经置换取值（`.get()` 语义）：陈旧坐标退化为跳过该行，不 panic、不错位。
            let summary = view.summary_at_display(display_idx)?;
            let is_cursor = display_idx == cursor;
            let expanded = view.expanded.as_deref() == Some(summary.run_id.as_str());

            let mut style = Style::default().fg(theme::ink());
            if is_cursor {
                style = theme::cursor_highlight(style.add_modifier(Modifier::BOLD));
            }
            let marker = if expanded { "▼" } else { "▶" };
            // 探测结论只在已就绪且确有可放回项时才给正向提示，其余一律不暗示可恢复。
            let hint = match view.probe_of(&summary.run_id) {
                Some(ProbeState::Probing) => "  探测中…".to_string(),
                Some(ProbeState::Ready(c)) if c.restored > 0 => {
                    format!("  可放回 {} 项", c.restored)
                }
                Some(ProbeState::Ready(_)) => "  无可自动放回项".to_string(),
                Some(ProbeState::Failed(_)) => "  无法判断".to_string(),
                None => String::new(),
            };
            Some(ListItem::new(Line::from(vec![
                Span::styled(format!(" {marker} "), style),
                Span::styled(
                    text::fit_width(&humanize_age(now.saturating_sub(summary.timestamp)), 10),
                    style,
                ),
                Span::styled(text::fit_width(&summary.command, cmd_col_w), style),
                Span::styled(
                    format!("{:>10}", format_size(summary.freed, DECIMAL)),
                    Style::default().fg(theme::ink_muted()),
                ),
                Span::styled(
                    format!("  {:>5} 项", summary.count),
                    Style::default().fg(theme::ink_muted()),
                ),
                Span::styled(hint, Style::default().fg(theme::ink_muted())),
            ])))
        })
        .collect();

    f.render_widget(List::new(items).block(block), area);
    chrome::render_scrollbar(f, area, total, cursor);
}

/// 五类物理状态的文案（R7）。
///
/// 每一档都只说该档**确实证明了**的事。`Failed` 与"未探测"都只能说"无法判断"——
/// 把它们折进"已无法自动放回"就是在用一个不知道的事实做具体断言
/// （见 `docs/solutions/logic-errors/fallback-branch-asserts-what-it-cannot-know.md`）。
fn physical_state_lines(
    counts: &crate::history::RestoreCounts,
    ledger_restorable_total: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut row = |label: &str, n: usize, color| {
        if n > 0 {
            lines.push(Line::from(vec![
                Span::styled("    ● ", Style::default().fg(color)),
                Span::styled(format!("{label}: {n} 项"), Style::default().fg(theme::ink())),
            ]));
        }
    };
    row("此刻可放回", counts.restored, theme::success());
    row("已在原处", counts.already_at_original, theme::success());
    row("仍在废纸篓但原址被占用", counts.skipped_target_occupied, theme::warning());
    row("已无法自动放回（废纸篓落点缺失）", counts.skipped_trash_missing, theme::ink_muted());
    row("探测失败，无法判断", counts.failed, theme::danger());
    if lines.is_empty() {
        // 全零计数有**两种**成因，必须分开说（R7：未知只能说无法判断）。
        //
        // - 账本里这条本来就没有落点映射（`restorable_total == 0`）：这是个账本事实，
        //   无需探测即可断言"没有可确定性放回的落点"。
        // - 账本记着有映射，探测却回了全零：那意味着 `probe_run_at` 没能命中这条记录——
        //   账本读不出来（权限/被移走，`history::load` 对读失败返回空列表）、或那一行已不在。
        //   此时**不知道**东西还能不能放回，只能说无法判断；说成"没有落点记录"是在用一个
        //   不知道的事实做具体断言（跨模型评审发现）。
        let text = if ledger_restorable_total == 0 {
            "    这次清理没有可确定性放回的落点记录"
        } else {
            "    无法判断此刻能否放回：账本中已读不到这条记录的落点信息"
        };
        lines.push(Line::from(Span::styled(
            text,
            Style::default().fg(theme::ink_muted()),
        )));
    }
    lines
}

/// 撤销结果与探测—执行落差（R8/R9）。
fn undo_result_lines(outcome: &UndoOutcome) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let c = &outcome.report.counts;
    if outcome.report.no_mapping {
        // 空报告既不是成功也不是失败（R8）。
        lines.push(Line::from(Span::styled(
            "  上次撤销：这条记录没有可确定性放回的落点，未执行任何放回",
            Style::default().fg(theme::ink_muted()),
        )));
        return lines;
    }
    lines.push(Line::from(Span::styled(
        format!(
            "  上次撤销：放回 {} 项，跳过 {} 项，失败 {} 项",
            c.restored,
            c.already_at_original + c.skipped_target_occupied + c.skipped_trash_missing,
            c.failed
        ),
        Style::default()
            .fg(if c.failed > 0 { theme::warning() } else { theme::success() })
            .add_modifier(Modifier::BOLD),
    )));
    // 落差只在真的有落差时披露，且明说是"探测之后世界变了"，不把旧探测写成承诺。
    if let Some((probed, restored)) = outcome.probe_execution_gap() {
        lines.push(Line::from(Span::styled(
            format!(
                "  探测时可放回 {probed} 项，实际放回 {restored} 项——期间落点状态已改变",
            ),
            Style::default().fg(theme::warning()),
        )));
    }
    lines
}

fn render_detail(f: &mut Frame, area: Rect, view: &HistoryView) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::border_subtle()))
        .title(" 详情 ");

    let mut lines: Vec<Line> = Vec::new();

    // 最近一次撤销的结果排在最前：它是用户刚做的动作，最该被看到。
    if let Some(outcome) = &view.last_undo {
        lines.extend(undo_result_lines(outcome));
        lines.push(Line::from(""));
    }

    match view.summary_at_display(view.cursor) {
        None => lines.push(Line::from(Span::styled(
            "  没有选中的记录",
            Style::default().fg(theme::ink_muted()),
        ))),
        Some(summary) => {
            lines.push(Line::from(vec![
                Span::styled("  运行 ID: ", Style::default().fg(theme::ink_muted())),
                Span::styled(summary.run_id.clone(), Style::default().fg(theme::ink())),
            ]));
            // 分类构成（R2）。
            if summary.categories.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  无分类明细",
                    Style::default().fg(theme::ink_muted()),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    "  分类构成:",
                    Style::default().fg(theme::ink_muted()),
                )));
                for c in &summary.categories {
                    lines.push(Line::from(Span::styled(
                        format!(
                            "    ● {} — {} 项, {}",
                            c.name,
                            c.count,
                            format_size(c.size, DECIMAL)
                        ),
                        Style::default().fg(theme::ink()),
                    )));
                }
            }
            // 物理状态：只有展开过（即探测过）的行才有内容可说。
            if view.expanded.as_deref() == Some(summary.run_id.as_str()) {
                lines.push(Line::from(Span::styled(
                    "  此刻的恢复状态（探测于展开时，非承诺）:",
                    Style::default().fg(theme::ink_muted()),
                )));
                match view.probe_of(&summary.run_id) {
                    Some(ProbeState::Probing) => lines.push(Line::from(Span::styled(
                        "    探测中…",
                        Style::default().fg(theme::activity()),
                    ))),
                    Some(ProbeState::Ready(counts)) => {
                        lines.extend(physical_state_lines(counts, summary.restorable_total));
                        if counts.restored > 0 {
                            lines.push(Line::from(Span::styled(
                                "    按 u 把这些项放回原址（不覆盖已存在的原址）",
                                Style::default().fg(theme::accent()),
                            )));
                        }
                    }
                    Some(ProbeState::Failed(msg)) => lines.push(Line::from(Span::styled(
                        format!("    无法判断此刻能否放回: {msg}"),
                        Style::default().fg(theme::danger()),
                    ))),
                    None => lines.push(Line::from(Span::styled(
                        "    尚未探测",
                        Style::default().fg(theme::ink_muted()),
                    ))),
                }
            } else {
                lines.push(Line::from(Span::styled(
                    "  按 Enter 展开以探测此刻能否放回",
                    Style::default().fg(theme::ink_muted()),
                )));
            }
        }
    }

    // 覆盖声明常驻详情底部（R15/AE10）：不能只在空态出现，否则有记录时同一页自相矛盾。
    lines.push(Line::from(Span::styled(
        format!("  {LEDGER_COVERAGE_NOTE}"),
        Style::default().fg(theme::ink_muted()),
    )));

    f.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: true }),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, AppState, ProbeState};
    use crate::history::{HistoryListing, HistorySummary, RestoreCounts};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn summary(run_id: &str, ts: u64, command: &str) -> HistorySummary {
        HistorySummary {
            run_id: run_id.into(),
            timestamp: ts,
            command: command.into(),
            freed: 1_048_576,
            count: 3,
            categories: vec![crate::history::CategorySummary {
                name: "系统缓存".into(),
                size: 1_048_576,
                count: 3,
            }],
            restorable_total: 3,
        }
    }

    /// 造一个处于 History 态的 App（`entries` 按账本正序，置换由 `HistoryView::new` 取倒序）。
    fn app_with(entries: Vec<HistorySummary>, skipped: usize, total_matched: usize) -> App {
        let n = entries.len();
        let listing = HistoryListing {
            entries,
            total_matched: total_matched.max(n),
            skipped_lines: skipped,
            ledger_path: "/tmp/mc-test/history.jsonl".into(),
        };
        let mut app = App::new();
        app.history = Some(HistoryView::new(listing, now_unix_secs()));
        app.state = AppState::History;
        app
    }

    /// 在给定尺寸真渲染一次，返回屏幕文本。
    ///
    /// 注：`TestBackend` 缓冲里宽字符后会补一个空格单元（"清 理 记 录"），故对中文文案的
    /// 断言走 `list_title()` / 文案函数的直接单测，屏幕断言只查 ASCII 与字形——与既有
    /// `ui/large_files.rs`、`ui/analyzer.rs` 的渲染测试同一约定。
    fn render(width: u16, height: u16, app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| match &app.state {
                AppState::HistoryLoading => draw_loading(f, app),
                AppState::Undoing { .. } => draw_undoing(f, app),
                _ => draw(f, app),
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>()
    }

    /// 五类命令标签在列表行里都完整显示，不被列宽截断（R26）。
    ///
    /// `uninstall` 是 9 宽，而这一列此前写死 8——`truncate_end` 会把它渲染成 `uninstal…`。
    ///
    /// **断言压的是截断形态，不是「屏幕含这个词」。** 后者曾经能抓住这个 bug，但覆盖声明
    /// 改成正面列举五类之后，`clean`/`uninstall`/`analyze` 这些词在声明里**永远**存在，
    /// 于是「屏幕含 uninstall」恒为真、护栏被另一个单元的文案改动悄悄架空——判据满足、
    /// 产物撒谎，本仓 `assertion-and-artifact-decoupled-green-lies` 记的正是这类。
    /// 故这里查每个标签**截断后的形态**是否出现，并在单元级压住宽度契约本身。
    #[test]
    fn all_command_labels_render_without_truncation() {
        let entries: Vec<HistorySummary> = mc_core::history::HistoryCommand::ALL
            .iter()
            .enumerate()
            .map(|(i, cmd)| summary(&format!("r{i}"), 100 + i as u64, cmd.label()))
            .collect();
        let app = app_with(entries, 0, 5);
        // 高度取 40：五行必须全部落进可见窗口，否则漏渲染的那几行会让下面的断言
        // 无从判断（高度 20 时列表区放不下 5 行，clean 那行压根没渲染）。
        let screen = render(100, 40, &app);

        let width = mc_core::history::command_label_width() + 1;
        for cmd in mc_core::history::HistoryCommand::ALL {
            let label = cmd.label();
            // 单元级：列宽契约本身必须容纳这个标签（宽度不足时 fit_width 会补省略号）。
            let cell = text::fit_width(label, width);
            assert!(
                !cell.contains('…'),
                "列宽 {width} 装不下类型标签 `{label}`，会被渲染成 {cell:?}"
            );
            // 渲染级：屏幕上必须出现「标签 + 紧跟一个填充空格」。
            //
            // 为什么是这个形状而不是「屏幕含这个标签」：`fit_width` 右补空格到列宽，故完整
            // 渲染的单元格一定是 `label` 后面跟空格；被截断时变成 `uninsta…`（注意是
            // `max_width - 1` 个字符加省略号，不是少一个字符），于是这个形状消失。
            // 而覆盖声明里这些词后面跟的是顿号或句号——所以声明满足不了它。这一点是必需的：
            // 声明改成正面列举五类之后，「屏幕含 uninstall」恒为真，护栏会被声明架空。
            let cell_in_row = format!("{label} ");
            assert!(
                screen.contains(&cell_in_row),
                "屏幕上没有 `{label}` 的完整单元格（应为标签紧跟填充空格），说明渲染没用上正确的列宽"
            );
        }
    }

    // ===== 列表标题的两类披露（R3）=====


    #[test]
    fn title_shows_count_without_disclosures_when_nothing_was_dropped() {
        let app = app_with(vec![summary("r0", 1, "clean")], 0, 1);
        let t = list_title(app.history.as_ref().unwrap());
        assert!(t.contains("1 条"), "应显示条数：{t}");
        assert!(!t.contains("共 "), "未截断时不得出现「共 M 条」：{t}");
        assert!(!t.contains("无法解析"), "无坏行时不得报警：{t}");
    }

    #[test]
    fn title_discloses_truncation_and_skipped_lines_when_they_happen() {
        // 两类披露都必须显式（R3）：截断的真实总数、被跳过的坏行数。
        let app = app_with(vec![summary("r0", 1, "clean")], 2, 57);
        let t = list_title(app.history.as_ref().unwrap());
        assert!(t.contains("共 57 条"), "必须披露未截断的真实总数：{t}");
        assert!(t.contains("2 行无法解析"), "必须披露被跳过的坏行数：{t}");
    }

    // ===== 五类物理状态各自成档（R7），且不落兜底 =====

    #[test]
    fn each_physical_state_gets_its_own_wording() {
        let all = RestoreCounts {
            restored: 1,
            already_at_original: 2,
            skipped_target_occupied: 3,
            skipped_trash_missing: 4,
            failed: 5,
            total: 15,
            ..RestoreCounts::default()
        };
        let text: String = physical_state_lines(&all, 15)
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();

        assert!(text.contains("此刻可放回: 1 项"), "缺「可放回」档：{text}");
        assert!(text.contains("已在原处: 2 项"), "缺「已在原处」档：{text}");
        assert!(
            text.contains("仍在废纸篓但原址被占用: 3 项"),
            "缺「原址被占用」档：{text}"
        );
        assert!(
            text.contains("已无法自动放回（废纸篓落点缺失）: 4 项"),
            "缺「落点缺失」档：{text}"
        );
        assert!(text.contains("探测失败，无法判断: 5 项"), "缺「无法判断」档：{text}");
    }

    #[test]
    fn occupied_target_is_never_folded_into_the_unrecoverable_bucket() {
        // 极性锚点（变异靶）：把 `SkippedTargetOccupied` 折进「已无法放回」这个兜底档，
        // 本条转红。二者物理上相反——前者东西还在废纸篓等着，后者东西已经没了。
        let occupied_only = RestoreCounts {
            skipped_target_occupied: 2,
            total: 2,
            ..RestoreCounts::default()
        };
        let text: String = physical_state_lines(&occupied_only, 2)
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();
        assert!(text.contains("原址被占用"), "必须说出真实原因：{text}");
        assert!(
            !text.contains("已无法自动放回"),
            "原址被占用 ≠ 已无法放回——落点还在废纸篓里：{text}"
        );
        assert!(!text.contains("无法判断"), "这是已知事实，不是未知：{text}");
    }

    /// 把 `physical_state_lines` 的输出拼成一整串，便于文案断言。
    fn state_text(counts: &RestoreCounts, ledger_restorable_total: usize) -> String {
        physical_state_lines(counts, ledger_restorable_total)
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect()
    }

    #[test]
    fn no_mapping_in_the_ledger_is_stated_as_fact_not_as_unknown() {
        // 账本里本来就没有落点映射：这是个**账本事实**，无需探测即可断言。
        let text = state_text(&RestoreCounts::default(), 0);
        assert!(
            text.contains("没有可确定性放回的落点记录"),
            "账本无映射时应直说，而不是列一串 0：{text}"
        );
        assert!(!text.contains("无法判断"), "这不是未知，是已知的账本事实：{text}");
    }

    #[test]
    fn all_zero_probe_despite_ledger_mappings_is_reported_as_unknown() {
        // 账本记着有 3 条映射，探测却回全零 → 说明 probe 没命中这条记录（账本读不出来、
        // 或那一行已不在）。此刻**不知道**能不能放回，只能说无法判断。
        //
        // 变异靶：把这一档折回"没有可确定性放回的落点记录"，本条转红——那是在用一个
        // 不知道的事实做具体断言，等于告诉用户"东西没了"，而真相可能是账本临时读不到。
        let text = state_text(&RestoreCounts::default(), 3);
        assert!(
            text.contains("无法判断"),
            "账本有映射而探测全零时只能说无法判断：{text}"
        );
        assert!(
            !text.contains("没有可确定性放回的落点记录"),
            "不得断言「没有落点」——账本明明记着 3 条：{text}"
        );
    }

    // ===== 撤销结果与探测—执行落差（R8/R9）=====

    #[test]
    fn undo_result_discloses_the_probe_execution_gap_only_when_there_is_one() {
        let with_gap = UndoOutcome {
            run_id: "r0".into(),
            report: crate::history::UndoReport {
                counts: RestoreCounts {
                    restored: 1,
                    skipped_trash_missing: 2,
                    total: 3,
                    ..RestoreCounts::default()
                },
                no_mapping: false,
            },
            probed_restorable: Some(3),
        };
        let text: String = undo_result_lines(&with_gap)
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();
        assert!(text.contains("放回 1 项"), "应如实报放回数：{text}");
        assert!(
            text.contains("探测时可放回 3 项，实际放回 1 项"),
            "必须披露探测—执行落差：{text}"
        );
        assert!(text.contains("落点状态已改变"), "必须说明落差的原因：{text}");

        // 一致时不唠叨。
        let no_gap = UndoOutcome {
            run_id: "r0".into(),
            report: crate::history::UndoReport {
                counts: RestoreCounts { restored: 3, total: 3, ..RestoreCounts::default() },
                no_mapping: false,
            },
            probed_restorable: Some(3),
        };
        let text2: String = undo_result_lines(&no_gap)
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();
        assert!(!text2.contains("落点状态已改变"), "无落差时不应披露落差：{text2}");
    }

    #[test]
    fn empty_undo_report_claims_neither_success_nor_failure() {
        // R8：空报告不冒充成败。
        let empty = UndoOutcome {
            run_id: "r0".into(),
            report: crate::history::UndoReport {
                counts: RestoreCounts::default(),
                no_mapping: true,
            },
            probed_restorable: None,
        };
        let text: String = undo_result_lines(&empty)
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();
        assert!(text.contains("未执行任何放回"), "应直说没执行：{text}");
        assert!(!text.contains("放回 0 项"), "不得把「没执行」写成「放回了 0 项」：{text}");
    }

    // ===== 渲染冒烟：空态 / 列表 / loading / undoing / 窄终端 =====

    #[test]
    fn empty_state_renders_coverage_note_not_a_universal_promise() {
        // AE2 + AE7：空态既要正常（非错误），又要在同一屏给出**完整**矩阵。
        let app = app_with(vec![], 0, 0);
        let view = app.history.as_ref().unwrap();
        assert_eq!(view.len(), 0);

        // 空态必须同时渲染主声明与补充说明——两者合起来才是完整矩阵。只给主声明会漏掉
        // 卸载的按面语义差异与「账本记什么、可整份删除」；`ad61804` 那次的教训正是页头与
        // 空态各说一半。屏幕上的中文会被 TestBackend 撑开单元格，故断言走常量本身，
        // 屏幕只查它们确实进了这一屏（ASCII 锚点）。
        let note = crate::history::LEDGER_COVERAGE_NOTE;
        let detail = crate::history::LEDGER_SCOPE_DETAIL;
        for cmd in mc_core::history::HistoryCommand::ALL {
            assert!(
                note.contains(cmd.label()),
                "空态的覆盖声明必须覆盖类型 `{}`：{note}",
                cmd.label()
            );
        }
        assert!(
            detail.contains("本体") && detail.contains("整份删除"),
            "补充说明必须给出按面语义差异与唯一的补救手段：{detail}"
        );
        // 渲染本身不 panic，且屏幕上出现账本路径与两段文案的 ASCII 锚点。
        let screen = render(100, 24, &app);
        assert!(screen.contains("history.jsonl"), "应标注数据来源路径");
        assert!(screen.contains("uninstall"), "主声明应真的渲染进这一屏");
        assert!(screen.contains("analyze"), "补充说明应真的渲染进这一屏");
    }

    #[test]
    fn list_renders_run_rows_with_newest_first() {
        // 显示序：最新在前（置换生效）。
        //
        // 列表行**不含 run_id**（它只出现在详情区），故这里用两条记录的**命令类型**做锚：
        // 较旧的是 clean、较新的是 purge，于是"purge 出现在 clean 之前"就等价于"最新在前"。
        // 首版用 run_id 断言，测试因此红在"找不到 oldest"——被测行根本不画那个字段。
        let app = app_with(
            vec![summary("older", 100, "clean"), summary("newer", 900, "purge")],
            0,
            2,
        );
        let screen = render(110, 20, &app);
        let pos_new = screen.find("purge").expect("应渲染出最新那条（purge）");
        let pos_old = screen.find("clean").expect("应渲染出较旧那条（clean）");
        assert!(pos_new < pos_old, "最新的一条必须排在前面（显示序倒置）");
        assert!(screen.contains("1.05 MB"), "释放量应人类可读");
    }

    #[test]
    fn detail_shows_probe_state_only_for_the_expanded_row() {
        let mut app = app_with(vec![summary("r0", 1, "clean")], 0, 1);
        {
            let view = app.history.as_mut().unwrap();
            view.expanded = Some("r0".into());
            view.probes.insert(
                "r0".into(),
                crate::app::ProbeSlot {
                    gen: 1,
                    state: ProbeState::Ready(RestoreCounts {
                        restored: 2,
                        total: 2,
                        ..RestoreCounts::default()
                    }),
                },
            );
        }
        let screen = render(110, 30, &app);
        assert!(screen.contains("r0"), "详情应显示 run-id");
        // 未展开时不显示状态区（改为收起后重渲染）。
        app.history.as_mut().unwrap().expanded = None;
        let collapsed = render(110, 30, &app);
        assert!(
            collapsed.contains("Enter"),
            "未展开时应提示按 Enter 展开探测，而不是显示物理状态"
        );
    }

    #[test]
    fn loading_and_undoing_screens_render_without_panic() {
        let mut app = app_with(vec![summary("r0", 1, "clean")], 0, 1);
        app.state = AppState::HistoryLoading;
        let _ = render(100, 24, &app);
        app.state = AppState::Undoing { run_id: "r0".into() };
        let screen = render(100, 24, &app);
        assert!(screen.contains("r0"), "恢复中应显示正在处理的 run-id");
    }

    #[test]
    fn tiny_terminals_do_not_panic_and_detail_collapses() {
        // 窄/矮终端降级：详情面板折叠，只留列表；再小也不得 panic（U3 的 60x16 场景）。
        let app = app_with(
            vec![summary("r0", 1, "clean"), summary("r1", 2, "purge")],
            1,
            9,
        );
        for (w, h) in [(60_u16, 16_u16), (80, 10), (40, 8), (20, 5), (10, 3), (1, 1)] {
            let _ = render(w, h, &app);
        }
        // 高度不足时 split_body 必须折叠详情（返回 None），否则列表会被挤没。
        let body = ratatui::layout::Rect { x: 0, y: 0, width: 80, height: DETAIL_HEIGHT + 2 };
        assert!(split_body(body).1.is_none(), "高度不足时详情面板应折叠");
        let roomy = ratatui::layout::Rect { x: 0, y: 0, width: 80, height: DETAIL_HEIGHT + 10 };
        assert!(split_body(roomy).1.is_some(), "空间充裕时应切出详情面板");
    }
}
