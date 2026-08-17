//! 只读清理账本（issue #24）。
//!
//! 每次 clean/purge 成功删除后，向 `~/.local/state/maccleaner/history.jsonl` **追加**一行 JSON
//! （JSONL：一行一条，append 不覆盖），记录本次回收的时间/类型/各分类/总量/成功路径。
//! 数据源是清理报告里**只含成功项**的部分（`CleanReport` success 项 == `CleaningDone.deleted_paths`），
//! 故账本天然只记真正被删掉的东西。
//!
//! 设计约束：
//! - **零遥测纯本地**：只写用户自己机器上的 state 目录，不含任何网络。
//! - **优雅降级**：写账本失败绝不能让清理本身报错——调用方负责吞掉 `record` 的 Err 记 warn。
//! - **不做 undo**：这是只读账本，恢复靠废纸篓；undo 是独立命题（Trash 非事务日志）。
//! - **无重依赖**：run-id/时间戳用 `std::time`，序列化复用已有的 `serde`/`serde_json`。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::models::{CleanReport, ScanItem, CATEGORY_UNCATEGORIZED};

/// 账本记录的命令类型。序列化为小写字符串（`"clean"` / `"purge"` / `"orphans"` /
/// `"uninstall"` / `"analyze"`），便于人读与外部消费。
///
/// `Orphans` 是后加的：孤儿清理此前被错记为 `Clean`，而 `maccleaner history` 与
/// `maccleaner undo` 都用 `label()` 渲染类型列——即用户今天就在 CLI 里看到孤儿清理显示为
/// "clean"。旧账本行不含 `"orphans"` 值，故加变体对读旧行完全兼容。
///
/// `Uninstall` 与 `Analyze` 同理后加（覆盖补齐轮）。**不得**把它们挂到 `Clean` 上省事：
/// 类型列撒谎在本仓有先例被当作真 bug 修过（就是上面那条孤儿显示成 clean）。
///
/// **变体名此后不可更改。** 名字即磁盘格式：改名会让所有已写出的该类型行变成坏行。
///
/// **旧版本二进制读到新值的代价，按面各不相同**（覆盖补齐轮的 KTD8）：
/// - TUI 与 GUI 走 `load_with_skipped` 并用警示色渲染「有 N 行无法解析」——降级可见。
/// - CLI 曾经是唯一沉默的一面（`load` 丢弃跳过计数），于是旧 CLI 的无参 `undo` 会跳过新类型行、
///   **静默命中更早的一次清理并放回它**——正是 `select_entry` 警告的那种劫持，只是劫持源
///   从并发清理换成了版本偏斜。本轮已把 CLI 拉到同一披露水平；已发布旧二进制的这个行为
///   作为不可挽救的代价接受（宽容解析救不了已发布的二进制）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryCommand {
    Clean,
    Purge,
    Orphans,
    Uninstall,
    Analyze,
}

impl HistoryCommand {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            HistoryCommand::Clean => "clean",
            HistoryCommand::Purge => "purge",
            HistoryCommand::Orphans => "orphans",
            HistoryCommand::Uninstall => "uninstall",
            HistoryCommand::Analyze => "analyze",
        }
    }

    /// 全部变体。护栏用它对「声明覆盖了哪些命令类型」做集合断言，而不是再抄一遍关键词列表——
    /// 复述判据的护栏会与判据各自漂移，引用同一判据的护栏不会。
    pub const ALL: [HistoryCommand; 5] = [
        HistoryCommand::Clean,
        HistoryCommand::Purge,
        HistoryCommand::Orphans,
        HistoryCommand::Uninstall,
        HistoryCommand::Analyze,
    ];
}

/// 类型列的展示宽度：最长命令标签的宽度。
///
/// 不写魔数——新增变体时它自动跟上。写死的宽度会在下一次扩展时静默截断：`uninstall` 是
/// 9 宽，而 TUI 列表此前上限 8，会把它截成 `uninstal…`；CLI 的最小宽 7 不截断但会把
/// 后续列的对齐挤歪。
///
/// 用 `len()` 当宽度成立的前提是**全部标签都是 ASCII**（它们是命令名，不该本地化——
/// 账本是磁盘格式，类型值本身就是这些串）。若哪天引入非 ASCII 标签，这里要换成
/// 按显示宽度计算，`command_labels_are_ascii` 会先红。
#[must_use]
pub fn command_label_width() -> usize {
    HistoryCommand::ALL
        .iter()
        .map(|c| c.label().len())
        .max()
        .unwrap_or(0)
}

/// 单个分类在一次清理里的回收小结。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryStat {
    pub name: String,
    pub size: u64,
    pub count: usize,
}

/// 一条可确定性恢复的映射：原始路径 → 移入废纸篓后的落点（含 inode 身份）。
///
/// 只有 Trash 删除且落点+inode 捕获成功的成功项才产生此映射（见 `cleaner::Cleaner::move_to_trash`）。
/// `maccleaner undo` 据此把 `trashed_to` 放回 `original`，并用 `trashed_ino` 校验废纸篓里的名字仍是当初那个文件
/// （macOS 清空后复用名字，仅凭路径会误恢复无关同名文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreEntry {
    pub original: PathBuf,
    pub trashed_to: PathBuf,
    pub trashed_ino: u64,
}

/// 一次清理的账本条目（JSONL 中的一行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// 本次运行的唯一标识（纳秒时间戳 + 进程号，纯本地防碰撞，无跨机语义）。
    pub run_id: String,
    /// Unix 秒时间戳（UTC）。展示端换算成"多久以前"，不在此处做日历运算以免引时区依赖。
    pub timestamp: u64,
    pub command: HistoryCommand,
    /// 本次成功释放的总字节数（== 各分类 size 之和 == `CleanReport::total_freed`）。
    pub freed: u64,
    /// 本次成功删除的条目数。
    pub count: usize,
    pub categories: Vec<CategoryStat>,
    /// 成功删除的路径列表（只含成功项，与剪树安全数据源同源）。
    pub deleted_paths: Vec<PathBuf>,
    /// 可确定性恢复的映射（原始路径 → 废纸篓落点）。只含 Trash 删除且捕获到落点的成功项，
    /// 故通常是 `deleted_paths` 的子集。`#[serde(default)]` 保证 #24 已写入的旧账本行
    /// （无此字段）仍能加载——旧行 `restorable` 为空，`maccleaner undo` 对其降级到 Finder 放回。
    #[serde(default)]
    pub restorable: Vec<RestoreEntry>,
}

impl HistoryEntry {
    /// 从"选中项 + 清理报告"构建账本条目。
    ///
    /// `items` 是提交给 `Engine::clean` 的项（带 category/size），`report` 标注每项成败。
    /// 只把**成功删除**的项计入：按路径把成功项回连到其分类，聚合出各分类的 size/count。
    /// 二者的成功集合一致（cleaner 的 `deleted_paths` 也走 `filter(success)`）。
    #[must_use]
    pub fn from_report(command: HistoryCommand, items: &[&ScanItem], report: &CleanReport) -> Self {
        use std::collections::BTreeMap;

        // 成功删除的路径集合（顺序保留用于 deleted_paths）。
        let deleted_paths: Vec<PathBuf> = report
            .cleaned
            .iter()
            .filter(|c| c.success)
            .map(|c| c.path.clone())
            .collect();
        let deleted_set: std::collections::HashSet<&Path> =
            deleted_paths.iter().map(PathBuf::as_path).collect();

        // 按分类聚合成功项（BTreeMap 使输出按分类名稳定排序）。
        let mut by_cat: BTreeMap<String, (u64, usize)> = BTreeMap::new();
        for item in items {
            if deleted_set.contains(item.path.as_path()) {
                // 空分类归入中立兜底名，既不产出空名统计项、也不丢掉它：丢掉会让下面那条
                // 「freed == Σcategories.size」失效（它的体积仍计入 report.total_freed），
                // 产出空名则让界面渲染出一个前导空格加裸体积的行。空分类本身是调用方缺陷，
                // 拦在源头（各面测试断言自己的路径不产出空分类），这里只负责不放大它。
                let name = if item.category.is_empty() {
                    CATEGORY_UNCATEGORIZED.to_string()
                } else {
                    item.category.clone()
                };
                let e = by_cat.entry(name).or_insert((0, 0));
                e.0 += item.size;
                e.1 += 1;
            }
        }
        let categories = by_cat
            .into_iter()
            .map(|(name, (size, count))| CategoryStat { name, size, count })
            .collect();

        // 可恢复映射：成功且捕获到废纸篓落点+inode 的项（Trash 删除专属；永久删除/捕获失败无落点）。
        let restorable: Vec<RestoreEntry> = report
            .cleaned
            .iter()
            .filter(|c| c.success)
            .filter_map(|c| {
                // 路径与 inode 必须成对；缺一即视为未捕获，不产生可恢复映射。
                match (c.trashed_to.clone(), c.trashed_ino) {
                    (Some(trashed_to), Some(trashed_ino)) => Some(RestoreEntry {
                        original: c.path.clone(),
                        trashed_to,
                        trashed_ino,
                    }),
                    _ => None,
                }
            })
            .collect();

        Self {
            run_id: gen_run_id(),
            timestamp: now_unix_secs(),
            command,
            freed: report.total_freed,
            count: report.success_count,
            categories,
            deleted_paths,
            restorable,
        }
    }
}

/// 账本文件默认路径：`~/.local/state/maccleaner/history.jsonl`。
///
/// 显式拼 `.local/state`（而非 `dirs::state_dir`）：后者在 macOS 上返回 `None`，
/// 而 issue 明确要求这个跨平台一致的落点。
#[must_use]
pub fn default_path() -> PathBuf {
    crate::platform::get_home_dir()
        .join(".local/state/maccleaner/history.jsonl")
}

/// 选出要恢复的账本条目（CLI `maccleaner undo` 与 GUI 撤销共享的单一真源）。
///
/// - 给定 `run_id`：精确匹配该次运行（即便它无可恢复映射，也交由调用方给出降级提示）。
///   GUI 回执撤销**必须**走这条：账本是 CLI/GUI 共享文件，只有按回执自身 `run_id` 精确命中
///   才能保证撤销的是"这张回执那次"，而非被终端 `maccleaner clean` 或后续清理写入的更新条目劫持。
/// - 未给定：取**最近一条含可恢复映射**的条目（跳过无映射的旧记录，避免"undo 却说没东西可恢复"）。
///   CLI `maccleaner undo`（无参）用此默认。
#[must_use]
pub fn select_entry<'a>(
    entries: &'a [HistoryEntry],
    run_id: Option<&str>,
) -> Option<&'a HistoryEntry> {
    match run_id {
        Some(id) => entries.iter().find(|e| e.run_id == id),
        None => entries.iter().rev().find(|e| !e.restorable.is_empty()),
    }
}

/// 追加一条账本记录（JSONL：序列化成一行 + 换行，`O_APPEND` 不覆盖既有内容）。
///
/// 失败即返回 Err（父目录建不出、无写权限等），由调用方优雅降级——**绝不 panic、
/// 也不让清理主流程失败**。
pub fn record(entry: &HistoryEntry, path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 负载**前置**一个换行（R33）：上一次写入若在中途失败（磁盘写满、I/O 错误），会留下一段
    // 没有结尾换行的残尾，而 `O_APPEND` 下无法回退（`set_len` 会砍掉别人的行）。不前置的话，
    // 下一次成功追加就与残尾拼成一行，**同时**毁掉残尾和这条本来完好的新记录。前置后代价
    // 上限压回「一行」。触发场景不是理论：这是个磁盘清理工具，用户恰恰在盘满时运行它。
    // 读取侧无需改动——`load_with_skipped` 已把空行当 JSONL 的正常留白跳过。
    //
    // **它不防并发交错，别把两件事混起来。** `write_all` 在短写时会循环再写，故两个进程的
    // 逻辑记录理论上仍可能在多次底层 `write` 之间交错，拼出非法行。那是显式接受的风险
    // （见覆盖补齐轮计划的 KTD11）：全链路没有读—改—写，故不存在丢失更新；撕开一行需要
    // 一次短写，暴露面由**最大**的那个写入方决定（一次系统缓存清理的成功路径清单），
    // 而任何锁都挡不住那条大的。前置换行解决的是**失败写**留下的残尾，不是并发。
    let payload = format!("\n{}\n", serde_json::to_string(entry)?);

    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    // 仅用户可读写（R31）。覆盖补齐后账本会逐条列出用户手选删除的私有路径，而
    // `maccleaner history --json` 会把全部路径吐到标准输出；默认 umask 权限（通常 0644）
    // 让同机其他用户可读。`mode` 只作用于**创建**，不改已存在文件的权限——不擅自改用户已有文件。
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(payload.as_bytes())?;
    Ok(())
}

/// 成功清理后写账本（CLI `maccleaner clean/purge` 与 GUI 共享的旁路写入真源）。
///
/// **旁路观测语义**：账本是清理的旁路记录，不是清理的一部分。
/// - 无成功项 → 不写、返回 `None`（避免空记录污染账本）。
/// - 写失败 → 只 `log::warn!`、返回 `None`，**绝不** panic、绝不让清理主流程失败。
///
/// 成功写入才返回 `Some(run_id)`——只有此时才存在可确定性撤销/恢复的账本条目。
/// CLI 忽略返回值（`let _ = …`）；GUI 用它作回执一键撤销的精确命中锚点（见 `select_entry`）。
#[must_use]
pub fn record_run(
    command: HistoryCommand,
    items: &[&ScanItem],
    report: &CleanReport,
) -> Option<String> {
    record_run_at(command, items, report, &default_path())
}

/// `record_run` 的可注入落点版本：调用方给定账本路径。
///
/// 存在的唯一理由是**可测**——`record_run` 恒写 `~/.local/state`，任何验证「写进去的条目长什么样」
/// 的测试都会污染开发者自己的真实账本。旁路观测语义与 `record_run` 完全一致（无成功项不写、
/// 写失败只 warn），两者共用同一实现，故测这一个就等于测了那一个。
#[must_use]
pub fn record_run_at(
    command: HistoryCommand,
    items: &[&ScanItem],
    report: &CleanReport,
    path: &Path,
) -> Option<String> {
    if report.success_count == 0 {
        return None;
    }
    let entry = HistoryEntry::from_report(command, items, report);
    match record(&entry, path) {
        Ok(()) => Some(entry.run_id),
        Err(e) => {
            log::warn!("写入清理账本失败（已忽略，不影响清理结果）: {e:?}");
            None
        }
    }
}

/// 读回全部账本记录（按文件顺序，即时间先后）。
///
/// 单行解析失败**跳过并 warn**，不因一条坏行丢掉整本账本（前向兼容/半写入容错）。
/// 文件不存在返回空 Vec（首次使用的正常态，非错误）。
#[must_use]
pub fn load(path: &Path) -> Vec<HistoryEntry> {
    load_with_skipped(path).0
}

/// `load` 的带统计版本：同时返回被跳过的坏行数。
///
/// 存在的理由是**一致性**，不只是省一次读：调用方若自己再读一遍文件数行来推算跳过数，
/// 两次读发生在不同时刻，而账本是 CLI 以 `O_APPEND` 并发追加的文件——中间来一次
/// `maccleaner clean`，行数差就会凭空多出 1，界面于是对着一条完全合法的记录报
/// 「有 1 行无法解析」。同一份内存内容派生出的计数不可能与自己不一致。
///
/// 空行不计入跳过数（它们不是坏行，是 JSONL 的正常留白）。
#[must_use]
pub fn load_with_skipped(path: &Path) -> (Vec<HistoryEntry>, usize) {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("读取清理账本失败 {path:?}: {e:?}");
            }
            return (Vec::new(), 0);
        }
    };
    let mut entries = Vec::new();
    let mut skipped = 0usize;
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<HistoryEntry>(line) {
            Ok(entry) => entries.push(entry),
            Err(e) => {
                skipped += 1;
                log::warn!("跳过无法解析的账本行: {e}");
            }
        }
    }
    (entries, skipped)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 生成 run-id：纳秒时间戳（十六进制）+ 进程号。纯本地唯一，够防人机节奏下的碰撞。
fn gen_run_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{nanos:x}-{:x}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{CleanedItem, SafetyLevel, CATEGORY_ANALYZER_SELECTION, CATEGORY_APP_BUNDLE};
    use tempfile::tempdir;

    fn item(path: &str, size: u64, category: &str) -> ScanItem {
        ScanItem::new(PathBuf::from(path), size, SafetyLevel::Safe, category.to_string())
    }

    #[test]
    fn entry_roundtrips_through_json() {
        let entry = HistoryEntry {
            run_id: "abc-1".into(),
            timestamp: 1_700_000_000,
            command: HistoryCommand::Purge,
            freed: 1234,
            count: 2,
            categories: vec![CategoryStat { name: "node_modules".into(), size: 1234, count: 2 }],
            deleted_paths: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            restorable: vec![RestoreEntry {
                original: PathBuf::from("/a"),
                trashed_to: PathBuf::from("/Users/x/.Trash/a"),
                trashed_ino: 4242,
            }],
        };
        let line = serde_json::to_string(&entry).unwrap();
        // 命令类型序列化为小写字符串，便于外部消费。
        assert!(line.contains("\"command\":\"purge\""), "command 应为小写字符串: {line}");
        let back: HistoryEntry = serde_json::from_str(&line).unwrap();
        assert_eq!(entry, back, "序列化-反序列化应完全往返");
    }

    #[test]
    fn record_appends_one_line_per_call() {
        let dir = tempdir().unwrap();
        // 用嵌套子目录验证 record 会自动建父目录。
        let path = dir.path().join("state/maccleaner/history.jsonl");

        let e1 = HistoryEntry {
            run_id: "r1".into(),
            timestamp: 1,
            command: HistoryCommand::Clean,
            freed: 10,
            count: 1,
            categories: vec![],
            deleted_paths: vec![PathBuf::from("/x")],
            restorable: vec![],
        };
        let mut e2 = e1.clone();
        e2.run_id = "r2".into();
        e2.command = HistoryCommand::Purge;

        record(&e1, &path).unwrap();
        record(&e2, &path).unwrap();

        let loaded = load(&path);
        assert_eq!(loaded.len(), 2, "两次 record 应得两行（append 非覆盖）");
        assert_eq!(loaded[0].run_id, "r1", "顺序应保持写入先后");
        assert_eq!(loaded[1].command, HistoryCommand::Purge);
    }

    #[test]
    fn load_skips_malformed_lines() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let good = serde_json::to_string(&HistoryEntry {
            run_id: "ok".into(),
            timestamp: 5,
            command: HistoryCommand::Clean,
            freed: 1,
            count: 1,
            categories: vec![],
            deleted_paths: vec![],
            restorable: vec![],
        })
        .unwrap();
        // 中间夹一行坏 JSON + 一行空行，均应被跳过而非丢整本账本。
        std::fs::write(&path, format!("{good}\n这不是JSON\n\n{good}\n")).unwrap();

        let loaded = load(&path);
        assert_eq!(loaded.len(), 2, "坏行/空行应跳过，保留 2 条有效记录");

        // 带统计版本：同一份内容派生出的计数——坏行计 1，空行不计。
        let (entries, skipped) = load_with_skipped(&path);
        assert_eq!(entries.len(), 2, "两个版本的解析结果必须一致");
        assert_eq!(skipped, 1, "只有真正的坏行计入跳过数，空行是 JSONL 的正常留白");
    }

    #[test]
    fn load_with_skipped_reports_zero_for_clean_and_missing_ledger() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let good = serde_json::to_string(&HistoryEntry {
            run_id: "ok".into(),
            timestamp: 5,
            command: HistoryCommand::Clean,
            freed: 1,
            count: 1,
            categories: vec![],
            deleted_paths: vec![],
            restorable: vec![],
        })
        .unwrap();
        std::fs::write(&path, format!("{good}\n\n")).unwrap();

        let (entries, skipped) = load_with_skipped(&path);
        assert_eq!(entries.len(), 1);
        assert_eq!(skipped, 0, "无坏行不得虚报——否则界面会对着好账本报警");

        // 文件不存在是首次使用的正常态，不是「跳过了行」。
        let (empty, none_skipped) = load_with_skipped(&dir.path().join("nope.jsonl"));
        assert!(empty.is_empty());
        assert_eq!(none_skipped, 0);
    }

    #[test]
    fn load_missing_file_returns_empty() {
        let loaded = load(Path::new("/nonexistent/maccleaner/history.jsonl"));
        assert!(loaded.is_empty(), "文件不存在应返回空 Vec（首次使用的正常态）");
    }

    #[test]
    fn from_report_aggregates_only_successful_by_category() {
        // 三项：两成功（分属两分类）、一失败。账本只应计成功项，且按分类聚合。
        let a = item("/cache/a", 100, "系统缓存");
        let b = item("/cache/b", 50, "系统缓存");
        let c = item("/logs/c", 999, "日志");
        let items: Vec<&ScanItem> = vec![&a, &b, &c];

        let mut report = CleanReport::default();
        report.add(CleanedItem { path: a.path.clone(), size: 100, success: true, error: None, trashed_to: None, trashed_ino: None });
        report.add(CleanedItem { path: b.path.clone(), size: 50, success: true, error: None, trashed_to: None, trashed_ino: None });
        report.add(CleanedItem {
            path: c.path.clone(),
            size: 999,
            success: false,
            error: Some("权限不足".into()),
            trashed_to: None,
            trashed_ino: None,
        });

        let entry = HistoryEntry::from_report(HistoryCommand::Clean, &items, &report);

        assert_eq!(entry.command, HistoryCommand::Clean);
        assert_eq!(entry.freed, 150, "只计两个成功项的 size");
        assert_eq!(entry.count, 2);
        assert_eq!(entry.deleted_paths.len(), 2, "失败项不进 deleted_paths");
        assert!(!entry.deleted_paths.contains(&c.path), "失败的日志项不应出现");
        // 只有一个分类（系统缓存）有成功项；失败的"日志"分类不应出现。
        assert_eq!(entry.categories.len(), 1);
        assert_eq!(entry.categories[0].name, "系统缓存");
        assert_eq!(entry.categories[0].size, 150);
        assert_eq!(entry.categories[0].count, 2);
    }

    #[test]
    fn default_path_points_to_local_state() {
        let p = default_path();
        assert!(
            p.ends_with(".local/state/maccleaner/history.jsonl"),
            "默认路径应落在 ~/.local/state/maccleaner/history.jsonl，实际: {p:?}"
        );
    }

    #[test]
    fn from_report_builds_restorable_only_from_successful_captured_items() {
        // 四项：a 成功且路径+inode 齐全、b 成功但无落点、d 成功但有路径无 inode（不成对）、c 失败。
        // restorable 只应含 a（路径与 inode 必须成对）。
        let a = item("/cache/a", 100, "系统缓存");
        let b = item("/cache/b", 50, "系统缓存");
        let d = item("/cache/d", 20, "系统缓存");
        let c = item("/logs/c", 999, "日志");
        let items: Vec<&ScanItem> = vec![&a, &b, &d, &c];

        let mut report = CleanReport::default();
        report.add(CleanedItem {
            path: a.path.clone(),
            size: 100,
            success: true,
            error: None,
            trashed_to: Some(PathBuf::from("/Users/x/.Trash/a")),
            trashed_ino: Some(4242),
        });
        report.add(CleanedItem {
            path: b.path.clone(),
            size: 50,
            success: true,
            error: None,
            trashed_to: None,
            trashed_ino: None,
        });
        report.add(CleanedItem {
            path: d.path.clone(),
            size: 20,
            success: true,
            error: None,
            trashed_to: Some(PathBuf::from("/Users/x/.Trash/d")),
            trashed_ino: None, // 路径有但 inode 缺 → 不成对，不计入
        });
        report.add(CleanedItem {
            path: c.path.clone(),
            size: 999,
            success: false,
            error: Some("权限不足".into()),
            trashed_to: Some(PathBuf::from("/Users/x/.Trash/c")),
            trashed_ino: Some(9), // 失败项即便有落点也不应计入
        });

        let entry = HistoryEntry::from_report(HistoryCommand::Clean, &items, &report);

        assert_eq!(entry.restorable.len(), 1, "只含成功且路径+inode 成对的项");
        assert_eq!(entry.restorable[0].original, a.path);
        assert_eq!(entry.restorable[0].trashed_to, PathBuf::from("/Users/x/.Trash/a"));
        assert_eq!(entry.restorable[0].trashed_ino, 4242);
        // deleted_paths 仍按原语义含全部成功项（a、b、d），与 restorable 解耦。
        assert_eq!(entry.deleted_paths.len(), 3);
    }

    // --- HistoryCommand::Orphans（U1）：修正孤儿清理今天在 CLI 里被错标为 clean ---

    #[test]
    fn orphans_command_roundtrips_as_lowercase_string() {
        let entry = HistoryEntry {
            run_id: "orph-1".into(),
            timestamp: 7,
            command: HistoryCommand::Orphans,
            freed: 8,
            count: 1,
            categories: vec![],
            deleted_paths: vec![PathBuf::from("/o/x")],
            restorable: vec![],
        };
        let line = serde_json::to_string(&entry).unwrap();
        assert!(
            line.contains("\"command\":\"orphans\""),
            "孤儿清理应序列化为 \"orphans\": {line}"
        );
        let back: HistoryEntry = serde_json::from_str(&line).unwrap();
        assert_eq!(entry, back, "序列化-反序列化应完全往返");
    }

    #[test]
    fn label_covers_every_command_variant() {
        assert_eq!(HistoryCommand::Clean.label(), "clean");
        assert_eq!(HistoryCommand::Purge.label(), "purge");
        assert_eq!(HistoryCommand::Orphans.label(), "orphans");
    }

    #[test]
    fn old_clean_and_purge_lines_still_load_after_adding_orphans() {
        // 向后兼容：加变体不得影响已写入的旧行（含 #24 那批无 restorable 字段的）。
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let old_clean = r#"{"run_id":"c-1","timestamp":1,"command":"clean","freed":1,"count":1,"categories":[],"deleted_paths":["/a"]}"#;
        let old_purge = r#"{"run_id":"p-1","timestamp":2,"command":"purge","freed":2,"count":1,"categories":[],"deleted_paths":["/b"]}"#;
        std::fs::write(&path, format!("{old_clean}\n{old_purge}\n")).unwrap();

        let loaded = load(&path);
        assert_eq!(loaded.len(), 2, "旧的 clean/purge 行应照常加载");
        assert_eq!(loaded[0].command, HistoryCommand::Clean);
        assert_eq!(loaded[1].command, HistoryCommand::Purge);
        assert!(loaded[0].restorable.is_empty());
    }

    #[test]
    fn record_run_at_writes_the_given_command_type() {
        // record_run_at 的存在理由：验证「写进账本的条目类型是调用方给的那个」而不污染真实账本。
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let it = item("/o/com.foo.app", 100, "孤儿残留");
        let mut report = CleanReport::default();
        report.add(CleanedItem {
            path: it.path.clone(),
            size: 100,
            success: true,
            error: None,
            trashed_to: None,
            trashed_ino: None,
        });

        let run_id = record_run_at(HistoryCommand::Orphans, &[&it], &report, &path);
        assert!(run_id.is_some(), "有成功项应写入并回传 run_id");

        let loaded = load(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].command,
            HistoryCommand::Orphans,
            "孤儿清理必须记为 Orphans——记成 Clean 就是 CLI 今天在展示的那个谎"
        );
    }

    #[test]
    fn record_run_at_writes_nothing_when_no_item_succeeded() {
        // 旁路观测语义：无成功项不写、不报错（与 record_run 同一实现）。
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let it = item("/o/x", 10, "孤儿残留");
        let mut report = CleanReport::default();
        report.add(CleanedItem {
            path: it.path.clone(),
            size: 10,
            success: false,
            error: Some("权限不足".into()),
            trashed_to: None,
            trashed_ino: None,
        });

        assert!(record_run_at(HistoryCommand::Orphans, &[&it], &report, &path).is_none());
        assert!(!path.exists(), "无成功项不应建出账本文件");
    }

    #[test]
    fn load_old_entry_without_restorable_field_defaults_empty() {        // 保护 #24 已写入的历史账本：不含 restorable 字段的旧行必须能加载，restorable 为空。
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let old_line = r#"{"run_id":"old-1","timestamp":100,"command":"clean","freed":42,"count":1,"categories":[],"deleted_paths":["/old/x"]}"#;
        std::fs::write(&path, format!("{old_line}\n")).unwrap();

        let loaded = load(&path);
        assert_eq!(loaded.len(), 1, "旧行应正常加载");
        assert_eq!(loaded[0].run_id, "old-1");
        assert_eq!(loaded[0].freed, 42);
        assert!(loaded[0].restorable.is_empty(), "缺失 restorable 字段应默认空 Vec");
        assert_eq!(loaded[0].deleted_paths, vec![PathBuf::from("/old/x")]);
    }

    // --- select_entry：CLI maccleaner undo 与 GUI 撤销共享的选取真源（从 cli/undo.rs 上提）---

    fn sel_entry(run_id: &str, restorable: Vec<&str>) -> HistoryEntry {
        HistoryEntry {
            run_id: run_id.into(),
            timestamp: 1,
            command: HistoryCommand::Clean,
            freed: 0,
            count: restorable.len(),
            categories: vec![],
            deleted_paths: vec![],
            restorable: restorable
                .into_iter()
                .map(|p| RestoreEntry {
                    original: PathBuf::from(p),
                    trashed_to: PathBuf::from(format!("/T/{p}")),
                    trashed_ino: 1,
                })
                .collect(),
        }
    }

    #[test]
    fn select_none_picks_latest_with_mapping() {
        // 最后一条有映射 → 选它。
        let entries = vec![sel_entry("r1", vec!["/a"]), sel_entry("r2", vec!["/b"])];
        assert_eq!(select_entry(&entries, None).unwrap().run_id, "r2");
    }

    #[test]
    fn select_none_skips_trailing_entries_without_mapping() {
        // 最后一条无映射（旧记录），更早一条有 → 选更早那条有映射的。
        let entries = vec![sel_entry("r1", vec!["/a"]), sel_entry("r2", vec![])];
        assert_eq!(select_entry(&entries, None).unwrap().run_id, "r1");
    }

    #[test]
    fn select_none_returns_none_when_no_mapping_anywhere() {
        let entries = vec![sel_entry("r1", vec![]), sel_entry("r2", vec![])];
        assert!(select_entry(&entries, None).is_none());
    }

    #[test]
    fn select_by_run_id_hits_exact() {
        let entries = vec![sel_entry("r1", vec!["/a"]), sel_entry("r2", vec!["/b"])];
        assert_eq!(select_entry(&entries, Some("r1")).unwrap().run_id, "r1");
    }

    #[test]
    fn select_by_run_id_missing_returns_none() {
        let entries = vec![sel_entry("r1", vec!["/a"])];
        assert!(select_entry(&entries, Some("nope")).is_none());
    }

    #[test]
    fn select_empty_ledger_returns_none() {
        let entries: Vec<HistoryEntry> = vec![];
        assert!(select_entry(&entries, None).is_none());
        assert!(select_entry(&entries, Some("r1")).is_none());
    }

    #[test]
    fn select_by_run_id_ignores_newer_unrelated_entry() {
        // 共享账本竞态：给定旧 run_id，即便存在更新的、不同 run_id 的含落点条目，也只命中旧条目。
        let entries = vec![sel_entry("old", vec!["/a"]), sel_entry("newer", vec!["/b"])];
        let hit = select_entry(&entries, Some("old")).unwrap();
        assert_eq!(hit.run_id, "old");
        assert_eq!(hit.restorable[0].original, PathBuf::from("/a"));
    }

    // ---- U1：命令类型扩展（覆盖补齐轮）----

    /// 五个变体的标签互不相同，且与 serde 的小写序列化串一致。
    ///
    /// 标签与序列化串是**两套独立机制**（`label()` 手写 match、serde 用 `rename_all`），
    /// 只测其中一套会漏掉两者漂移——而账本类型列渲染用 `label()`、磁盘格式用 serde。
    #[test]
    fn all_command_labels_are_distinct_and_match_serialization() {
        let mut seen = std::collections::HashSet::new();
        for cmd in HistoryCommand::ALL {
            assert!(seen.insert(cmd.label()), "标签重复: {}", cmd.label());
            let json = serde_json::to_string(&cmd).unwrap();
            assert_eq!(
                json,
                format!("\"{}\"", cmd.label()),
                "序列化串必须与 label() 一致，否则类型列与磁盘格式会各自漂移"
            );
        }
        assert_eq!(seen.len(), 5, "ALL 必须覆盖全部变体");
    }

    /// 类型列宽度取最长标签，且标签全为 ASCII（用 `len()` 当显示宽度的前提）。
    ///
    /// 引入非 ASCII 标签会让 `command_label_width` 的 `len()` 不再等于显示宽度，
    /// 界面对齐随即歪掉——这条先红，提醒改成按显示宽度计算。
    #[test]
    fn command_labels_are_ascii_and_width_covers_the_longest() {
        for cmd in HistoryCommand::ALL {
            assert!(
                cmd.label().is_ascii(),
                "命令标签是磁盘格式里的类型值，不该本地化: {}",
                cmd.label()
            );
        }
        let longest = HistoryCommand::ALL
            .iter()
            .map(|c| c.label().len())
            .max()
            .unwrap();
        assert_eq!(command_label_width(), longest);
        assert!(
            command_label_width() >= "uninstall".len(),
            "宽度必须容纳最长的那个标签，否则界面会把它截断"
        );
    }

    /// 新增的两个类型能写进账本并原样读回。
    #[test]
    fn new_command_types_roundtrip_through_the_ledger() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        for cmd in [HistoryCommand::Uninstall, HistoryCommand::Analyze] {
            let it = item("/x", 1, "分类");
            let mut report = CleanReport::default();
            report.add(CleanedItem {
                path: it.path.clone(),
                size: 1,
                success: true,
                error: None,
                trashed_to: None,
                trashed_ino: None,
            });
            let entry = HistoryEntry::from_report(cmd, &[&it], &report);
            record(&entry, &path).unwrap();
        }
        let loaded = load(&path);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].command, HistoryCommand::Uninstall);
        assert_eq!(loaded[1].command, HistoryCommand::Analyze);
    }

    /// 未知命令类型的行被计入跳过数，且**不影响**同文件里合法行的加载与聚合。
    ///
    /// 这是 KTD8 接受「旧二进制读新类型行」代价的前提：坏行只丢自己那一条。
    #[test]
    fn unknown_command_line_is_skipped_without_harming_valid_lines() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let it = item("/x", 42, "分类");
        let mut report = CleanReport::default();
        report.add(CleanedItem {
            path: it.path.clone(),
            size: 42,
            success: true,
            error: None,
            trashed_to: None,
            trashed_ino: None,
        });
        let good = HistoryEntry::from_report(HistoryCommand::Clean, &[&it], &report);
        record(&good, &path).unwrap();
        // 模拟旧二进制视角：一个它不认识的类型值。
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"run_id\":\"z\",\"timestamp\":1,\"command\":\"teleport\",\"freed\":9,\"count\":1,\"categories\":[],\"deleted_paths\":[]}\n")
            .unwrap();

        let (entries, skipped) = load_with_skipped(&path);
        assert_eq!(skipped, 1, "未知类型行计入跳过数");
        assert_eq!(entries.len(), 1, "合法行照常加载");
        assert_eq!(entries[0].freed, 42, "合法行的聚合数值不受坏行影响");
    }

    /// 上一次写入留下的无换行残尾，不与下一条记录拼成一行（R33）。
    ///
    /// 触发场景是磁盘写满或 I/O 错误中途失败——而这是个磁盘清理工具，用户恰恰在盘满时运行它。
    /// 没有前置换行时，这条测试里的新记录会与残尾拼接成非法 JSON，**两条一起丢**。
    #[test]
    fn truncated_tail_does_not_swallow_the_next_record() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        // 一段没有结尾换行的残缺前缀，模拟中途失败的写入。
        std::fs::write(&path, b"{\"run_id\":\"partial\",\"timestamp\":1,\"comm").unwrap();

        let it = item("/x", 7, "分类");
        let mut report = CleanReport::default();
        report.add(CleanedItem {
            path: it.path.clone(),
            size: 7,
            success: true,
            error: None,
            trashed_to: None,
            trashed_ino: None,
        });
        let entry = HistoryEntry::from_report(HistoryCommand::Analyze, &[&it], &report);
        record(&entry, &path).unwrap();

        let (entries, skipped) = load_with_skipped(&path);
        assert_eq!(entries.len(), 1, "新记录必须完整可读，不被残尾吞掉");
        assert_eq!(entries[0].freed, 7);
        assert_eq!(skipped, 1, "残尾自己仍是一条坏行——代价上限就是它这一行");
    }

    /// 首次写入创建的账本文件只对属主可读写（R31）。
    ///
    /// 覆盖补齐后账本会逐条列出用户手选删除的私有路径，而 `history --json` 会把它们
    /// 全部吐到标准输出；默认 umask 权限（通常 0644）让同机其他用户可读。
    #[cfg(unix)]
    #[test]
    fn newly_created_ledger_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let path = dir.path().join("history.jsonl");
        let it = item("/x", 1, "分类");
        let mut report = CleanReport::default();
        report.add(CleanedItem {
            path: it.path.clone(),
            size: 1,
            success: true,
            error: None,
            trashed_to: None,
            trashed_ino: None,
        });
        record(&HistoryEntry::from_report(HistoryCommand::Clean, &[&it], &report), &path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "账本含用户私有路径，不得对同机其他用户可读");
    }

    // ---- U2：分类常量与守恒（覆盖补齐轮）----

    /// 分析器标签陈述来源而非性质，故不能是那些断言性质的兜底词。
    #[test]
    fn analyzer_category_states_provenance_not_nature() {
        assert!(!CATEGORY_ANALYZER_SELECTION.is_empty());
        for banned in ["其他", "未知", "杂项"] {
            assert!(
                !CATEGORY_ANALYZER_SELECTION.contains(banned),
                "分析器标签必须陈述来源（这批路径从哪来），不能用断言性质的兜底词「{banned}」"
            );
        }
        assert_ne!(
            CATEGORY_ANALYZER_SELECTION, CATEGORY_UNCATEGORIZED,
            "分析器来源与空分类兜底是两件事：前者知道来源，后者什么都不知道"
        );
    }

    /// 空分类项归入中立兜底名，既不产出空名统计、也不被丢弃，且守恒仍成立。
    ///
    /// 丢弃它会让 `freed`（来自清理报告的权威总量）大于各分类之和——账本自己的
    /// 文档不变量随即失效，而两面 History 同时显示这两个数。
    #[test]
    fn empty_category_becomes_neutral_bucket_and_keeps_totals_balanced() {
        let named = item("/cache/a", 100, "系统缓存");
        let blank = item("/somewhere/b", 400, "");
        let items: Vec<&ScanItem> = vec![&named, &blank];

        let mut report = CleanReport::default();
        for it in [&named, &blank] {
            report.add(CleanedItem {
                path: it.path.clone(),
                size: it.size,
                success: true,
                error: None,
                trashed_to: None,
                trashed_ino: None,
            });
        }

        let entry = HistoryEntry::from_report(HistoryCommand::Analyze, &items, &report);

        assert!(
            entry.categories.iter().all(|c| !c.name.is_empty()),
            "不得产出空名分类统计——界面会渲染成一个前导空格加裸体积的行"
        );
        let bucket = entry
            .categories
            .iter()
            .find(|c| c.name == CATEGORY_UNCATEGORIZED)
            .expect("空分类项必须落进中立兜底桶，而不是被丢掉");
        assert_eq!(bucket.size, 400);
        assert_eq!(bucket.count, 1);
        assert!(
            entry.categories.iter().all(|c| c.name != CATEGORY_ANALYZER_SELECTION),
            "空分类不得被就近归入分析器来源——那是替调用方猜来源"
        );

        let sum: u64 = entry.categories.iter().map(|c| c.size).sum();
        let n: usize = entry.categories.iter().map(|c| c.count).sum();
        assert_eq!(entry.freed, sum, "总释放量必须等于各分类之和");
        assert_eq!(entry.count, n, "成功项数必须等于各分类项数之和");
    }

    /// 只把部分项交给记账时，守恒断言会失败——这正是它存在的理由。
    ///
    /// 卸载路径存在按预选筛选的中间步骤，把未筛的项集传给记账（或反之）就会落进这里。
    #[test]
    fn totals_diverge_when_recorded_items_are_not_the_deleted_set() {
        let a = item("/cache/a", 100, "系统缓存");
        let b = item("/cache/b", 50, "系统缓存");
        let mut report = CleanReport::default();
        for it in [&a, &b] {
            report.add(CleanedItem {
                path: it.path.clone(),
                size: it.size,
                success: true,
                error: None,
                trashed_to: None,
                trashed_ino: None,
            });
        }

        // 故意只把 a 交给记账，b 却在报告里成功了。
        let entry = HistoryEntry::from_report(HistoryCommand::Uninstall, &[&a], &report);

        let sum: u64 = entry.categories.iter().map(|c| c.size).sum();
        assert_eq!(entry.freed, 150, "freed 来自清理报告的权威总量");
        assert_ne!(
            entry.freed, sum,
            "项集不一致时守恒必然破——各面的记账调用点要传与删除同一批项"
        );
    }

    /// 卸载部分成功：本体删失败、残留删成功时，本体分类**缺席**就是「本体没被删掉」的可读证据。
    ///
    /// 这条存在的理由是 History 行刻意不含任何路径，各行全靠分类构成承载「这次删了什么」。
    /// 没有这个锚点，一条 `uninstall · 释放 100 MB · 3 项` 会被读成「这个应用被卸载了」，
    /// 而放回它只会放回残留——用户对磁盘现状形成错误信念。故本体分类必须三面同名（R9），
    /// 读取侧才能用一个锚点判断。
    #[test]
    fn failed_bundle_leaves_its_category_absent_from_the_entry() {
        let bundle = item("/Applications/Foo.app", 900, CATEGORY_APP_BUNDLE);
        let cache = item("/Users/x/Library/Caches/foo", 100, "应用残留 (Caches)");
        let items: Vec<&ScanItem> = vec![&bundle, &cache];

        let mut report = CleanReport::default();
        // 本体被占用删失败（用户正在运行它 / 权限不足）。
        report.add(CleanedItem {
            path: bundle.path.clone(),
            size: 900,
            success: false,
            error: Some("资源被占用".into()),
            trashed_to: None,
            trashed_ino: None,
        });
        report.add(CleanedItem {
            path: cache.path.clone(),
            size: 100,
            success: true,
            error: None,
            trashed_to: None,
            trashed_ino: None,
        });

        let entry = HistoryEntry::from_report(HistoryCommand::Uninstall, &items, &report);

        assert!(
            entry.categories.iter().all(|c| c.name != CATEGORY_APP_BUNDLE),
            "本体删除失败时它的分类必须缺席，否则界面会把这行读成「应用已卸载」"
        );
        assert!(
            !entry.deleted_paths.contains(&bundle.path),
            "失败的本体不进成功路径列表"
        );
        assert_eq!(entry.count, 1, "只有残留成功");

        // 反向：本体也成功时分类必须在场，否则上面那条断言会退化成「永远为真」。
        let mut ok = CleanReport::default();
        for it in [&bundle, &cache] {
            ok.add(CleanedItem {
                path: it.path.clone(),
                size: it.size,
                success: true,
                error: None,
                trashed_to: None,
                trashed_ino: None,
            });
        }
        let ok_entry = HistoryEntry::from_report(HistoryCommand::Uninstall, &items, &ok);
        assert!(
            ok_entry.categories.iter().any(|c| c.name == CATEGORY_APP_BUNDLE),
            "本体成功时分类必须在场——否则缺席就不再是可读的证据"
        );
    }
}
