use crate::{Cli, Commands};
use mc_core::app_resolver::AppResolver;
use mc_core::engine::Engine;
use mc_core::models::{DeleteMode, SafetyLevel, ScanItem};
use mc_core::progress::{ProgressEvent, ProgressReporter};

use anyhow::Result;
use humansize::{format_size, DECIMAL};
use std::io::{self, Write};

struct CliReporter;

impl ProgressReporter for CliReporter {
    fn on_event(&self, event: ProgressEvent) {
        match event {
            ProgressEvent::CleaningFile { path } => {
                eprint!("\r删除中: {} ", path.display());
            }
            ProgressEvent::CleaningDone { freed, count, .. } => {
                eprintln!("\r已清理 {} 个文件，释放 {}", count, format_size(freed, DECIMAL));
            }
            _ => {}
        }
    }
}

pub fn run(cli: &Cli) -> Result<()> {
    let search = match &cli.command {
        Some(Commands::Uninstall { search }) => search.clone(),
        _ => None,
    };

    let mut apps = AppResolver::list_apps();

    if apps.is_empty() {
        println!("未发现已安装的应用。");
        return Ok(());
    }

    if let Some(ref query) = search {
        apps.retain(|app| {
            app.name.to_lowercase().contains(&query.to_lowercase())
                || app
                    .bundle_id
                    .as_ref()
                    .is_some_and(|b| b.to_lowercase().contains(&query.to_lowercase()))
        });
    }

    if apps.is_empty() {
        println!("未找到匹配的应用。");
        return Ok(());
    }

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&apps)?);
        return Ok(());
    }

    println!("已安装的应用:\n");
    for (i, app) in apps.iter().enumerate() {
        println!(
            "  {}. {} ({}) — {}",
            i + 1,
            app.name,
            app.bundle_id.as_deref().unwrap_or("unknown"),
            format_size(app.size, DECIMAL),
        );
    }

    eprint!("\n请输入要卸载的应用编号（或 q 取消）: ");
    io::stderr().flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let input = input.trim();

    if input.eq_ignore_ascii_case("q") || input.is_empty() {
        println!("已取消。");
        return Ok(());
    }

    let index: usize = input.parse::<usize>().map_err(|_| anyhow::anyhow!("无效编号"))?;
    if index == 0 || index > apps.len() {
        anyhow::bail!("编号超出范围");
    }

    let app = &apps[index - 1];
    let mut items_to_clean: Vec<ScanItem> = Vec::new();

    items_to_clean.push(ScanItem::new(
        app.path.clone(),
        app.size,
        SafetyLevel::Safe,
        mc_core::models::CATEGORY_APP_BUNDLE.to_string(),
    ));

    if let Some(ref bundle_id) = app.bundle_id {
        let leftovers = AppResolver::find_leftovers(bundle_id);
        items_to_clean.extend(leftovers);
    }

    println!("\n将要卸载 {}:\n", app.name);
    let mut total_size: u64 = 0;
    for item in &items_to_clean {
        println!("  {} ({})", item.path.display(), format_size(item.size, DECIMAL));
        // 展示可能含用户数据的残留项的证据文案，避免"看不到依据却删除"（D3）。
        if !item.impact.trim().is_empty() {
            println!("    ⚠ {}", item.impact);
        }
        if !item.recovery.trim().is_empty() {
            println!("    ↩ {}", item.recovery);
        }
        total_size += item.size;
    }
    println!("\n  总计: {} 个文件/目录, {}", items_to_clean.len(), format_size(total_size, DECIMAL));

    if cli.dry_run {
        return Ok(());
    }

    if !cli.yes {
        eprint!("\n确认卸载？[y/N] ");
        io::stderr().flush()?;
        let mut confirm = String::new();
        io::stdin().read_line(&mut confirm)?;
        if !confirm.trim().eq_ignore_ascii_case("y") {
            println!("已取消。");
            return Ok(());
        }
    }

    let refs = items_for_deletion(&items_to_clean, cli.yes);
    if refs.is_empty() {
        println!("\n没有默认预选的项可删除（残留项均需你显式勾选）。");
        println!("去掉 --yes 进入交互模式，按需选择要删除的项。");
        return Ok(());
    }
    let mode = if cli.permanent { DeleteMode::Permanent } else { DeleteMode::Trash };
    let reporter = CliReporter;
    let report = Engine::clean(&refs, mode, &reporter)?;

    // 旁路写账本：类型 uninstall（不借用 clean 冒充）。位置在 dry-run 早退之后——预览报告
    // 把项标为成功且累加体积，记账调用错位到预览分支会写出一条从未发生的清理。
    // 传 `refs` 而不是 `items_to_clean`：交给记账的必须与交给删除引擎的是同一批，否则
    // `--yes` 的预选筛选会让账本行的分类和小于总量，而两面 History 同时显示这两个数。
    super::history::record(mc_core::history::HistoryCommand::Uninstall, &refs, &report);

    if report.failure_count > 0 {
        eprintln!("{} 个项目清理失败。", report.failure_count);
    }

    Ok(())
}

/// 决定实际交给 `Engine::clean` 的项集合。抽成纯函数只为可测——`run()` 要读 stdin，
/// 覆盖不到这段判定，而它正是下面那个 P1 的发生地。
///
/// `--yes` 只删**已预选项**，与 clean/purge/orphans 三面一致。
///
/// 此前这里把 `items_to_clean` 全量交给 `Engine::clean`，无视 `selected`：而
/// `find_leftovers` 刻意把 Application Support / `WebKit` / `HTTPStorages` 等标为
/// `Moderate + with_preselect(false)`（证据文案明写「可能含应用数据」），
/// 于是 `uninstall Foo -y` 会删掉这些本不该默认删的项——正是 `--yes` 帮助文案
/// 承诺不会删的东西。交互路径已由用户逐项看过证据文案并整体确认，故仍取全量。
fn items_for_deletion(items: &[ScanItem], yes: bool) -> Vec<&ScanItem> {
    if yes {
        items.iter().filter(|i| i.selected).collect()
    } else {
        items.iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::items_for_deletion;
    use mc_core::models::{SafetyLevel, ScanItem};
    use std::path::PathBuf;

    /// 构造与 `find_leftovers` 同形的样本：应用本体（Safe，默认预选）+ 一个显式
    /// 关掉预选的残留项（`Moderate`，对应 Application Support / `WebKit` 这类）。
    fn sample_items() -> Vec<ScanItem> {
        vec![
            ScanItem::new(PathBuf::from("/Applications/Foo.app"), 100, SafetyLevel::Safe, mc_core::models::CATEGORY_APP_BUNDLE.into()),
            ScanItem::new(
                PathBuf::from("/Users/x/Library/Application Support/Foo"),
                50,
                SafetyLevel::Moderate,
                "Leftover".into(),
            )
            .with_preselect(false),
        ]
    }

    /// P1 回归：`uninstall -y` 曾把未预选的残留项一起删掉。
    #[test]
    fn yes_deletes_only_preselected_items() {
        let items = sample_items();
        let refs = items_for_deletion(&items, true);
        assert_eq!(refs.len(), 1, "--yes 应只留下已预选项，实际 {refs:?}");
        assert_eq!(
            refs[0].path,
            PathBuf::from("/Applications/Foo.app"),
            "留下的应是应用本体，而非可能含用户数据的残留项"
        );
    }

    /// 交互路径不变：用户已逐项看过证据文案并整体确认，故仍取全量。
    #[test]
    fn interactive_path_keeps_all_items() {
        let items = sample_items();
        assert_eq!(
            items_for_deletion(&items, false).len(),
            items.len(),
            "非 --yes 路径不应过滤——那会让用户确认过的残留项删不掉"
        );
    }
}
