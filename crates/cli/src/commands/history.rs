//! `maccleaner history` 子命令 + clean/purge 完成后写账本的薄封装（issue #24）。
//!
//! 展示是纯读：把 `~/.local/state/maccleaner/history.jsonl` 逐行读回，按时间列出每次清理的
//! 「多久以前 / 类型 / 释放量 / 条数」，末尾给累计。写账本的实际序列化在 `mc_core::history`，
//! 这里只负责"拿到清理报告后追加一条 + 失败优雅降级"。

use crate::Cli;
use mc_core::history::{self, HistoryCommand};
use mc_core::models::{CleanReport, ScanItem};

use anyhow::Result;
use humansize::{format_size, DECIMAL};
use std::time::{SystemTime, UNIX_EPOCH};

/// clean/purge 成功清理后调用：构建账本条目并追加写入。
///
/// **优雅降级**：写失败只记 warn，绝不返回 Err、绝不中断清理主流程（账本是旁路观测，
/// 不是清理的一部分）。无成功项时不写（避免空记录污染账本）。实际写入逻辑在
/// `mc_core::history::record_run`（CLI/GUI 共享真源）；CLI 不需要它回传的 `run_id`，丢弃即可。
pub fn record(command: HistoryCommand, items: &[&ScanItem], report: &CleanReport) {
    let _ = history::record_run(command, items, report);
}

pub fn run(cli: &Cli) -> Result<()> {
    let path = history::default_path();
    // 用带跳过计数的入口：CLI 曾是三面里唯一对坏行一字不提的一面，于是新版本写入的
    // 类型行被旧二进制跳过后，这里的累计会静默少算，而用户看到的是一份声称完整的账本。
    let (entries, skipped) = history::load_with_skipped(&path);

    if cli.json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }

    if entries.is_empty() {
        println!("暂无清理记录。");
        // 类型列表从 `HistoryCommand::ALL` 生成而不是手写：这句话此前只提 clean 与 purge，
        // 于是用过卸载或孤儿清理的用户会以为自己那次不算。动态生成让它在下一次新增变体时
        // 自动跟上，而不是又留下一处需要有人记得改的文案。
        let types: Vec<&str> = HistoryCommand::ALL.iter().map(|c| c.label()).collect();
        println!(
            "运行任一清理后，回收趋势会在此累计（记录这些类型：{}；analyze 来自界面里的分析器删除）。",
            types.join(" / ")
        );
        print_skipped_disclosure(skipped);
        return Ok(());
    }

    println!("清理账本（{}）\n", path.display());

    let now = now_unix_secs();
    // 类型列宽取最长命令标签，不写魔数：写死的 7 装不下 `uninstall`（9 宽），会把后续列的
    // 对齐挤歪，而下一次新增变体时又会歪一次。
    let cmd_w = history::command_label_width();
    let mut total_freed: u64 = 0;
    let mut total_count: usize = 0;
    for entry in &entries {
        total_freed += entry.freed;
        total_count += entry.count;
        // run-id 列在最前，因为它是**定向撤销唯一的入口**：`maccleaner undo <run-id>`。
        // 不打印它的话，那条逃生口在 CLI 里无从发现——用户只能去 `history --json` 里自己挖。
        println!(
            "  {:<21} {:<10} {:<cmd_w$} 释放 {:<10} {} 项",
            entry.run_id,
            humanize_age(now.saturating_sub(entry.timestamp)),
            entry.command.label(),
            format_size(entry.freed, DECIMAL),
            entry.count,
        );
    }

    // 「累计」的口径必须说出来：账本按设计不改写已有条目（只增不改），故撤销**不会**
    // 从这里扣回去。补齐覆盖后撤销成了一等流程，这个数会系统性偏高——不注明就是又一处
    // 会被证伪的笼统承诺。
    println!(
        "\n  累计：释放 {}，共 {} 项，{} 次清理（历次记录之和，不扣除已放回的部分）",
        format_size(total_freed, DECIMAL),
        total_count,
        entries.len(),
    );
    print_skipped_disclosure(skipped);

    Ok(())
}

/// 披露本次加载跳过的坏行数。
///
/// 存在的理由不是好看：跳过的行可能是**更新版本写入的新类型行**，而它恰好是最近一次清理。
/// 沉默会让 `history` 的累计静默少算，也让无参 `undo` 在用户不知情时打到更早的一条。
pub(crate) fn print_skipped_disclosure(skipped: usize) {
    if let Some(text) = skipped_disclosure_text(skipped) {
        println!("{text}");
    }
}

/// 坏行披露的文案；无坏行时返回 `None`。
///
/// 拆成纯函数只为**可测**（与 `undo::skip_reason` 同一理由）：这句话是诚实性的承载点。
/// 它必须把「可能来自更新版本」这一可能说出来——否则在版本偏斜场景下，它会把完好的数据
/// 一口断定为损坏，而用户被这条噪声训练成忽略它之后，真损坏就没有信号了。
pub(crate) fn skipped_disclosure_text(skipped: usize) -> Option<String> {
    if skipped == 0 {
        return None;
    }
    Some(format!(
        "\n  注意：账本中有 {skipped} 行无法解析，已跳过（可能来自更新版本写入的记录，\
         也可能是文件损坏）。"
    ))
}

pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 把"多少秒以前"换算成克制的中文相对时间。纯算术，不引时区/日历依赖
/// （见 `history::HistoryEntry::timestamp` 的取舍说明）。
pub(crate) fn humanize_age(secs_ago: u64) -> String {
    match secs_ago {
        0..=59 => "刚刚".to_string(),
        60..=3599 => format!("{} 分钟前", secs_ago / 60),
        3600..=86_399 => format!("{} 小时前", secs_ago / 3600),
        _ => format!("{} 天前", secs_ago / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanize_age_buckets() {
        assert_eq!(humanize_age(0), "刚刚");
        assert_eq!(humanize_age(59), "刚刚");
        assert_eq!(humanize_age(60), "1 分钟前");
        assert_eq!(humanize_age(3599), "59 分钟前");
        assert_eq!(humanize_age(3600), "1 小时前");
        assert_eq!(humanize_age(86_400), "1 天前");
        assert_eq!(humanize_age(200_000), "2 天前");
    }
}
