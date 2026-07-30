use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "maccleaner",
    about = "macCleaner — 快速、安全的 Mac 清理工具",
    version
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// 不实际删除，只展示将要清理的内容
    #[arg(long, global = true, alias = "preview")]
    pub dry_run: bool,

    /// 跳过确认，直接删除已预选项（即非 Risky 且规则允许预选；Risky 永不含在内）
    #[arg(short = 'y', long, global = true)]
    pub yes: bool,

    /// 永久删除（不移到废纸篓）
    #[arg(long, global = true)]
    pub permanent: bool,

    /// JSON 格式输出
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Commands {
    /// 清理系统缓存、日志和临时文件
    Clean,
    /// 卸载应用并清理关联文件
    Uninstall {
        /// 搜索关键词
        #[arg(long)]
        search: Option<String>,
    },
    /// 分析磁盘用量
    Analyze {
        /// 分析路径（默认 ~/）
        path: Option<String>,
        /// 大文件阈值（MB，默认 100）
        #[arg(long, default_value = "100")]
        threshold: u64,
    },
    /// 清理开发产物（`node_modules`、`target` 等）
    Purge {
        /// 扫描路径（默认 ~/）
        path: Option<String>,
    },
    /// 查看清理历史（上次清理以来的回收趋势）
    History,
    /// 从废纸篓放回上次清理的项（撤销上一次 clean/purge）
    Undo {
        /// 指定要撤销的清理记录 run-id（默认取最近一条可恢复的记录）
        run_id: Option<String>,
    },
    /// 诊断磁盘访问权限（检查 Full Disk Access，只读）
    Doctor,
    /// 扫描孤儿残留（父应用已卸载但 ~/Library 残留仍在，反向卸载）
    Orphans,
}

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let cli = Cli::parse();

    match cli.command {
        None => mc_tui::run()?,
        Some(Commands::Clean) => commands::clean::run(&cli)?,
        Some(Commands::Uninstall { .. }) => commands::uninstall::run(&cli)?,
        Some(Commands::Analyze { .. }) => commands::analyze::run(&cli)?,
        Some(Commands::Purge { .. }) => commands::purge::run(&cli)?,
        Some(Commands::History) => commands::history::run(&cli)?,
        Some(Commands::Undo { ref run_id }) => commands::undo::run(&cli, run_id.as_deref())?,
        Some(Commands::Doctor) => commands::doctor::run(&cli)?,
        Some(Commands::Orphans) => commands::orphans::run(&cli)?,
    }

    Ok(())
}

mod commands;

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;
    use mc_core::models::{CategoryGroup, ScanItem, ScanResult, SafetyLevel};
    use std::path::PathBuf;

    /// 取 `--yes` 的 help 文案（clap 是该文案的唯一来源）。
    fn yes_help() -> String {
        Cli::command()
            .get_arguments()
            .find(|a| a.get_id() == "yes")
            .and_then(|a| a.get_help().map(ToString::to_string))
            .expect("--yes 应存在且带 help 文案")
    }

    /// 契约测试：`--yes` 的 help 文案必须与 `selected_items()` 的实际语义一致。
    ///
    /// 曾长期写作「仅 safe 级别」，而实际删的是**已预选项**——即 `safety != Risky`
    /// 且规则 `preselect` 为真。Moderate 项（`node_modules`、`target` 等）默认预选，
    /// 故「仅 safe」既低估了删除范围、又让用户以为 Moderate 需另行确认。
    ///
    /// 这条测试存在的意义是：语义变了先红在这里，而不是等用户按文案理解后误删。
    /// 同一事实在 clap help、CLAUDE.md、CONCEPTS.md 三处复述，唯一能自动守住的是这里。
    #[test]
    fn yes_help_matches_preselect_semantics() {
        let help = yes_help();

        // 构造覆盖三档 + 显式关预选的样本，取 selected_items() 的真实结果作判据。
        let items = vec![
            ScanItem::new(PathBuf::from("/safe"), 1, SafetyLevel::Safe, "c".into()),
            ScanItem::new(PathBuf::from("/moderate"), 1, SafetyLevel::Moderate, "c".into()),
            ScanItem::new(PathBuf::from("/risky"), 1, SafetyLevel::Risky, "c".into()),
            ScanItem::new(PathBuf::from("/no-preselect"), 1, SafetyLevel::Safe, "c".into())
                .with_preselect(false),
        ];
        let result = ScanResult::from_categories(vec![CategoryGroup::new("c".into(), items)]);
        let selected: Vec<_> = result
            .selected_items()
            .iter()
            .map(|i| i.path.display().to_string())
            .collect();

        // 语义事实一：Moderate 默认在删除范围内 → 文案不得声称「仅 safe」。
        assert!(
            selected.iter().any(|p| p == "/moderate"),
            "预选语义已变（Moderate 不再默认选中），本测试的前提失效，需同步修文案与本测试"
        );
        assert!(
            !help.contains("仅 safe") && !help.contains("仅 Safe"),
            "help 文案声称「仅 safe」，但 Moderate 项默认在 --yes 的删除范围内：{help}"
        );

        // 语义事实二：Risky 永不预选 → 文案须明示这一保证。
        assert!(
            !selected.iter().any(|p| p == "/risky"),
            "预选语义已变（Risky 被默认选中），这是安全回归，须立即修 ScanItem::new"
        );
        assert!(
            help.contains("Risky"),
            "help 文案未提及 Risky 永不含在内，用户无从得知这条安全保证：{help}"
        );

        // 语义事实三：规则可显式关掉预选 → 文案须提到预选这个条件。
        assert!(
            !selected.iter().any(|p| p == "/no-preselect"),
            "预选语义已变（with_preselect(false) 未生效），本测试的前提失效"
        );
        assert!(
            help.contains("预选"),
            "help 文案未体现「已预选项」这个实际判据：{help}"
        );
    }
}
