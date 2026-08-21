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
    /// 从废纸篓放回某一次清理的项（无参时取最近一条有落点记录的，执行前会先说明是哪一次）
    Undo {
        /// 指定要撤销的清理记录 run-id（默认取最近一条可恢复的记录；run-id 见 `maccleaner history`）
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

    /// 构造覆盖三档 + 显式关预选的样本扫描结果。
    fn sample_result() -> ScanResult {
        let items = vec![
            ScanItem::new(PathBuf::from("/safe"), 1, SafetyLevel::Safe, "c".into()),
            ScanItem::new(PathBuf::from("/moderate"), 1, SafetyLevel::Moderate, "c".into()),
            ScanItem::new(PathBuf::from("/risky"), 1, SafetyLevel::Risky, "c".into()),
            ScanItem::new(PathBuf::from("/no-preselect"), 1, SafetyLevel::Safe, "c".into())
                .with_preselect(false),
        ];
        ScanResult::from_categories(vec![CategoryGroup::new("c".into(), items)])
    }

    /// 契约测试：`--yes` 的删除范围必须与其 help 文案一致。
    ///
    /// 两轮真实缺陷催生了这条测试的现在形态：
    ///
    /// ① 文案曾写「仅 safe 级别」，而实际删的是**已预选项**（`safety != Risky` 且规则
    ///    `preselect` 为真）。Moderate 项（`node_modules`、`target`）默认预选，故旧文案
    ///    既低估删除范围、又让用户以为 Moderate 需另行确认。
    /// ② 第一版测试只查关键词**存在**，不查**极性**——评审实证：把文案换成
    ///    「删除全部扫描结果（含 Risky；预选设置一律忽略）」这种语义完全反转的写法，
    ///    测试照样通过。故现在同时断言「必须出现的词」与「必须不出现的反义表述」。
    ///
    /// 判据取自 `selected_items()`，而 clean/purge 的 `--yes` 分支现已统一走该入口
    /// （曾各自内联复制 filter，等于同一语义三份实现、各自漂移）。
    #[test]
    fn yes_help_matches_preselect_semantics() {
        let help = yes_help();
        let selected: Vec<_> = sample_result()
            .selected_items()
            .iter()
            .map(|i| i.path.display().to_string())
            .collect();

        // ---- 先锁住语义事实本身；任一条变了说明安全模型动了，测试前提失效 ----
        assert!(
            selected.iter().any(|p| p == "/moderate"),
            "预选语义已变（Moderate 不再默认选中），需同步修文案与本测试"
        );
        assert!(
            !selected.iter().any(|p| p == "/risky"),
            "预选语义已变（Risky 被默认选中），这是安全回归，须立即修 ScanItem::new"
        );
        assert!(
            !selected.iter().any(|p| p == "/no-preselect"),
            "预选语义已变（with_preselect(false) 未生效），本测试的前提失效"
        );

        // ---- 正向：文案必须交代实际判据 ----
        assert!(
            help.contains("预选"),
            "help 文案未体现「已预选项」这个实际判据：{help}"
        );
        assert!(
            help.contains("Risky"),
            "help 文案未提及 Risky，用户无从得知这条安全保证：{help}"
        );

        // ---- 反向（极性）：挡住语义反转的写法 ----
        // Risky 必须被描述为「排除」，而非「包含」。仅检查含有 "Risky" 是不够的：
        // 「含 Risky」同样含该词却把保证说反了。
        for forbidden in ["仅 safe", "仅 Safe", "含 Risky", "包含 Risky", "连 Risky", "Risky 也"] {
            assert!(
                !help.contains(forbidden),
                "help 文案含与实际语义相反的表述「{forbidden}」：{help}"
            );
        }
        assert!(
            help.contains("非 Risky") || help.contains("Risky 永不") || help.contains("排除 Risky"),
            "help 文案须明确 Risky 被排除（如「非 Risky」「Risky 永不含在内」）：{help}"
        );
        // 「忽略预选」「无视预选」这类说法与 selected 判据直接冲突。
        for forbidden in ["忽略预选", "无视预选", "预选设置一律忽略"] {
            assert!(
                !help.contains(forbidden),
                "help 文案声称忽略预选，与 selected_items() 的判据矛盾：{help}"
            );
        }
    }

    /// `--yes` 的每个消费面都必须只删已预选项。
    ///
    /// 存在理由是一个真实的 P1：`uninstall` 曾把全部残留项直接交给 `Engine::clean`，
    /// 无视 `selected`。而 `find_leftovers` 刻意把 Application Support / `WebKit` /
    /// `HTTPStorages` 标为 `Moderate + with_preselect(false)`（证据文案写明「可能含应用
    /// 数据」），于是 `uninstall Foo -y` 删掉了 help 文案承诺不会删的东西。
    /// clean/purge/orphans 三面都对，第四面漏了——故断言要落在「共用判据」上，
    /// 而不是逐面各写一遍 filter。
    #[test]
    fn yes_selection_excludes_unpreselected_items() {
        let result = sample_result();
        let selected = result.selected_items();

        assert_eq!(
            selected.len(),
            2,
            "已预选项应为 Safe 与 Moderate 两项，实际 {:?}",
            selected.iter().map(|i| &i.path).collect::<Vec<_>>()
        );
        assert!(
            selected.iter().all(|i| i.safety != SafetyLevel::Risky),
            "已预选集合含 Risky 项——`--yes` 会删掉需 type-to-confirm 的东西"
        );
        assert!(
            selected.iter().all(|i| i.selected),
            "selected_items() 返回了未预选项，判据本身已损坏"
        );
    }
}
