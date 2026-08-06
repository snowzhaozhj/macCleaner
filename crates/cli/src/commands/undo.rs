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

pub fn run(cli: &Cli, run_id: Option<&str>) -> Result<()> {
    let path = history::default_path();
    let entries = history::load(&path);

    let Some(entry) = history::select_entry(&entries, run_id) else {
        // 找不到目标条目：给定的 run-id 不存在，或账本里根本没有可恢复的记录。
        if cli.json {
            print_empty_json(cli.dry_run)?;
        } else if run_id.is_some() {
            println!("未找到该次清理记录（run-id 不存在）。");
        } else {
            println!("暂无可确定性恢复的清理记录。");
            print_finder_hint();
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
        }
        return Ok(());
    }

    let report = restore::restore(&entry.restorable, cli.dry_run);

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    render(&report, entry);
    Ok(())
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
        RestoreStatus::SkippedTrashMissing => "废纸篓中已无此项",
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
}
