//! `maccleaner undo` 子命令：把上一次 `clean`/`purge` 移入废纸篓的项确定性放回原处。
//!
//! 数据源是清理账本里的 `restorable` 映射（原始路径 → 废纸篓落点，见 `mc_core::history`）。
//! 恢复动作与安全护栏在 `mc_core::restore`；本文件只负责"选哪条账本 + 渲染结果 + 无映射时降级"。
//!
//! 降级：账本条目无 `restorable` 映射（本功能上线前的旧记录，或落点未能捕获）时，
//! 无法确定性放回——提示用户打开 `~/.Trash` 用 Finder 原生「放回原处」。

use crate::Cli;
use mc_core::history::{self, HistoryEntry};
use mc_core::restore::{self, RestoreStatus};

use anyhow::Result;
use std::io::{self, Write};

pub fn run(cli: &Cli, run_id: Option<&str>) -> Result<()> {
    let path = history::default_path();
    // 带跳过计数的入口：跳过的行可能是更新版本写入的新类型行，而它恰好是最近一次清理。
    // 沉默会让下面的「最近一条」在用户不知情时打到更早的一条——正是 `select_entry` 警告的
    // 那种劫持，只是劫持源从并发清理换成了版本偏斜。
    let (entries, skipped) = history::load_with_skipped(&path);

    let Some(entry) = history::select_entry(&entries, run_id) else {
        // 找不到目标条目：给定的 run-id 不存在，或账本里根本没有可恢复的记录。
        if cli.json {
            print_empty_json(cli.dry_run)?;
        } else if run_id.is_some() {
            println!("未找到该次清理记录（run-id 不存在）。");
            super::history::print_skipped_disclosure(skipped);
        } else {
            println!("暂无可确定性恢复的清理记录。");
            print_finder_hint();
            super::history::print_skipped_disclosure(skipped);
        }
        return Ok(());
    };

    if entry.restorable.is_empty() {
        // 命中了条目但它无落点映射（旧记录/未捕获）→ 降级到 Finder 放回。
        if cli.json {
            print_empty_json(cli.dry_run)?;
        } else {
            println!("该次清理（{}）无确定性落点记录，无法自动放回。", entry.command.label());
            print_finder_hint();
            super::history::print_skipped_disclosure(skipped);
        }
        return Ok(());
    }

    // 无参路径（未给 run-id）走「最近一条含落点映射的条目」，而补齐账本覆盖后那一条可能是
    // 一次卸载或一次分析器删除。于是「手滑敲 undo 想撤销上次缓存清理」这条序列会把 .app
    // 连同残留一起放回 /Applications——放回本身不破坏数据（绝不覆盖原址），代价是惊讶。
    // 故先说清将要放回的是哪一次，再在非 --yes 时确认一次（与卸载、孤儿清理的确认形态一致）。
    // JSON 模式不打印散文也不交互：那是脚本消费方，披露会破坏它的输出契约。
    if run_id.is_none() && !cli.json {
        print_target_disclosure(entry, skipped, cli.dry_run);
        if !cli.dry_run && !cli.yes && !confirm_restore()? {
            println!("已取消。");
            return Ok(());
        }
    }

    let report = restore::restore(&entry.restorable, cli.dry_run);

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    render(&report, entry);
    Ok(())
}

/// 披露无参 `undo` 将要放回的是哪一次清理。
fn print_target_disclosure(entry: &HistoryEntry, skipped: usize, dry_run: bool) {
    let now = super::history::now_unix_secs();
    for line in target_disclosure_lines(entry, now, dry_run) {
        println!("{line}");
    }
    super::history::print_skipped_disclosure(skipped);
}

/// 披露文案。拆成纯函数只为**可测**（与 `skip_reason` 同一理由）：这几句是诚实性的承载点。
///
/// 说「账本记录 N 项落点」而不是「将放回 N 项」：**能否放回是此刻的物理事实，不是账本字段**
/// （见 `CONCEPTS.md` 的「确定性放回」）。`restorable` 非空只说明清理当时捕获到了落点，
/// 对已清空的废纸篓恒为真——说成「将放回」就是拿一个账本字段去承诺一个物理事实。
///
/// `dry_run` 换掉首句的时态：预览不移动任何文件，说「将放回」就是把一次只读探测说成执行。
/// 这条是跨模型评审发现的——它不是笔误，而是「同一段文案服务两种模式」这个形状必然会漏的地方。
fn target_disclosure_lines(entry: &HistoryEntry, now: u64, dry_run: bool) -> Vec<String> {
    let head = if dry_run {
        "预览这一次清理的放回目标（不会移动任何文件）："
    } else {
        "将放回这一次清理："
    };
    let mut out = vec![
        head.to_string(),
        format!(
            "  类型 {} · {} · 账本记录 {} 项落点（实际能放回多少取决于废纸篓现状）",
            entry.command.label(),
            super::history::humanize_age(now.saturating_sub(entry.timestamp)),
            entry.restorable.len(),
        ),
    ];
    if !entry.categories.is_empty() {
        let cats: Vec<String> = entry
            .categories
            .iter()
            .map(|c| format!("{}（{} 项）", c.name, c.count))
            .collect();
        out.push(format!("  分类构成：{}", cats.join("、")));
    }
    // run-id 是定向撤销唯一的入口，在这里给出它，用户下次就不必依赖「最近一条」。
    out.push(format!(
        "  run-id：{}（定向撤销：maccleaner undo {}）",
        entry.run_id, entry.run_id
    ));
    out
}

/// 无参 `undo` 的确认。与卸载、孤儿清理同形：提示走 stderr，读 stdin。
fn confirm_restore() -> Result<bool> {
    eprint!("\n确认放回？[y/N] ");
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input.trim().eq_ignore_ascii_case("y"))
}

/// 打印一份空的恢复报告（JSON）。无可恢复项的各降级分支共用，`dry_run` 如实反映本次调用。
fn print_empty_json(dry_run: bool) -> Result<()> {
    let report = restore::RestoreReport { dry_run, ..Default::default() };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// 打印 Finder「放回原处」降级提示，附上废纸篓路径。
fn print_finder_hint() {
    let trash = mc_core::platform::trash_dir();
    println!("可打开废纸篓，用 Finder 的「放回原处」手动恢复：{}", trash.display());
}

fn render(report: &restore::RestoreReport, entry: &HistoryEntry) {
    let restored = report.restored_count();
    let skipped = report.skipped_count();
    let failed = report.failed_count();
    let already = report.already_at_original_count();

    if report.dry_run {
        println!(
            "预览：将从废纸篓放回 {restored} 项（本次清理 {}，未实际移动文件）。",
            entry.command.label()
        );
    } else {
        println!("已从废纸篓放回 {restored} 项（本次清理 {}）。", entry.command.label());
    }

    // 只逐项列出未成功的项，帮助用户判断为何某些项没放回。
    for o in &report.outcomes {
        match o.status {
            RestoreStatus::Restored => {}
            RestoreStatus::Failed => {
                let reason = o.error.as_deref().unwrap_or("未知错误");
                println!("  失败：{}（{reason}）", o.original.display());
            }
            other => println!("  跳过（{}）：{}", skip_reason(other), o.original.display()),
        }
    }

    if skipped > 0 || failed > 0 {
        println!("\n共跳过 {skipped} 项，失败 {failed} 项。");
        // 把「已在原处」从跳过总数里点出来：它与「废纸篓中已无此项」同属跳过，
        // 但物理上相反（东西回来了 vs 东西没了），合在一个数字里读不出区别。
        if already > 0 {
            println!("其中 {already} 项此前已放回原处。");
        }
    }
}

/// 跳过原因的文案。拆成纯函数只为**可测**：文案是安全承载的，
/// 「已放回原处」与「废纸篓中已无此项」在物理上相反，混用即误导用户（见 `RestoreStatus` 的文档）。
///
/// `Restored`/`Failed` 不经此处（它们不是跳过），返回兜底串而非 panic——渲染层不该因文案分类而崩。
fn skip_reason(status: RestoreStatus) -> &'static str {
    match status {
        RestoreStatus::SkippedTargetOccupied => "原址已存在，未覆盖",
        // 曾与下一支合并打印「废纸篓中已无此项」——技术上为真（落点确实没了），语义上误导：
        // 这一项其实已经回到原处了。inode 比对证明了这一点，故如实说。
        RestoreStatus::AlreadyAtOriginal => "已放回原处",
        // 说出后果而不止于物理事实。这句话的严重性随内容类型变化：对缓存无所谓（本来要重建），
        // 对分析器删掉的一份视频就是永久数据丢失通告。落点没了之后 Finder 也救不了，
        // 故不能让措辞暗示还有别的手动路径。
        RestoreStatus::SkippedTrashMissing => "废纸篓中已无此项，无法再放回",
        RestoreStatus::Restored | RestoreStatus::Failed => "未跳过",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 四类跳过文案各不相同，且**极性正确**——`AlreadyAtOriginal` 必须表述为"回来了"，
    /// 不得复用"废纸篓中已无此项"这句在物理上相反的话（U2/KTD2）。
    #[test]
    fn skip_reason_distinguishes_already_restored_from_gone() {
        let already = skip_reason(RestoreStatus::AlreadyAtOriginal);
        let missing = skip_reason(RestoreStatus::SkippedTrashMissing);

        assert_eq!(already, "已放回原处");
        assert_ne!(already, missing, "两者物理上相反，文案不得相同");
        // 极性锚点：只断言「含某词」挡不住一句反转的话，故同时断言不该出现的表述。
        assert!(already.contains("已放回"), "应说出「已放回」这个可证实的事实");
        assert!(
            !already.contains("已无") && !already.contains("废纸篓"),
            "不得暗示文件已不在：{already}"
        );
        assert!(missing.contains("已无"), "确已消失的项应如实说没了：{missing}");
        assert!(!missing.contains("已放回"), "不得暗示已放回：{missing}");
    }

    #[test]
    fn skip_reason_covers_target_occupied() {
        let occupied = skip_reason(RestoreStatus::SkippedTargetOccupied);
        assert!(occupied.contains("未覆盖"), "应说明未覆盖用户现有文件");
        assert_ne!(occupied, skip_reason(RestoreStatus::AlreadyAtOriginal));
        assert_ne!(occupied, skip_reason(RestoreStatus::SkippedTrashMissing));
    }

    // ---- 无参 undo 的披露（覆盖补齐轮）----

    fn entry_for(command: mc_core::history::HistoryCommand, cats: &[(&str, usize)]) -> HistoryEntry {
        HistoryEntry {
            run_id: "18f3abc-1a2".into(),
            timestamp: 1_000,
            command,
            freed: 1024,
            count: cats.iter().map(|(_, n)| n).sum(),
            categories: cats
                .iter()
                .map(|(name, n)| mc_core::history::CategoryStat {
                    name: (*name).to_string(),
                    size: 512,
                    count: *n,
                })
                .collect(),
            deleted_paths: vec![std::path::PathBuf::from("/x")],
            restorable: vec![mc_core::history::RestoreEntry {
                original: std::path::PathBuf::from("/x"),
                trashed_to: std::path::PathBuf::from("/T/x"),
                trashed_ino: 7,
            }],
        }
    }

    /// 披露必须说出**类型**与 run-id，因为无参 undo 打到哪一次已不再显然。
    ///
    /// 补齐账本覆盖后「最近一条含落点映射的条目」可能是一次卸载：用户想撤销上次缓存清理，
    /// 得到的却是把 .app 连同残留放回 /Applications。类型是他判断这件事的唯一线索，
    /// run-id 是他下次不再依赖「最近一条」的唯一入口。
    #[test]
    fn disclosure_names_the_command_type_and_run_id() {
        let entry = entry_for(mc_core::history::HistoryCommand::Uninstall, &[("应用本体", 1)]);
        let text = target_disclosure_lines(&entry, 1_060, false).join("\n");

        assert!(text.contains("uninstall"), "必须说出类型，否则用户不知道打到了哪一次");
        assert!(text.contains("18f3abc-1a2"), "必须给出 run-id：定向撤销唯一的入口");
        assert!(text.contains("maccleaner undo 18f3abc-1a2"), "并给出可直接复制的定向命令");
        assert!(text.contains("应用本体"), "分类构成是「删了什么」的线索");
        assert!(text.contains("1 分钟前"), "相对时间帮用户对上是哪一次");
    }

    /// 极性锚点：披露不得把账本字段说成物理承诺。
    ///
    /// `restorable` 非空只说明清理当时捕获到了落点，对已清空的废纸篓恒为真。写成
    /// 「将放回 N 项」就是拿一个账本字段去承诺一个此刻的物理事实。
    #[test]
    fn disclosure_does_not_promise_a_physical_outcome() {
        let entry = entry_for(mc_core::history::HistoryCommand::Analyze, &[]);
        let text = target_disclosure_lines(&entry, 1_060, false).join("\n");

        assert!(
            text.contains("账本记录") && text.contains("取决于废纸篓现状"),
            "应把 restorable 表述为账本记录，并说明实际结果取决于此刻的废纸篓：{text}"
        );
        assert!(
            !text.contains("将放回 1 项") && !text.contains("可以放回 1 项"),
            "不得用账本字段承诺物理结果：{text}"
        );
        assert!(
            !text.contains("分类构成"),
            "无分类时不该输出空的分类构成行：{text}"
        );
    }

    /// 预览模式的披露不得用执行时态。
    ///
    /// `--dry-run` 只做只读探测、不移动任何文件，而披露是用户看到的第一句话。说「将放回」
    /// 就是把一次探测说成执行——跨模型评审发现的，它不是笔误而是「同一段文案服务两种模式」
    /// 这个形状必然会漏的地方。
    #[test]
    fn preview_disclosure_does_not_use_the_executing_tense() {
        let entry = entry_for(mc_core::history::HistoryCommand::Purge, &[("Node.js", 1)]);
        let preview = target_disclosure_lines(&entry, 1_060, true).join("\n");
        let real = target_disclosure_lines(&entry, 1_060, false).join("\n");

        assert!(
            preview.contains("预览") && preview.contains("不会移动任何文件"),
            "预览必须说清它不动文件：{preview}"
        );
        assert!(
            !preview.starts_with("将放回"),
            "预览不得用执行时态开头：{preview}"
        );
        assert!(
            real.starts_with("将放回"),
            "真实执行仍该用执行时态，否则上一条断言会退化成永远为真：{real}"
        );
        // 其余信息两种模式都要给——预览的价值正是让用户先看清目标。
        for text in [&preview, &real] {
            assert!(text.contains("purge"), "两种模式都要说出类型：{text}");
            assert!(text.contains("账本记录"), "两种模式都不把账本字段说成物理承诺：{text}");
        }
    }

    /// 坏行披露把「可能来自更新版本」说出来，且无坏行时彻底沉默。
    ///
    /// 不说这一句，版本偏斜场景下它会把完好数据一口断定为损坏；而用户被这条噪声训练成
    /// 忽略它之后，真损坏就没有信号了。
    #[test]
    fn skipped_disclosure_admits_version_skew_and_stays_silent_when_clean() {
        assert!(
            super::super::history::skipped_disclosure_text(0).is_none(),
            "没有坏行时不该输出任何东西"
        );
        let text = super::super::history::skipped_disclosure_text(2).unwrap();
        assert!(text.contains('2'), "应说出跳过了几行");
        assert!(
            text.contains("更新版本"),
            "必须容纳「可能来自更新版本写入」这一可能，不把完好数据断定为损坏：{text}"
        );
    }
}
