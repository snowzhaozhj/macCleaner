//! History 命令：读清理账本回看历次清理（`list_history`），并按需只读探测某次是否仍可放回
//! （`probe_run`）。GUI 历史面的两个数据源，撤销本身仍走既有 `undo(run_id)`。
//!
//! **两侧都投影**——这是本模块的核心约束，不是优化：
//! - `HistoryEntry` 含 `deleted_paths` 与 `restorable` 两份完整路径清单。clean 是**文件级**
//!   归类（`scan_with_rules` 按最长前缀把文件归入规则），一次系统缓存清理上万条路径完全可能；
//!   单条 5000 项约 1.34 MiB，100 条整本回传约 27 MiB。历史列表一个字段都用不到这些路径，
//!   故 `HistorySummary` 只回摘要。撤销走 `undo(run_id)`，它自己从账本读完整映射——路径从不过 IPC。
//! - `RestoreOutcome` 每项含 `original` + `trashed_to` 两个完整路径（约 229 字节/项），5000 项
//!   即 1.09 MiB，与上面挡掉的同量级。故 `probe_run` **不原样返回 `RestoreReport`**，只回
//!   五类状态计数 + 有上限的失败样例。边界从后门放回来和没有边界是一回事。
//!
//! 探测（`restore(dry_run=true)`）与真实放回走**完全相同**的判定（见 `mc_core::restore`），
//! 故"可否放回"的判断不存在第二套实现；`list_history` 自己**不做任何文件系统探测**，
//! 使打开历史面的成本与账本长度解耦。

use std::collections::HashSet;
use std::path::Path;

use mc_core::history::{self, HistoryEntry};
use mc_core::restore::{self, RestoreStatus};
use serde::Serialize;

/// 失败样例的条数上限。超出即置 `sample_truncated`，由界面显式披露，杜绝静默截断。
const FAILURE_SAMPLE_LIMIT: usize = 20;

/// 一次清理在历史列表里的摘要。**不含任何路径清单**——那是本模块存在的主要理由之一。
///
/// 字段与 `HistoryEntry` 同名同义，唯独 `restorable_total` 是派生的：账本记了多少条落点映射。
/// 它只说明**清理当时**捕获到了落点，**不说明此刻还能放回**（那要 `probe_run` 探测）；
/// 但 `== 0` 是个无需探测即可断言的事实——没有映射就一定无法自动放回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistorySummary {
    pub run_id: String,
    pub timestamp: u64,
    /// 命令类型的展示串（`"clean"` / `"purge"` / `"orphans"`），取 `HistoryCommand::label()`。
    /// 回字符串而非枚举：前端只用于展示，且新增变体时前端不会因联合类型不认识而炸。
    pub command: String,
    pub freed: u64,
    pub count: usize,
    pub categories: Vec<CategorySummary>,
    pub restorable_total: usize,
}

/// 分类小结（`mc_core::history::CategoryStat` 的投影，字段相同，避免前端依赖 core 类型）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CategorySummary {
    pub name: String,
    pub size: u64,
    pub count: usize,
}

/// `list_history` 的返回体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryListing {
    /// 倒序（最新在前）的摘要，最多 `limit` 条。
    pub entries: Vec<HistorySummary>,
    /// **未截断**的真实条数。`total_matched > entries.len()` 即被截断，界面必须显式披露
    /// （照 `LargeFileReport` 的既有先例）。
    pub total_matched: usize,
    /// 本次加载跳过的无法解析行数（由 `history::load_with_skipped` 与解析同源派生）。
    /// 描述**整本账本**，不受 `limit` 截断影响。
    pub skipped_lines: usize,
    /// 账本文件路径，供界面标注数据来源（CLI `maccleaner history` 已有此先例）。
    pub ledger_path: String,
}

/// 一次只读探测的**投影**结果。故意不含逐项完整路径（KTD3 的探测侧边界）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct ProbeSummary {
    /// 此刻仍可放回的项数（dry-run 下的 `Restored` 即"将会放回"）。
    pub restored: usize,
    /// 已被证明回到原处的项数（inode 身份比对，见 `RestoreStatus::AlreadyAtOriginal`）。
    pub already_at_original: usize,
    /// 原址被占、不覆盖的项数。
    pub skipped_target_occupied: usize,
    /// 落点已不在废纸篓且无法证明已放回的项数（确已消失）。
    pub skipped_trash_missing: usize,
    /// 探测阶段即报失败的项数（dry-run 下罕见，但如实透传）。
    pub failed: usize,
    /// 本次探测的总项数（== 账本该条 `restorable` 的长度，五类计数之和）。
    pub total_probed: usize,
    /// 失败项样例（最多 `FAILURE_SAMPLE_LIMIT` 条），供界面给出可诊断的原因。
    pub failure_sample: Vec<ProbeFailure>,
    /// 失败项超过样例上限即置位，由界面显式披露"仅列出前 N 条"。
    pub sample_truncated: bool,
    /// 该条的哪些原址也出现在**更晚**的账本条目里。同一缓存目录被反复清理是常态，
    /// 而 restore 绝不覆盖原址——撤销这条会占住原址、使更晚那次再也无法自动放回。
    /// 界面据此给出后果提示（R8c）。
    pub overlapping_later_runs: Vec<OverlappingRun>,
}

/// 探测中失败的一项（只回原址，不回落点——落点路径对用户无诊断价值且是路径体积的另一半）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeFailure {
    pub original: String,
    pub reason: String,
}

/// 与本条存在原址重叠的更晚一次清理。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OverlappingRun {
    pub run_id: String,
    pub timestamp: u64,
    /// 重叠的原址项数（不回具体路径——界面只需要"有多少项"与"那次是什么时候"）。
    pub overlapping_count: usize,
}

/// 纯核心（脱离 tauri，便于单测）：读账本、倒序投影、取最新 `limit` 条。
///
/// **不做任何文件系统探测**：即便某条的 `restorable` 全部指向已消失的落点，本函数也照常
/// 正常返回。探测归 `probe_from_ledger`，故打开历史面的成本与账本长度成正比、与落点状态无关。
fn list_from_ledger(ledger_path: &Path, limit: usize) -> HistoryListing {
    // 一次读、一次解析，跳过数由**同一份内存内容**派生（`load_with_skipped`）。
    // 曾经是读两遍：`load` 一遍，再自己读一遍数行推算差值。那不只是多一次 IO——
    // 两次读发生在不同时刻，而账本是 CLI 以 `O_APPEND` 并发追加的文件，中间来一次
    // `maccleaner clean`，行数差就凭空多出 1，界面于是对着一条完全合法的记录报
    // 「有 1 行无法解析」。在一个承诺「不静默吞行」的功能里凭空造出一条坏行警告，
    // 比省那次读重要得多（评审发现）。
    let (entries, skipped_lines) = history::load_with_skipped(ledger_path);
    let total_matched = entries.len();

    // 倒序（最新在前）后取前 limit 条。账本按写入顺序即时间先后，故 rev 即倒序。
    let summaries = entries
        .iter()
        .rev()
        .take(limit)
        .map(summarize)
        .collect();

    HistoryListing {
        entries: summaries,
        total_matched,
        skipped_lines,
        ledger_path: ledger_path.display().to_string(),
    }
}

fn summarize(entry: &HistoryEntry) -> HistorySummary {
    HistorySummary {
        run_id: entry.run_id.clone(),
        timestamp: entry.timestamp,
        command: entry.command.label().to_string(),
        freed: entry.freed,
        count: entry.count,
        categories: entry
            .categories
            .iter()
            .map(|c| CategorySummary {
                name: c.name.clone(),
                size: c.size,
                count: c.count,
            })
            .collect(),
        restorable_total: entry.restorable.len(),
    }
}

/// 批量探测：一次读账本，服务整个可视窗口。
///
/// **存在的理由是账本解析次数，不是 IPC 往返次数。** 逐行各发一次 `probe_run` 时，每次都要
/// `history::load` 整本账本并反序列化每条记录的**两份完整路径清单**——首屏 12 行即 12 次全量
/// 解析，且 12 个 `spawn_blocking` 并发跑，峰值内存是账本体积的 12 倍而非 1 倍。按本模块头部
/// 的估算（单条 5000 项约 1.34 MiB），这让「打开历史面恒定廉价」这个 KTD3 的目标从**体积**
/// 一侧被架空——探测确实没进列表期（那一条是守住的），但账本被解析了 13 遍（评审发现）。
///
/// 单条 `probe_run` 保留：展开重探与撤销后重探是单行动作，为一行读一次账本是合理的。
fn probe_many_from_ledger(ledger_path: &Path, run_ids: &[String]) -> Vec<ProbeEntry> {
    let entries = history::load(ledger_path);
    run_ids
        .iter()
        .map(|run_id| ProbeEntry {
            run_id: run_id.clone(),
            summary: probe_one(&entries, run_id),
        })
        .collect()
}

/// 在**已加载**的账本上探测一条。`probe_from_ledger` 与 `probe_many_from_ledger` 共用它，
/// 使两条路径的判定逐字同源——批量版不是第二套实现。
fn probe_one(entries: &[HistoryEntry], run_id: &str) -> ProbeSummary {
    let Some(entry) = history::select_entry(entries, Some(run_id)) else {
        return ProbeSummary::default();
    };
    if entry.restorable.is_empty() {
        return ProbeSummary::default();
    }
    let report = restore::restore(&entry.restorable, true);
    project_probe(&report, find_overlapping_later_runs(entries, entry))
}

/// 一条批量探测结果。带 `run_id` 是因为前端要按行对号入座——顺序契约之外再给一个显式锚点，
/// 使前端不必依赖「返回顺序与请求顺序一致」这条隐含约定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeEntry {
    pub run_id: String,
    pub summary: ProbeSummary,
}

/// 纯核心：按 `run_id` 精确命中账本条目，只读探测其可放回状态，投影成 `ProbeSummary`。
///
/// **必须传 `Some(run_id)`**：`select_entry(.., None)` 取"全局最近含落点条目"，那是 CLI
/// 无参 `undo` 的专用默认；账本是 CLI/GUI 共享文件，GUI 任何入口用 `None` 都会被并发的
/// 终端清理劫持（见 `history::select_entry` 的文档）。
///
/// 未命中 / 无落点映射 → 全零摘要（不报错）：界面据此显示"无确定性落点记录"。
fn probe_from_ledger(ledger_path: &Path, run_id: &str) -> ProbeSummary {
    probe_one(&history::load(ledger_path), run_id)
}

/// 把 `RestoreReport` 投影成 `ProbeSummary`：五类计数 + 有上限的失败样例。
///
/// 拆成纯函数是为了**可测**：`restore(dry_run=true)` 在建父目录之前就 return 了
/// （`restore.rs` 的 `if dry_run` 早退），故今天的探测**不可能**产出 `Failed` 项——
/// 于是"失败样例有上限"这条护栏若只经 `probe_from_ledger` 施压，就是在断言 `0 <= 20`，
/// 恒真、绿着骗人。直接喂一份合成报告才能真正压到截断分支上。
///
/// 那为什么还要处理 `Failed`？因为它是 `RestoreStatus` 的合法变体，而这里是 `probe_run` 的
/// 唯一归类点。若将来 restore 的 dry-run 增加了失败判定（如提前探测跨卷），上限必须已经在位——
/// 路径体积从失败样例这个字段漏出去，与原样返回 `RestoreReport` 是同一个洞。
fn project_probe(
    report: &restore::RestoreReport,
    overlapping_later_runs: Vec<OverlappingRun>,
) -> ProbeSummary {
    let mut summary = ProbeSummary {
        total_probed: report.outcomes.len(),
        overlapping_later_runs,
        ..ProbeSummary::default()
    };
    for o in &report.outcomes {
        match o.status {
            RestoreStatus::Restored => summary.restored += 1,
            RestoreStatus::AlreadyAtOriginal => summary.already_at_original += 1,
            RestoreStatus::SkippedTargetOccupied => summary.skipped_target_occupied += 1,
            RestoreStatus::SkippedTrashMissing => summary.skipped_trash_missing += 1,
            RestoreStatus::Failed => {
                summary.failed += 1;
                if summary.failure_sample.len() < FAILURE_SAMPLE_LIMIT {
                    summary.failure_sample.push(ProbeFailure {
                        original: o.original.display().to_string(),
                        reason: o.error.clone().unwrap_or_else(|| "未知错误".to_string()),
                    });
                } else {
                    summary.sample_truncated = true;
                }
            }
        }
    }
    summary
}

/// 找出账本中**更晚**的、与本条有原址重叠的条目。
///
/// 为什么需要：同一缓存目录被反复清理是常态。`restore` 绝不覆盖原址（`restore.rs` 的安全
/// 不变量），故撤销较早的 run A 会把文件放回原址、占住它，使更晚的 run B 再也无法自动放回。
/// 这不是 bug，但用户必须在点下去之前知道（R8c）——否则"撤销 A 永久堵死 B"会被当成正常行为。
///
/// 只比对 `restorable` 的原址：`deleted_paths` 里没有落点映射的项本就无法自动放回，重叠也无后果。
fn find_overlapping_later_runs(
    entries: &[HistoryEntry],
    target: &HistoryEntry,
) -> Vec<OverlappingRun> {
    let own: HashSet<&Path> = target
        .restorable
        .iter()
        .map(|r| r.original.as_path())
        .collect();

    // 账本按写入顺序即时间先后，故"更晚"= 位于 target 之后的条目。用位置而非 timestamp 比较：
    // timestamp 只有秒精度，同秒内的两次清理用它分不出先后，而位置永远是确定的。
    //
    // 查不到即 fail-closed 返回空：曾经是 `unwrap_or(0)`，那会从 index 1 起扫、把与 target
    // 无关的条目报成"更晚的重叠"——在一个专门防止把话说过头的模块里凭空造出一条
    // 「撤销本次会使更晚那次无法自动放回」的后果提示（评审发现）。
    let Some(own_index) = entries.iter().position(|e| e.run_id == target.run_id) else {
        return Vec::new();
    };

    entries
        .iter()
        .skip(own_index + 1)
        .filter_map(|later| {
            let overlapping_count = later
                .restorable
                .iter()
                .filter(|r| own.contains(r.original.as_path()))
                .count();
            (overlapping_count > 0).then(|| OverlappingRun {
                run_id: later.run_id.clone(),
                timestamp: later.timestamp,
                overlapping_count,
            })
        })
        .collect()
}

/// 读清理账本，倒序返回最新 `limit` 条的**摘要**（不含路径清单）。
///
/// 读文件是阻塞 IO，放 `spawn_blocking`（与本 crate 其它命令一致）。
#[tauri::command]
pub async fn list_history(limit: usize) -> Result<HistoryListing, String> {
    tauri::async_runtime::spawn_blocking(move || {
        list_from_ledger(&history::default_path(), limit)
    })
    .await
    .map_err(|e| format!("读取清理账本线程异常: {e}"))
}

/// 只读探测某次清理此刻是否仍可放回。**不移动任何文件**（`restore(dry_run=true)`）。
#[tauri::command]
pub async fn probe_run(run_id: String) -> Result<ProbeSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        probe_from_ledger(&history::default_path(), &run_id)
    })
    .await
    .map_err(|e| format!("探测线程异常: {e}"))
}

/// 批量只读探测一批 `run_id`（可视窗口）。**不移动任何文件**。
///
/// 与逐条调 `probe_run` 的差别只在账本被解析几次：这里一次，那里 N 次（见
/// `probe_many_from_ledger` 的文档）。判定逻辑经 `probe_one` 与单条版共用。
#[tauri::command]
pub async fn probe_runs(run_ids: Vec<String>) -> Result<Vec<ProbeEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        probe_many_from_ledger(&history::default_path(), &run_ids)
    })
    .await
    .map_err(|e| format!("批量探测线程异常: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::history::{CategoryStat, HistoryCommand, RestoreEntry};
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn write_ledger(path: &Path, entries: &[HistoryEntry]) {
        for e in entries {
            history::record(e, path).unwrap();
        }
    }

    fn entry(run_id: &str, command: HistoryCommand, freed: u64, timestamp: u64) -> HistoryEntry {
        HistoryEntry {
            run_id: run_id.into(),
            timestamp,
            command,
            freed,
            count: 1,
            categories: vec![CategoryStat {
                name: "系统缓存".into(),
                size: freed,
                count: 1,
            }],
            deleted_paths: vec![PathBuf::from("/cache/x")],
            restorable: vec![],
        }
    }

    /// 造一条含真实落点文件的可恢复条目：落点在 `trash_dir`，原址在 `orig_dir`（默认不存在）。
    fn restorable_entry(
        run_id: &str,
        trash_dir: &Path,
        orig_dir: &Path,
        name: &str,
    ) -> HistoryEntry {
        let trashed_to = trash_dir.join(format!("{run_id}-{name}"));
        fs::write(&trashed_to, "payload").unwrap();
        let trashed_ino = fs::symlink_metadata(&trashed_to).unwrap().ino();
        let original = orig_dir.join(name);
        HistoryEntry {
            run_id: run_id.into(),
            timestamp: 100,
            command: HistoryCommand::Clean,
            freed: 7,
            count: 1,
            categories: vec![],
            deleted_paths: vec![original.clone()],
            restorable: vec![RestoreEntry {
                original,
                trashed_to,
                trashed_ino,
            }],
        }
    }

    // ---- list_from_ledger ----

    #[test]
    fn list_returns_newest_first_with_faithful_fields() {
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[
                entry("r1", HistoryCommand::Clean, 100, 1),
                entry("r2", HistoryCommand::Purge, 200, 2),
                entry("r3", HistoryCommand::Orphans, 300, 3),
            ],
        );

        let listing = list_from_ledger(&ledger, 100);

        assert_eq!(listing.total_matched, 3);
        let ids: Vec<&str> = listing.entries.iter().map(|e| e.run_id.as_str()).collect();
        assert_eq!(ids, vec!["r3", "r2", "r1"], "最新在最上");
        // 类型列如实（U1 修的既有缺陷在此有展示面）。
        let commands: Vec<&str> = listing.entries.iter().map(|e| e.command.as_str()).collect();
        assert_eq!(commands, vec!["orphans", "purge", "clean"]);
        // 数值逐字对应账本条目。
        assert_eq!(listing.entries[0].freed, 300);
        assert_eq!(listing.entries[0].count, 1);
        assert_eq!(listing.entries[0].categories.len(), 1);
        assert_eq!(listing.entries[0].categories[0].size, 300);
        assert_eq!(listing.ledger_path, ledger.display().to_string());
    }

    #[test]
    fn list_truncates_to_limit_but_reports_true_total() {
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let entries: Vec<HistoryEntry> = (0..5)
            .map(|i| entry(&format!("r{i}"), HistoryCommand::Clean, 10, i))
            .collect();
        write_ledger(&ledger, &entries);

        let listing = list_from_ledger(&ledger, 2);

        assert_eq!(listing.entries.len(), 2, "只返回 limit 条");
        assert_eq!(
            listing.total_matched, 5,
            "total_matched 须是未截断的真实条数——界面据此显式披露截断"
        );
        // 截断取的是**最新**那批，不是最旧。
        let ids: Vec<&str> = listing.entries.iter().map(|e| e.run_id.as_str()).collect();
        assert_eq!(ids, vec!["r4", "r3"]);
    }

    #[test]
    fn list_missing_ledger_is_empty_not_error() {
        let dir = tempdir().unwrap();
        let listing = list_from_ledger(&dir.path().join("nope.jsonl"), 100);
        assert!(listing.entries.is_empty());
        assert_eq!(listing.total_matched, 0);
        assert_eq!(listing.skipped_lines, 0, "文件不存在不是「跳过了行」");
    }

    #[test]
    fn list_reports_skipped_malformed_line_count() {
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let good = serde_json::to_string(&entry("ok", HistoryCommand::Clean, 1, 1)).unwrap();
        // 一行坏 JSON + 一行空行：坏行应被计入 skipped_lines，空行不应。
        fs::write(&ledger, format!("{good}\n这不是JSON\n\n{good}\n")).unwrap();

        let listing = list_from_ledger(&ledger, 100);

        assert_eq!(listing.entries.len(), 2, "有效记录照常返回");
        assert_eq!(listing.skipped_lines, 1, "如实告知跳过 1 行，不静默吞掉");
    }

    #[test]
    fn list_does_not_invent_malformed_lines_on_a_clean_ledger() {
        // 回归护栏：曾经用「非空行数 - 解析成功数」推算跳过数，而那要读第二遍文件。
        // 两次读之间账本可能被 CLI 以 O_APPEND 追加（共享文件），行数差就凭空多出 1，
        // 界面于是对着一条完全合法的记录报「有 1 行无法解析」——在一个承诺「不静默吞行」
        // 的功能里造出假警告。现在计数与解析同源，这条差异在结构上不可能出现。
        //
        // 这里直接压不变量：一本全是好行的账本，跳过数必须恒为 0。
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[
                entry("r1", HistoryCommand::Clean, 10, 1),
                entry("r2", HistoryCommand::Purge, 20, 2),
                entry("r3", HistoryCommand::Orphans, 30, 3),
            ],
        );

        let listing = list_from_ledger(&ledger, 100);

        assert_eq!(listing.entries.len(), 3);
        assert_eq!(
            listing.skipped_lines, 0,
            "好账本不得报出坏行——假的数据完整性警告比没有警告更伤信任"
        );
        // 即便只取一条（limit 截断），跳过数仍描述整本账本、且仍为 0。
        let truncated = list_from_ledger(&ledger, 1);
        assert_eq!(truncated.entries.len(), 1);
        assert_eq!(truncated.total_matched, 3);
        assert_eq!(truncated.skipped_lines, 0, "截断不得影响坏行计数");
    }

    #[test]
    fn list_reports_restorable_total_from_ledger_field() {
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[
                entry("no-mapping", HistoryCommand::Clean, 1, 1),
                restorable_entry("has-mapping", trash.path(), orig.path(), "a.txt"),
            ],
        );

        let listing = list_from_ledger(&ledger, 100);

        let by_id = |id: &str| {
            listing
                .entries
                .iter()
                .find(|e| e.run_id == id)
                .unwrap()
                .restorable_total
        };
        assert_eq!(by_id("no-mapping"), 0, "旧记录无落点映射");
        assert_eq!(by_id("has-mapping"), 1);
    }

    #[test]
    fn list_summary_serialization_carries_no_path_lists() {
        // **锁死 KTD3 的列表侧边界**：防将来有人图省事直接返回 HistoryEntry。
        // 一次 clean 可产生上万条路径，整本回传约 27 MiB，而列表一个字段都用不到它们。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[restorable_entry("r1", trash.path(), orig.path(), "secret.txt")],
        );

        let json = serde_json::to_string(&list_from_ledger(&ledger, 100)).unwrap();

        assert!(!json.contains("deleted_paths"), "摘要不得含 deleted_paths: {json}");
        assert!(!json.contains("restorable\""), "摘要不得含 restorable 清单: {json}");
        assert!(
            !json.contains("secret.txt"),
            "任何被清理项的路径都不得出现在列表返回体里: {json}"
        );
        // 对照：该带的字段确实带了（否则这条断言可能因返回空而恒真）。
        assert!(json.contains("\"restorable_total\":1"), "应回落点条数: {json}");
    }

    #[test]
    fn list_does_not_probe_the_filesystem() {
        // **锁死「探测不在列表期」**（KTD3 的性能契约）：落点指向根本不存在的路径，
        // 列表仍须正常返回、不报错、restorable_total 照实。
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let mut e = entry("r1", HistoryCommand::Clean, 5, 1);
        e.restorable = vec![RestoreEntry {
            original: PathBuf::from("/definitely/not/here/a.txt"),
            trashed_to: PathBuf::from("/definitely/not/in/trash/a.txt"),
            trashed_ino: 12345,
        }];
        write_ledger(&ledger, &[e]);

        let listing = list_from_ledger(&ledger, 100);

        assert_eq!(listing.entries.len(), 1);
        assert_eq!(
            listing.entries[0].restorable_total, 1,
            "restorable_total 取自账本字段，不取自探测"
        );
    }

    // ---- probe_from_ledger ----

    #[test]
    fn probe_reports_restorable_when_trash_dest_intact() {
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[restorable_entry("r1", trash.path(), orig.path(), "a.txt")],
        );

        let summary = probe_from_ledger(&ledger, "r1");

        assert_eq!(summary.restored, 1, "落点齐全 → 将会放回");
        assert_eq!(summary.total_probed, 1);
        assert_eq!(summary.already_at_original, 0);
        assert_eq!(summary.skipped_trash_missing, 0);
    }

    #[test]
    fn probe_reports_already_at_original_after_a_real_restore() {
        // 跨 tab 陈旧读取的**后端支点**：已在 Clean 回执撤销过，历史面探测须报"已放回原处"，
        // 而不是因为账本里还有 restorable 就谎称可撤销。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let e = restorable_entry("r1", trash.path(), orig.path(), "a.txt");
        write_ledger(&ledger, std::slice::from_ref(&e));

        // 真放回一次（模拟用户在 Clean 回执点了撤销）。
        assert_eq!(restore::restore(&e.restorable, false).restored_count(), 1);

        let summary = probe_from_ledger(&ledger, "r1");

        assert_eq!(summary.already_at_original, 1, "inode 证明它已回到原处");
        assert_eq!(summary.restored, 0, "不得再谎称可放回");
    }

    #[test]
    fn probe_reports_trash_missing_when_data_is_really_gone() {
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let e = restorable_entry("r1", trash.path(), orig.path(), "a.txt");
        write_ledger(&ledger, std::slice::from_ref(&e));
        // 模拟用户清空废纸篓，且原址为空。
        fs::remove_file(&e.restorable[0].trashed_to).unwrap();

        let summary = probe_from_ledger(&ledger, "r1");

        assert_eq!(summary.skipped_trash_missing, 1);
        assert_eq!(summary.restored, 0);
        assert_eq!(summary.already_at_original, 0, "证明不了就不得说已放回");
    }

    #[test]
    fn probe_changes_nothing_on_disk() {
        // R9 的安全底座：探测前后落点与原址一个字节都不许动。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let e = restorable_entry("r1", trash.path(), orig.path(), "a.txt");
        write_ledger(&ledger, std::slice::from_ref(&e));
        let trashed = &e.restorable[0].trashed_to;
        let original = &e.restorable[0].original;
        let ino_before = fs::symlink_metadata(trashed).unwrap().ino();

        let summary = probe_from_ledger(&ledger, "r1");
        assert_eq!(summary.restored, 1, "前提：这是一个「可放回」的探测");

        assert!(trashed.exists(), "落点必须原封不动留在废纸篓");
        assert_eq!(
            fs::symlink_metadata(trashed).unwrap().ino(),
            ino_before,
            "落点不得被替换"
        );
        assert_eq!(fs::read_to_string(trashed).unwrap(), "payload");
        assert!(!original.exists(), "探测不得在原址创建任何东西");
    }

    #[test]
    fn probe_unknown_run_id_returns_empty_summary() {
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[restorable_entry("r1", trash.path(), orig.path(), "a.txt")],
        );

        let summary = probe_from_ledger(&ledger, "does-not-exist");

        assert_eq!(summary, ProbeSummary::default(), "未命中应给空摘要，不 panic");
        assert_eq!(summary.total_probed, 0);
    }

    #[test]
    fn probe_entry_without_mapping_returns_empty_summary() {
        let dir = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(&ledger, &[entry("r1", HistoryCommand::Clean, 1, 1)]);

        let summary = probe_from_ledger(&ledger, "r1");

        assert_eq!(summary.total_probed, 0, "无落点映射即无可探测");
    }

    #[test]
    fn probe_only_touches_the_named_run_leaving_newer_entries_alone() {
        // AE8：按 run_id 精确命中。给定较早的 run_id，更晚那条含落点条目须原样保留。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let old = restorable_entry("old", trash.path(), orig.path(), "old.txt");
        let newer = restorable_entry("newer", trash.path(), orig.path(), "new.txt");
        write_ledger(&ledger, &[old.clone(), newer.clone()]);

        let summary = probe_from_ledger(&ledger, "old");

        assert_eq!(summary.total_probed, 1, "只探测该条自身的项");
        assert!(
            newer.restorable[0].trashed_to.exists(),
            "更晚条目的落点原样保留"
        );
        assert!(!newer.restorable[0].original.exists());
    }

    #[test]
    fn probe_summary_serialization_carries_no_path_lists() {
        // **锁死 KTD3 的探测侧边界**：RestoreOutcome 每项含两个完整路径（约 229 字节），
        // 5000 项即 1.09 MiB。原样返回 RestoreReport 就是把 list_history 挡掉的体积
        // 从后门放回来。只有失败样例（上限 20 条）可以带路径。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        // 30 项全部可放回（无失败）→ 返回体里不该出现任何一条原址。
        let mut e = entry("r1", HistoryCommand::Clean, 30, 1);
        e.restorable = (0..30)
            .map(|i| {
                let name = format!("probe-secret-{i}.txt");
                let trashed_to = trash.path().join(&name);
                fs::write(&trashed_to, "x").unwrap();
                RestoreEntry {
                    original: orig.path().join(&name),
                    trashed_ino: fs::symlink_metadata(&trashed_to).unwrap().ino(),
                    trashed_to,
                }
            })
            .collect();
        write_ledger(&ledger, &[e]);

        let summary = probe_from_ledger(&ledger, "r1");
        assert_eq!(summary.restored, 30, "前提：30 项都可放回");

        let json = serde_json::to_string(&summary).unwrap();
        assert!(
            !json.contains("probe-secret-"),
            "可放回项的路径不得出现在探测返回体里: {json}"
        );
        assert!(!json.contains("trashed_to"), "落点路径一律不出 IPC: {json}");
        assert!(json.contains("\"restored\":30"), "计数须如实: {json}");
    }

    #[test]
    fn probe_failure_sample_is_capped_and_discloses_truncation() {
        // 失败样例是 `ProbeSummary` 里**唯一**带路径的字段，故它必须有上限且截断可被披露。
        //
        // 直接喂合成报告而非走 probe_from_ledger：`restore(dry_run=true)` 在 `if dry_run`
        // 处早退，今天不可能产出 Failed 项，若经账本施压这条断言就是 `0 <= 20`——恒真、
        // 绿着骗人。合成报告才能真正压到截断分支（见 project_probe 的文档）。
        let failed = |i: usize| restore::RestoreOutcome {
            original: PathBuf::from(format!("/secret/fail-{i}.txt")),
            trashed_to: PathBuf::from(format!("/Trash/fail-{i}.txt")),
            status: RestoreStatus::Failed,
            error: Some("跨卷 rename 失败".into()),
        };
        let over_limit = FAILURE_SAMPLE_LIMIT + 5;
        let report = restore::RestoreReport {
            outcomes: (0..over_limit).map(failed).collect(),
            dry_run: true,
        };

        let s = project_probe(&report, vec![]);

        assert_eq!(s.failed, over_limit, "失败计数如实，不受样例上限影响");
        assert_eq!(
            s.failure_sample.len(),
            FAILURE_SAMPLE_LIMIT,
            "样例被截到上限——否则路径体积从这个字段漏出去"
        );
        assert!(s.sample_truncated, "截断必须被显式披露，不静默");
        // 样例带原因（这才是它存在的理由：让失败可诊断）。
        assert_eq!(s.failure_sample[0].reason, "跨卷 rename 失败");
        // 落点路径一律不出 IPC，即便在失败样例里。
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("/Trash/"), "失败样例不得带落点路径: {json}");
    }

    #[test]
    fn probe_failure_sample_not_truncated_at_exactly_the_limit() {
        // 边界的另一侧：恰好等于上限时不得虚报截断（否则界面对着完整清单说"仅列出前 N 条"）。
        let failed = |i: usize| restore::RestoreOutcome {
            original: PathBuf::from(format!("/f{i}")),
            trashed_to: PathBuf::from("/T"),
            status: RestoreStatus::Failed,
            error: None,
        };
        let report = restore::RestoreReport {
            outcomes: (0..FAILURE_SAMPLE_LIMIT).map(failed).collect(),
            dry_run: true,
        };

        let s = project_probe(&report, vec![]);

        assert_eq!(s.failure_sample.len(), FAILURE_SAMPLE_LIMIT);
        assert!(!s.sample_truncated, "恰好等于上限不算截断");
        assert_eq!(s.failure_sample[0].reason, "未知错误", "无错误详情时给兜底串");
    }

    #[test]
    fn probe_counts_sum_to_total_probed() {
        // 恒等对账（R12 的后端一侧）：五类计数之和必须等于总探测项数，否则界面的数字对不上账。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let mut e = entry("r1", HistoryCommand::Clean, 3, 1);
        // 三种不同物理状态混合：可放回、已在原处、确已消失。
        let ok = {
            let p = trash.path().join("ok.txt");
            fs::write(&p, "x").unwrap();
            RestoreEntry {
                original: orig.path().join("ok.txt"),
                trashed_ino: fs::symlink_metadata(&p).unwrap().ino(),
                trashed_to: p,
            }
        };
        let restored_already = {
            let target = orig.path().join("back.txt");
            fs::write(&target, "y").unwrap();
            RestoreEntry {
                original: target.clone(),
                trashed_to: trash.path().join("gone-back.txt"), // 落点已不在
                trashed_ino: fs::symlink_metadata(&target).unwrap().ino(), // 但原址 inode 相符
            }
        };
        let gone = RestoreEntry {
            original: orig.path().join("gone.txt"),
            trashed_to: trash.path().join("never-existed.txt"),
            trashed_ino: 999_999,
        };
        e.restorable = vec![ok, restored_already, gone];
        write_ledger(&ledger, &[e]);

        let s = probe_from_ledger(&ledger, "r1");

        assert_eq!(s.total_probed, 3);
        assert_eq!(s.restored, 1);
        assert_eq!(s.already_at_original, 1);
        assert_eq!(s.skipped_trash_missing, 1);
        assert_eq!(
            s.restored + s.already_at_original + s.skipped_target_occupied
                + s.skipped_trash_missing + s.failed,
            s.total_probed,
            "五类计数之和必须等于总项数——每一项恰好归入一类"
        );
    }

    // ---- 同址跨 run（R8c） ----

    #[test]
    fn probe_reports_overlapping_later_runs_for_the_same_original() {
        // R8c：同一缓存目录被 run A 与更晚的 run B 先后清理。撤销 A 会占住原址，
        // 使 B 再也无法自动放回（restore 绝不覆盖）。界面必须在点下去之前告知。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");

        let shared = orig.path().join("cache.db");
        let mk = |run_id: &str, ts: u64| {
            let trashed_to = trash.path().join(format!("{run_id}-cache.db"));
            fs::write(&trashed_to, "x").unwrap();
            HistoryEntry {
                run_id: run_id.into(),
                timestamp: ts,
                command: HistoryCommand::Clean,
                freed: 1,
                count: 1,
                categories: vec![],
                deleted_paths: vec![shared.clone()],
                restorable: vec![RestoreEntry {
                    original: shared.clone(),
                    trashed_ino: fs::symlink_metadata(&trashed_to).unwrap().ino(),
                    trashed_to,
                }],
            }
        };
        write_ledger(&ledger, &[mk("A", 100), mk("B", 200)]);

        let earlier = probe_from_ledger(&ledger, "A");
        assert_eq!(earlier.overlapping_later_runs.len(), 1, "A 应看到更晚的 B");
        assert_eq!(earlier.overlapping_later_runs[0].run_id, "B");
        assert_eq!(earlier.overlapping_later_runs[0].timestamp, 200, "供界面标出 B 的时间");
        assert_eq!(earlier.overlapping_later_runs[0].overlapping_count, 1);

        // 反向不成立：B 是最晚那条，它前面的 A 不构成"更晚的重叠"。
        let later = probe_from_ledger(&ledger, "B");
        assert!(
            later.overlapping_later_runs.is_empty(),
            "最晚那条不应报告重叠——撤销它不会堵死任何更晚的清理"
        );
    }

    // ---- 批量探测（一次读账本服务整个窗口）----

    #[test]
    fn probe_many_matches_single_probe_for_every_run() {
        // 批量版不是第二套实现：逐条结果必须与单条版逐字相同（两者共用 probe_one）。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let a = restorable_entry("a", trash.path(), orig.path(), "a.txt");
        let b = restorable_entry("b", trash.path(), orig.path(), "b.txt");
        // **b 的落点被删掉**：让 a 与 b 的物理状态不同（a 可放回、b 废纸篓已空）。
        //
        // 曾经这两条物理状态完全相同，于是「所有有映射的 run 共用同一份摘要」这个错误实现
        // 也能全绿——判据压在了没有 bug 会去碰的地方（跨模型评审发现）。现实中这正是最危险的
        // 串用方向：某行的落点已被清空，却拿到邻行「可放回」的结论，界面于是给出一个
        // 会失败的撤销入口。
        fs::remove_file(&b.restorable[0].trashed_to).unwrap();
        // 第三条无落点映射：批量版对它也须给全零摘要。
        write_ledger(&ledger, &[a, b, entry("c", HistoryCommand::Clean, 1, 3)]);

        let ids = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let batch = probe_many_from_ledger(&ledger, &ids);

        assert_eq!(batch.len(), 3, "每个请求的 run_id 都要有结果");
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(&batch[i].run_id, id, "结果顺序与请求顺序一致");
            assert_eq!(
                batch[i].summary,
                probe_from_ledger(&ledger, id),
                "批量与单条对同一 run_id 必须给出完全相同的摘要"
            );
        }
        // 三条各不相同的物理事实，逐条钉住——任何"串用一份摘要"的实现都会在此变红。
        assert_eq!(batch[0].summary.restored, 1, "a 的落点仍在废纸篓 → 可放回");
        assert_eq!(batch[1].summary.restored, 0, "b 的落点已被删 → 不可放回");
        assert_eq!(
            batch[1].summary.skipped_trash_missing, 1,
            "b 应报废纸篓中已无此项，而非沿用 a 的可放回结论"
        );
        assert_eq!(batch[2].summary, ProbeSummary::default(), "无落点条目给全零");
    }

    #[test]
    fn probe_many_handles_unknown_ids_and_empty_request() {
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[restorable_entry("known", trash.path(), orig.path(), "a.txt")],
        );

        let batch = probe_many_from_ledger(
            &ledger,
            &["known".to_string(), "ghost".to_string()],
        );
        assert_eq!(batch.len(), 2, "未命中的 id 也要占位，前端才能按行对号");
        assert_eq!(batch[0].summary.restored, 1);
        assert_eq!(batch[1].summary, ProbeSummary::default(), "未命中给全零，不 panic");

        assert!(probe_many_from_ledger(&ledger, &[]).is_empty(), "空请求给空结果");
    }

    #[test]
    fn probe_many_changes_nothing_on_disk() {
        // 与单条版同一条安全底座：批量探测也绝不动文件。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let e = restorable_entry("r1", trash.path(), orig.path(), "a.txt");
        write_ledger(&ledger, std::slice::from_ref(&e));
        let trashed = &e.restorable[0].trashed_to;
        let ino_before = fs::symlink_metadata(trashed).unwrap().ino();

        let batch = probe_many_from_ledger(&ledger, &["r1".to_string()]);
        assert_eq!(batch[0].summary.restored, 1, "前提：这是可放回的探测");

        assert!(trashed.exists(), "落点必须原封不动");
        assert_eq!(fs::symlink_metadata(trashed).unwrap().ino(), ino_before);
        assert!(!e.restorable[0].original.exists(), "不得在原址创建任何东西");
    }

    #[test]
    fn probe_many_serialization_carries_no_path_lists() {
        // 批量版同样受 KTD3 的探测侧边界约束——多一条命令不等于多一个后门。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let mut e = entry("r1", HistoryCommand::Clean, 30, 1);
        e.restorable = (0..30)
            .map(|i| {
                let name = format!("batch-secret-{i}.txt");
                let trashed_to = trash.path().join(&name);
                fs::write(&trashed_to, "x").unwrap();
                RestoreEntry {
                    original: orig.path().join(&name),
                    trashed_ino: fs::symlink_metadata(&trashed_to).unwrap().ino(),
                    trashed_to,
                }
            })
            .collect();
        write_ledger(&ledger, std::slice::from_ref(&e));

        let batch = probe_many_from_ledger(&ledger, &["r1".to_string()]);
        let json = serde_json::to_string(&batch).unwrap();

        assert!(!json.contains("batch-secret-"), "批量返回体不得含路径: {json}");
        assert!(!json.contains("trashed_to"), "落点路径一律不出 IPC: {json}");
        assert!(json.contains("\"restored\":30"), "计数须如实: {json}");
    }

    #[test]
    fn probe_reports_no_overlap_for_distinct_originals() {
        // 对照：原址不同的两次清理互不相干，不得虚报后果提示（否则提示成了噪音）。
        let dir = tempdir().unwrap();
        let trash = tempdir().unwrap();
        let orig = tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        write_ledger(
            &ledger,
            &[
                restorable_entry("A", trash.path(), orig.path(), "a.txt"),
                restorable_entry("B", trash.path(), orig.path(), "b.txt"),
            ],
        );

        let summary = probe_from_ledger(&ledger, "A");

        assert!(
            summary.overlapping_later_runs.is_empty(),
            "不同原址不构成重叠，不得虚报"
        );
    }
}
