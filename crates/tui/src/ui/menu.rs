use crate::app::App;
use crate::theme;
use crate::ui::chrome;
use ratatui::layout::{Constraint, Direction, Layout, Alignment};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Frame;

/// 主菜单项。`pub(crate)`：`command.rs` 的索引上界与 Enter 分发都从这里派生，
/// 而不是各自硬写数字——那样加一项就会有一处漏改且编译器不报错。
pub(crate) const MENU_ITEMS: &[(&str, &str)] = &[
    ("Clean", "扫描并清理系统缓存、日志、临时文件"),
    ("Uninstall", "卸载应用及其残留文件"),
    ("Analyze", "磁盘空间分析器 — 交互式浏览"),
    ("Purge", "扫描并清理开发产物 (node_modules, target 等)"),
    // History 排在最后：它是回看/撤销，不是新的清理动作，放在四条清理命令之后不打乱既有肌肉记忆
    // （既有测试也钉住了前四项的菜单索引）。
    ("History", "查看清理历史，并把某次清理放回原址"),
];

/// History 菜单项的索引。
///
/// 由 `MENU_ITEMS` 派生而非硬写：菜单顺序若调整，分发点自动跟随。有一条契约测试钉住
/// 「这个索引处的名字确实是 History」，防止派生出一个指向别处的常量（见本文件测试）。
pub(crate) const HISTORY_MENU_INDEX: usize = MENU_ITEMS.len() - 1;

pub fn draw(f: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(5),
            Constraint::Min(10),
            Constraint::Length(3),
        ])
        .split(f.area());

    // 标题
    let title = Paragraph::new(vec![
        Line::from(""),
        Line::from(vec![
            Span::styled(
                " macCleaner ",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            " macOS 系统清理工具",
            Style::default().fg(theme::ink_muted()),
        )),
    ])
    .alignment(Alignment::Center);
    f.render_widget(title, chunks[0]);

    // 菜单列表
    let items: Vec<ListItem> = MENU_ITEMS
        .iter()
        .enumerate()
        .map(|(i, (name, desc))| {
            let marker = if i == app.menu_index { "▶ " } else { "  " };
            let style = if i == app.menu_index {
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::ink())
            };
            ListItem::new(vec![
                Line::from(Span::styled(format!("{marker}{name}"), style)),
                Line::from(Span::styled(
                    format!("    {desc}"),
                    Style::default().fg(theme::ink_muted()),
                )),
            ])
        })
        .collect();

    let menu = List::new(items)
        .block(
            Block::default()
                .title(" 选择操作 ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::accent())),
        );

    let mut state = ListState::default();
    state.select(Some(app.menu_index));
    f.render_stateful_widget(menu, chunks[1], &mut state);

    // 底部提示
    chrome::render_footer(f, chunks[2], &crate::keymap::footer_line(&app.state, chunks[2].width as usize));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_menu_index_actually_points_at_history() {
        // `HISTORY_MENU_INDEX` 是从 `MENU_ITEMS.len()` 派生的，派生本身不保证指对——
        // 若将来在 History 之后再加一项，常量会静默指向那个新项，而 Enter 仍会进 History。
        // 这条把"索引处的名字"钉死。
        assert_eq!(
            MENU_ITEMS[HISTORY_MENU_INDEX].0, "History",
            "HISTORY_MENU_INDEX 必须真的指向 History 那一项"
        );
    }

    #[test]
    fn existing_command_indices_did_not_shift() {
        // 加 History 不得让既有四条命令错位：`command.rs` 的 Enter 分发按 0..3 硬匹配到
        // Clean/Uninstall/Analyze/Purge，错位会让用户选 Clean 却跑了别的命令。
        assert_eq!(MENU_ITEMS[0].0, "Clean");
        assert_eq!(MENU_ITEMS[1].0, "Uninstall");
        assert_eq!(MENU_ITEMS[2].0, "Analyze");
        assert_eq!(MENU_ITEMS[3].0, "Purge");
        assert_eq!(MENU_ITEMS.len(), 5, "新增菜单项时应同步复核 command.rs 的分发");
    }
}
