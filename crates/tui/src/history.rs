//! TUI 侧的清理历史投影与核心适配（U1）。
//!
//! 三个纯函数服务 History 页：读账本摘要、按 `run_id` 只读探测、按同一 `run_id` 真实放回。
//! 全部接受**注入的账本路径**，故测试只对 tempdir 操作，绝不碰开发者自己的真实账本
//! （`~/.local/state/maccleaner/history.jsonl`）。
//!
//! **为什么 TUI 也要投影，而不是把 `HistoryEntry` 直接塞进 `App`**：
//! `HistoryEntry` 携带 `deleted_paths` 与 `restorable` 两份完整路径清单，而 clean 是**文件级**
//! 归类（`scan_with_rules` 按最长前缀把文件归入规则），一次系统缓存清理上万条路径是常态；
//! `RestoreOutcome` 的逐项 `original` + `trashed_to` 同理。History 页的列表一个字段都用不到
//! 这些路径。TUI 的约束比 GUI 更硬两条：
//! - 摘要驻留在**单线程 `App`** 里，且撤销后要按 KTD6 整份重载——把整本路径清单搬进内存
//!   再丢掉，每次刷新都要重做一遍；
//! - 后台任务经 channel 回传，值必须 `Send` 且逐次克隆过去。
//!
//! 故这里只回摘要与五类计数；撤销时由 `undo_run_at` 自己从账本读完整映射——**路径从不进 `App`**。
//!
//! **探测与执行共用 core 判定**（KTD5）：`restore(.., true)` 负责探测、`restore(.., false)`
//! 负责执行，且两者的计数还共用同一个 `project_report`。这不是为了省代码——U4 要呈现
//! 「探测说 N 项可放回、执行只恢复了 M 项」的落差，若两侧各有一套计数实现，那个落差数字
//! 本身就不可信了。TUI 自己**不写 `exists()` 判定**，也不把 `RestoreStatus` 压成一个会说
//! 具体物理断言的兜底档（那等于换个方式撒同一个谎，见 `restore.rs` 的状态文档）。

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use crossbeam_channel::Sender;
use mc_core::history::{self, HistoryEntry};
use mc_core::restore::{self, RestoreReport, RestoreStatus};

use crate::app::{App, AppState, HistoryView, ProbeState, UndoOutcome};

/// 列表条数上限。与 GUI 历史面前端的 `LIMIT`
/// （`crates/gui/frontend/src/routes/History.svelte:36`）同值。
///
/// 注意这是**第二处独立声明**：该常量今天住在 GUI 前端而非后端（后端 `list_from_ledger`
/// 只收 `limit` 参数），故没有可复用的单一真源。本轮不为此上提共享常量；两处若将来分歧，
/// 以 GUI 为准（A2）。
pub(crate) const DEFAULT_LIMIT: usize = 100;

/// 失败样例条数上限。超出即置 `sample_truncated`，由界面显式披露，杜绝静默截断。
const FAILURE_SAMPLE_LIMIT: usize = 20;

/// 账本覆盖范围声明（R12/R13）。
///
/// 覆盖补齐后五类命令全都记账，故这句话不再列举缺口，而是陈述**两件可证实的事**：
/// 记录了哪五类，以及记录**不等于**能放回。
///
/// 后半句是本轮唯一剩下的真实边界，不能省，而且**三类要各自说准**：`from_report` 只在废纸篓
/// 落点与 inode 成对捕获时才产生放回映射，故 ① 捕获到落点 → 可自动放回；② 移废纸篓但落点未能
/// 捕获（`cleaner::pick_new_trash_entry` 在差集歧义时诚实返回 `None`）→ 东西仍在废纸篓，需手动
/// 放回；③ 永久删除（`--permanent`）→ **不可恢复**。
///
/// ②③ 并档写成「都只能在废纸篓里手动处理」是一句谎：永久删除的项根本不在废纸篓。这个错误
/// 第一版就犯了，被 GUI 那条「界面任何位置不暗示永久删除可撤销」的 e2e 断言抓住——它当时用的
/// 判据是「压根不出现『永久删除』这个词」，在需要说出这一类之后已升级为语义约束（出现即须
/// 与「不可恢复」同句、不得与「可放回」同句）。
///
/// 正向断言压在 `HistoryCommand::ALL` 上而不是复述关键词列表：复述判据的护栏会与判据各自
/// 漂移，引用同一判据的护栏不会（新增变体而忘了改文案时，护栏自己会红）。
pub(crate) const LEDGER_COVERAGE_NOTE: &str =
    "账本记录五类清理：clean、purge、uninstall、orphans、analyze。记录不等于能放回——捕获到废纸篓落点的项可自动放回，落点未能捕获的项仍在废纸篓、需手动放回，永久删除的项不可恢复。";

/// 覆盖范围的补充说明，只在空态展示（那里有版面）。
///
/// 三件主声明装不下、但不说就会被证伪的事：
/// - **卸载的语义按面不同**：命令行与桌面端解析残留（本体 + 残留，每次一个应用），终端界面
///   只列已安装应用并删本体（可一次多个）。同一个 `uninstall` 类型在三面表示不同的东西。
/// - **`analyze` 类型来自界面里的删除手势**，不是 `maccleaner analyze` 子命令——后者只分析、
///   从不删除，永远不会产生这个类型的记录。类型值读起来像子命令，故必须说清。
/// - **账本记录被删路径，且用户可以整份删除它**。产品不提供改写或选择性删除记录的路径
///   （那会让账本从观测变成第二权威），所以「整份删除」是唯一的补救手段，不能只存在于注释里。
///
/// 另加一条边界：放回**不通知**其他界面。同一进程内今天靠「进入历史视图会替换掉整个界面状态」
/// 兜住，但那是状态机的实现而非承诺；跨进程（另一个终端里的 `maccleaner undo`）完全没有防护。
pub(crate) const LEDGER_SCOPE_DETAIL: &str =
    "卸载在命令行与桌面端含应用本体与残留，在终端界面只含本体；analyze 来自终端界面与桌面端分析器里的删除手势，maccleaner analyze 子命令本身从不删除。账本记录被删路径，可整份删除该文件。放回不通知其他界面，它们的列表在下次扫描前可能与磁盘不一致。";

/// 一次清理在历史列表里的摘要。**不含任何路径清单**——那是本模块存在的主要理由。
///
/// 字段与 `HistoryEntry` 同名同义，唯独 `restorable_total` 是派生的：账本记了多少条落点映射。
/// 它只说明**清理当时**捕获到了落点，**不说明此刻还能放回**（那要 `probe_run_at` 探测）；
/// 但 `== 0` 是个无需探测即可断言的事实——没有映射就一定无法自动放回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistorySummary {
    pub run_id: String,
    pub timestamp: u64,
    /// 命令类型的展示串（`"clean"` / `"purge"` / `"orphans"`），取 `HistoryCommand::label()`。
    /// 存字符串而非枚举：渲染层只用于展示，且 core 新增变体时这里不必跟着改。
    pub command: String,
    pub freed: u64,
    pub count: usize,
    pub categories: Vec<CategorySummary>,
    pub restorable_total: usize,
}

/// 分类小结（`mc_core::history::CategoryStat` 的投影，字段相同）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CategorySummary {
    pub name: String,
    pub size: u64,
    pub count: usize,
}

/// 一次账本加载的结果快照。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HistoryListing {
    /// 取到的最新 `limit` 条，**按账本顺序（时间正序）存储**。
    ///
    /// 刻意不在这里倒序（KTD3）：显示顺序由渲染层的索引置换表达，故「最新在前」是一层
    /// 可丢弃的展示决定，而不是被提升成存储不变量的东西。截断本身仍须先按时间取最新那批
    /// ——否则上限会砍掉用户最可能要撤销的那几条。
    pub entries: Vec<HistorySummary>,
    /// **未截断**的真实条数。`total_matched > entries.len()` 即被截断，界面必须显式披露（R3）。
    pub total_matched: usize,
    /// 本次加载跳过的无法解析行数，由 `load_with_skipped` 与解析**同源**派生。
    /// 描述整本账本，不受 `limit` 截断影响。
    pub skipped_lines: usize,
    /// 账本文件路径，供界面标注数据来源（CLI `maccleaner history` 已有此先例）。
    pub ledger_path: String,
}

impl HistoryListing {
    /// 结果是否被 `limit` 截断（界面据此披露真实总数）。
    pub(crate) fn truncated(&self) -> bool {
        self.total_matched > self.entries.len()
    }
}

/// 一次恢复判定（探测或执行）的**投影**结果：五类物理状态计数 + 有上限的失败样例。
///
/// 故意不含逐项完整路径。五类计数与 `RestoreStatus` 的五个变体一一对应，不合并、不兜底——
/// 合并会让界面只能说出保守但无信息的话，而错用某一档等于对用户撒谎（R7）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RestoreCounts {
    /// 可放回（探测）/ 已放回（执行）的项数。
    pub restored: usize,
    /// 已被证明回到原处的项数（inode 身份比对，见 `RestoreStatus::AlreadyAtOriginal`）。
    pub already_at_original: usize,
    /// 原址被占、绝不覆盖的项数。
    pub skipped_target_occupied: usize,
    /// 落点已不在废纸篓且无法证明已放回的项数（确已消失）。
    pub skipped_trash_missing: usize,
    /// 判定阶段即报失败的项数。
    pub failed: usize,
    /// 本次判定的总项数（== 五类计数之和 == 该条 `restorable` 的长度）。
    pub total: usize,
    /// 失败项样例（最多 `FAILURE_SAMPLE_LIMIT` 条），供界面给出可诊断的原因。
    pub failure_sample: Vec<RestoreFailure>,
    /// 失败项超过样例上限即置位，由界面显式披露"仅列出前 N 条"。
    pub sample_truncated: bool,
}

/// 判定中失败的一项。只回原址：落点路径对用户无诊断价值，且它是路径体积的另一半。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestoreFailure {
    pub original: String,
    pub reason: String,
}

/// 一次真实撤销的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UndoReport {
    /// 与探测**同一把尺子**量出的五类计数（共用 `project_report`），故 U4 的探测—执行落差
    /// 是在比较同一种计数，而非两套实现。
    pub counts: RestoreCounts,
    /// 账本里没有这条 `run_id`，或命中的条目没有任何落点映射——**根本没有执行 restore**。
    ///
    /// 与「执行了但每一项都被跳过」物理上不同：前者是无事可做（该次清理当初就没捕获落点，
    /// 或账本行已不在），后者是有事可做但都没做成。界面必须分开说，空报告不许冒充成功或
    /// 失败（R8）。
    pub no_mapping: bool,
}

/// 读账本并投影成有上限的摘要快照。**不做任何文件系统探测**——打开 History 页的成本
/// 因此与落点状态无关，只与账本长度成正比（探测归 `probe_run_at`，按需逐行进行）。
pub(crate) fn load_summaries_at(ledger_path: &Path, limit: usize) -> HistoryListing {
    // 一次读、一次解析，跳过数由**同一份内存内容**派生。绝不能读两遍再数行相减：
    // 账本是三面以 `O_APPEND` 并发追加的文件，两次读之间来一次 `maccleaner clean`，
    // 行数差就凭空多出 1，界面于是对着一条完全合法的记录报「有 1 行无法解析」
    // （GUI 侧的评审发现，见 `gui/src/commands/history.rs`）。
    let (entries, skipped_lines) = history::load_with_skipped(ledger_path);
    let total_matched = entries.len();

    // 截断必须取**最新**那批（`rev().take(limit)`），否则上限会砍掉用户最可能要撤销的记录；
    // 但存储顺序仍按账本顺序（时间正序）——`rev()` 一次拿到最新 N 条后再 `rev()` 回正序，
    // 把"最新在前"留给渲染层的置换去表达（KTD3）。
    let mut newest_first: Vec<HistorySummary> =
        entries.iter().rev().take(limit).map(summarize).collect();
    newest_first.reverse();

    HistoryListing {
        entries: newest_first,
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

/// 按 `run_id` 精确命中账本条目，只读探测其此刻的可放回状态。
///
/// **必须传 `Some(run_id)`**：`select_entry(.., None)` 取"全局最近含落点条目"，那是 CLI
/// 无参 `undo` 的专用默认；账本是三面共享文件，History 页任何一行用 `None` 都会被并发的
/// 终端清理劫持成另一次 run（见 `history::select_entry` 的文档）。
///
/// 未命中 / 无落点映射 → 全零计数（不报错）：界面据此显示"无确定性落点记录"。
pub(crate) fn probe_run_at(ledger_path: &Path, run_id: &str) -> RestoreCounts {
    let entries = history::load(ledger_path);
    let Some(entry) = history::select_entry(&entries, Some(run_id)) else {
        return RestoreCounts::default();
    };
    if entry.restorable.is_empty() {
        return RestoreCounts::default();
    }
    project_report(&restore::restore(&entry.restorable, true))
}

/// 按 `run_id` 精确命中账本条目并**真实放回**（非 dry-run）。
///
/// 重新读账本而不吃 `App` 里的摘要：摘要不含落点映射（那正是本模块的边界），且从探测到
/// 用户按下撤销之间账本可能已被并发追加。命中判据与 `probe_run_at` 逐字相同，故"探测的
/// 是这一条、撤销的也是这一条"不依赖两处保持一致。
///
/// 单项失败由 core 优雅降级（`restore` 永不返回 `Err`），故本函数也不返回 `Err`。
pub(crate) fn undo_run_at(ledger_path: &Path, run_id: &str) -> UndoReport {
    let entries = history::load(ledger_path);
    let Some(entry) = history::select_entry(&entries, Some(run_id)) else {
        return UndoReport { counts: RestoreCounts::default(), no_mapping: true };
    };
    if entry.restorable.is_empty() {
        return UndoReport { counts: RestoreCounts::default(), no_mapping: true };
    }
    UndoReport {
        counts: project_report(&restore::restore(&entry.restorable, false)),
        no_mapping: false,
    }
}

/// 把 `RestoreReport` 投影成五类计数 + 有上限的失败样例。探测与执行共用它（KTD5）。
///
/// 拆成纯函数是为了**可测**：`restore(dry_run=true)` 在建父目录之前就早退了
/// （`restore.rs` 的 `if dry_run`），故今天的探测**不可能**产出 `Failed`——于是"失败样例
/// 有上限"这条护栏若只经 `probe_run_at` 施压，就是在断言 `0 <= 20`，恒真、绿着骗人。
/// 直接喂一份合成报告才能真正压到截断分支上（GUI 侧同一取舍）。
///
/// 那为什么还要处理 `Failed`？① 真实撤销走 `dry_run=false`，跨卷 rename 与重建父目录
/// 失败都会产出它；② 它是 `RestoreStatus` 的合法变体，而这里是唯一归类点。若将来 dry-run
/// 增加了失败判定，上限必须已经在位——路径体积从失败样例这个字段漏出去，与原样返回
/// `RestoreReport` 是同一个洞。
fn project_report(report: &RestoreReport) -> RestoreCounts {
    let mut counts = RestoreCounts {
        total: report.outcomes.len(),
        ..RestoreCounts::default()
    };
    for o in &report.outcomes {
        match o.status {
            RestoreStatus::Restored => counts.restored += 1,
            RestoreStatus::AlreadyAtOriginal => counts.already_at_original += 1,
            RestoreStatus::SkippedTargetOccupied => counts.skipped_target_occupied += 1,
            RestoreStatus::SkippedTrashMissing => counts.skipped_trash_missing += 1,
            RestoreStatus::Failed => {
                counts.failed += 1;
                if counts.failure_sample.len() < FAILURE_SAMPLE_LIMIT {
                    counts.failure_sample.push(RestoreFailure {
                        original: o.original.display().to_string(),
                        reason: o.error.clone().unwrap_or_else(|| "未知错误".to_string()),
                    });
                } else {
                    counts.sample_truncated = true;
                }
            }
        }
    }
    counts
}

/// 把"多少秒以前"换算成克制的中文相对时间。
///
/// 纯算术，不引时区/日历依赖（见 `history::HistoryEntry::timestamp` 的取舍说明）。
/// 分档与 CLI `maccleaner history` 一致，但那份是私有 fn，无法复用；语义相同即可，
/// 两处若将来分歧，以用户在同一台机上看到同一条记录的措辞一致为准。
pub(crate) fn humanize_age(secs_ago: u64) -> String {
    match secs_ago {
        0..=59 => "刚刚".to_string(),
        60..=3599 => format!("{} 分钟前", secs_ago / 60),
        3600..=86_399 => format!("{} 小时前", secs_ago / 3600),
        _ => format!("{} 天前", secs_ago / 86_400),
    }
}

/// 当前 Unix 秒（快照时点与相对时间的基准）。取不到时钟时退化为 0，与 core 同款。
pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ===== 动作发起（位置 → 稳定 run_id 的翻译在此收口）=====

/// 进入 History 页：转 loading 并发起后台加载。
///
/// **不同步读盘**：账本可能上万行，主线程解析会冻住 ratatui 事件循环（Uninstall 曾因
/// 同步 `list_apps` 犯过这个错，见 `command.rs` 的注释）。
pub(crate) fn enter_history(app: &mut App, tx: &Sender<HistoryEvent>) {
    // **视图一致性不变量（R15）：进入历史页时，另一侧的列表与树都已不可达。**
    //
    // 放回**不通知**其他界面——账本是旁路观测，给它加广播就等于给它加控制流。同一进程内
    // 今天不出问题，靠的是这条不变量而不是任何同步机制：History 只能从菜单进入，而进入
    // 菜单必经 `App::back_to_menu`（它清 `scan_result` / `marked` / `clean_report`）；
    // 下面这句又把 `AppState` 整个替换成 `HistoryLoading`，持有分析树的 `Analyzing` /
    // `AnalyzingLive` 变体随之 drop。于是放回改变磁盘后，没有任何旧视图还能显示陈旧状态。
    //
    // **把历史页改成侧栏、常驻面板，或允许从 Results/Analyzer 直接切入，就会静默破掉它**：
    // 那时旧列表与分析树会与放回后的磁盘状态并存，而界面没有任何机制发现这件事。
    // 跨进程（另一个终端里的 `maccleaner undo`）本来就没有防护，那是声明里说出口的边界。
    //
    // 每次进入都递增代次：上一轮离开时若有在途任务，它们的回报到此作废。
    app.history_page_gen = app.history_page_gen.wrapping_add(1);
    app.history = None;
    app.pending_history_undo = None;
    app.status_message = None;
    app.state = AppState::HistoryLoading;
    spawn_load(tx, app.history_page_gen, app.history_ledger.clone(), DEFAULT_LIMIT);
}

/// 手动刷新（R4）：递增页面代次 → 旧快照与**全部**在途探测一并作废，然后重新加载。
///
/// 保留 `pending_history_undo`：撤销后的自动重载正是走这条路径，报告要带进新视图。
pub(crate) fn refresh_history(app: &mut App, tx: &Sender<HistoryEvent>) {
    app.history_page_gen = app.history_page_gen.wrapping_add(1);
    app.state = AppState::HistoryLoading;
    spawn_load(tx, app.history_page_gen, app.history_ledger.clone(), DEFAULT_LIMIT);
}

/// 展开/收起光标行；展开时按需发起探测（R5）。
///
/// 目标由 `current_run_id()` 经置换翻译得到——绝不用 `cursor` 直接索引存储列表。
/// 陈旧坐标（列表刚收缩）解析失败即 no-op（R10）。
///
/// `force` 为 `true` 时无条件重探（撤销后的强制重探走这里）；否则已有结论就不重复发
/// （KTD7：幂等补探可以合并，强制重探不许被在途请求挡掉）。
pub(crate) fn toggle_expand_at_cursor(app: &mut App, tx: &Sender<HistoryEvent>) {
    let Some(run_id) = app.history.as_ref().and_then(|v| v.current_run_id()).map(str::to_string)
    else {
        return; // 空列表或陈旧坐标：no-op
    };
    let already_open = app
        .history
        .as_ref()
        .and_then(|v| v.expanded.clone())
        .is_some_and(|open| open == run_id);

    // 两条路径都先收起当前展开行（连同丢弃它的探测结论，见 `collapse_open_row` 的不变量）：
    // 再按一次 Enter 是**显式**收起；展开另一行是**隐式**收起。后者曾被漏掉，于是
    // 「展开 A 看到可放回 N 项 → 展开 B」会把 A 的旧结论一直挂在折叠的 A 行上。
    if let Some(view) = app.history.as_mut() {
        view.collapse_open_row();
        if !already_open {
            view.expanded = Some(run_id.clone());
        }
    }
    if already_open {
        return;
    }
    // 每次展开都探测（R5：「展开行时」调用 dry-run 探测）。
    //
    // 上面的收起已清掉全部槽位，故这里恒无在途可合并——`force` 的取值对展开路径没有分歧，
    // 传 `true` 只是把"展开就要一个新鲜结论"这个意图写明。KTD7 允许的在途合并仍然生效，
    // 但它服务的是撤销后重探那条路径（`probe_run` 自身的判据），不是展开。
    probe_run(app, tx, &run_id, true);
}

/// 为某 run 发起探测。`force=false` 时已有结论/在途则合并（不重复发）。
///
/// 每次真的发出都**递增全局计数器取一个新号**，并把它记进该行槽位（`mark_probing`）；
/// 响应回来时只有携带这个号才有资格写回。全局计数器只负责"号唯一"，判据是 per-run 的。
pub(crate) fn probe_run(app: &mut App, tx: &Sender<HistoryEvent>, run_id: &str, force: bool) {
    if !force {
        let has_conclusion = app
            .history
            .as_ref()
            .and_then(|v| v.probe_of(run_id))
            .is_some();
        if has_conclusion {
            return; // 已探测过或正在探测：幂等合并
        }
    }
    app.history_probe_gen = app.history_probe_gen.wrapping_add(1);
    let gen = app.history_probe_gen;
    let page_gen = app.history_page_gen;
    if let Some(view) = app.history.as_mut() {
        view.mark_probing(run_id, gen);
    } else {
        return; // 没有视图就没有落点，别发无主的探测
    }
    spawn_probe(tx, page_gen, gen, app.history_ledger.clone(), run_id.to_string());
}

/// 对光标行发起撤销（U4 的入口，R6）。
///
/// 三道前置：① 必须有经置换解析出的 `run_id`；② 该行必须已展开且探测确认此刻**确有**可放回
/// 项（防误触，A3 用"先展开看物理状态、再明确触发"替代 type-to-confirm）；③ 同一时刻只允许
/// 一个写文件系统的撤销在跑。
///
/// 返回是否真的启动了——调用方据此决定要不要给提示。
pub(crate) fn start_undo_at_cursor(app: &mut App, tx: &Sender<HistoryEvent>) -> bool {
    // ③ 已有撤销在途：合并重复触发，绝不并发第二个写任务。
    if app.history_undo_thread.is_some() || matches!(app.state, AppState::Undoing { .. }) {
        return false;
    }
    let Some(view) = app.history.as_ref() else {
        return false;
    };
    // ① 位置 → 稳定身份（经置换，陈旧即 no-op）。
    let Some(run_id) = view.current_run_id().map(str::to_string) else {
        return false;
    };
    // ② 必须展开 + 探测确认可放回 > 0。未探测、探测中、探测失败、或结论是 0 都不放行——
    //    时点探测不是承诺，但"没有任何可放回项"这个结论足以拦住一次无意义的写操作。
    let restorable_now = match view.probe_of(&run_id) {
        Some(ProbeState::Ready(counts)) => counts.restored,
        _ => 0,
    };
    if !view.cursor_expanded() || restorable_now == 0 {
        return false;
    }

    app.state = AppState::Undoing { run_id: run_id.clone() };
    app.status_message = None;
    app.history_undo_thread =
        Some(spawn_undo(tx, app.history_page_gen, app.history_ledger.clone(), run_id));
    true
}

/// 列表光标上移 `step` 行（显示坐标，饱和到 0）。
///
/// 只改显示坐标，不解析 `run_id`、不触碰账本——导航是纯 UI 动作。上下分两个函数收 `usize`
/// 而不是一个收 `isize` 的 delta：后者要在调用点把 `PAGE_STEP` 强转有符号，凭空引入一个
/// 回绕面，而这里根本不需要负数（对齐 `App::move_cursor_page_up/down` 的既有形状）。
pub(crate) fn cursor_up(app: &mut App, step: usize) {
    if let Some(view) = app.history.as_mut() {
        view.cursor = view.cursor.saturating_sub(step);
        view.clamp_cursor();
    }
}

/// 列表光标下移 `step` 行（显示坐标，clamp 到末行；空列表恒 0）。
pub(crate) fn cursor_down(app: &mut App, step: usize) {
    if let Some(view) = app.history.as_mut() {
        let last = view.len().saturating_sub(1);
        view.cursor = view.cursor.saturating_add(step).min(last);
    }
}

/// 光标跳到首行/末行。
pub(crate) fn cursor_to_edge(app: &mut App, top: bool) {
    let Some(view) = app.history.as_mut() else {
        return;
    };
    view.cursor = if top { 0 } else { view.len().saturating_sub(1) };
}

// ===== 事件写回（代次校验的唯一归口，KTD7）=====

/// 把一条后台回报写回 `App`——**每条路径都先校验代次**。
///
/// 三类校验缺一不可（`docs/solutions/logic-errors/in-flight-guard-blocks-the-reprobe-that-must-win.md`
/// 的三个细节，在 Rust 里的对应形态）：
/// - **成功路径**：陈旧快照/计数不得覆盖新结论；
/// - **失败路径**：一次陈旧的失败不得盖掉新任务的成功（也不得把新任务标成失败）；
/// - **收尾路径**：陈旧响应不得把 loading 态"结束掉"。Rust 无 `finally`，此处的等价物是
///   `HistoryLoading → History` 这个转换与 `ProbeState::Probing` 的清除——旧代次一律不许做，
///   否则界面会以为新任务已经结束，而它还在飞。
///
/// 代次不匹配即**静默丢弃**：那不是错误，正是机制在工作（用户刷新了、切走了、或撤销后重载了）。
pub(crate) fn handle_history_event(app: &mut App, evt: HistoryEvent) {
    match evt {
        HistoryEvent::Listed { page_gen, listing, loaded_at } => {
            // 收尾校验：陈旧加载不得把 HistoryLoading 推进到 History。
            if page_gen != app.history_page_gen {
                return;
            }
            let mut view = HistoryView::new(listing, loaded_at);
            // 把刚完成的撤销报告接进新视图。
            //
            // 必须在这里交接：撤销成功后按 KTD6 要重载整份快照，而 `HistoryView::new` 天然
            // 把 `last_undo` 置空（它正是"清掉上一份视图的一切"那一步）。若不接过来，报告就
            // 随旧视图一起消失——R8 要求的"按真实 RestoreReport 展示放回/跳过/失败计数"与
            // R9 的探测—执行落差便永远不出现在界面上，而 `pending_history_undo` 还会一直
            // 挂着不释放。真机验证正是在这里抓到它：文件确实回到了原址，界面却一个字都不说。
            view.last_undo = app.pending_history_undo.take();
            app.history = Some(view);
            app.state = AppState::History;
        }
        HistoryEvent::ListFailed { page_gen, error } => {
            if page_gen != app.history_page_gen {
                return;
            }
            // 失败也必须离开 loading，否则界面永远转圈（这正是 panic 收敛存在的理由）。
            // 用空快照 + load_error 承接：列表区显示错误而非伪装成"没有记录"。
            let mut view = HistoryView::new(HistoryListing::default(), now_unix_secs());
            view.load_error = Some(error);
            app.history = Some(view);
            app.state = AppState::History;
        }
        HistoryEvent::Probed { page_gen, probe_gen, run_id, counts } => {
            if page_gen != app.history_page_gen {
                return;
            }
            let Some(view) = app.history.as_mut() else {
                return;
            };
            if !view.probe_response_is_current(&run_id, probe_gen) {
                return;
            }
            view.set_probe_state(&run_id, probe_gen, ProbeState::Ready(counts));
        }
        HistoryEvent::ProbeFailed { page_gen, probe_gen, run_id, error } => {
            if page_gen != app.history_page_gen {
                return;
            }
            let Some(view) = app.history.as_mut() else {
                return;
            };
            // 失败路径同样判代次：否则旧探测的失败会把新探测的 Probing 覆盖成 Failed，
            // 界面显示"无法判断"而新结论正在路上。
            if !view.probe_response_is_current(&run_id, probe_gen) {
                return;
            }
            view.set_probe_state(&run_id, probe_gen, ProbeState::Failed(error));
        }
        HistoryEvent::Undone { page_gen, run_id, report } => {
            // 撤销线程已完成（文件已动），句柄可以释放——这与"结果能否进入界面"无关。
            app.history_undo_thread = None;
            if page_gen != app.history_page_gen {
                // 用户已切走或已刷新：恢复照样做完了，但不改写当前界面（AE8）。
                return;
            }
            // 落差的左值取**撤销前**那次探测的结论；KTD6 的整份重载会清掉 probes，
            // 故必须在重载之前取走（R9）。
            let probed_restorable = app
                .history
                .as_ref()
                .and_then(|v| match v.probe_of(&run_id) {
                    Some(ProbeState::Ready(counts)) => Some(counts.restored),
                    _ => None,
                });
            app.pending_history_undo = Some(UndoOutcome {
                run_id,
                report,
                probed_restorable,
            });
            // 真正的重载由调用方（主循环）发起——它持有 ledger 路径与 sender。
            // 这里只把"该重载了"这件事表达在 App 上，保持本函数不 spawn 线程、可纯测。
            app.state = AppState::HistoryLoading;
        }
        HistoryEvent::UndoFailed { page_gen, run_id, error } => {
            app.history_undo_thread = None;
            if page_gen != app.history_page_gen {
                return;
            }
            // 恢复线程 panic：回到浏览态并把原因显示出来，不静默停在 Undoing。
            app.state = AppState::History;
            if let Some(view) = app.history.as_mut() {
                view.probes.remove(&run_id);
            }
            app.status_message = Some(format!("恢复失败: {error}"));
        }
    }
}

/// History 页的后台任务回报。**每条都携带发出时的代次**，主循环写回 `App` 前必须校验。
///
/// 三类任务的失效域不同，故代次也不同（KTD7）：
/// - 列表加载只带 `page_gen`；
/// - 行级探测带 `page_gen` **与** `probe_gen`——刷新列表要作废所有在途探测（撤销后按 KTD6
///   递增页面代次即一次性达成），而重探单行不该作废列表；
/// - 撤销只带 `page_gen`：它由 `run_id` 定身份，同一 run 的重复触发在启动侧就合并了。
///
/// 失败变体不是可选的：后台线程被 `catch_unwind` 兜住 panic 后必须回发一条，否则界面永远
/// 停在"加载中/探测中"（与四条扫描线程同款约束，见 `command.rs`）。
#[derive(Debug)]
pub(crate) enum HistoryEvent {
    Listed {
        page_gen: u64,
        listing: HistoryListing,
        loaded_at: u64,
    },
    ListFailed {
        page_gen: u64,
        error: String,
    },
    Probed {
        page_gen: u64,
        probe_gen: u64,
        run_id: String,
        counts: RestoreCounts,
    },
    ProbeFailed {
        page_gen: u64,
        probe_gen: u64,
        run_id: String,
        error: String,
    },
    Undone {
        page_gen: u64,
        run_id: String,
        report: UndoReport,
    },
    UndoFailed {
        page_gen: u64,
        run_id: String,
        error: String,
    },
}

/// 后台加载账本摘要（只读，结果可被代次丢弃，故不返回句柄）。
pub(crate) fn spawn_load(tx: &Sender<HistoryEvent>, page_gen: u64, ledger: PathBuf, limit: usize) {
    let tx = tx.clone();
    thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (load_summaries_at(&ledger, limit), now_unix_secs())
        }));
        let event = match outcome {
            Ok((listing, loaded_at)) => HistoryEvent::Listed { page_gen, listing, loaded_at },
            Err(e) => HistoryEvent::ListFailed {
                page_gen,
                error: format!("读取账本时内部错误: {e:?}"),
            },
        };
        // send 失败 = 主循环已退出，直接丢弃。
        let _ = tx.send(event);
    });
}

/// 后台探测单行（只读，同上不返回句柄）。
pub(crate) fn spawn_probe(
    tx: &Sender<HistoryEvent>,
    page_gen: u64,
    probe_gen: u64,
    ledger: PathBuf,
    run_id: String,
) {
    let tx = tx.clone();
    thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            probe_run_at(&ledger, &run_id)
        }));
        let event = match outcome {
            Ok(counts) => HistoryEvent::Probed { page_gen, probe_gen, run_id, counts },
            Err(e) => HistoryEvent::ProbeFailed {
                page_gen,
                probe_gen,
                run_id,
                error: format!("探测时内部错误: {e:?}"),
            },
        };
        let _ = tx.send(event);
    });
}

/// 后台执行撤销并**返回句柄**——它在写文件系统，退出路径必须 join（R16/KTD4）。
///
/// 与只读任务的区别不在代次，而在能否被放弃：`fs::rename` 一旦开始，进程在中途终止会留下
/// "一半放回"的状态。故这里交回 `JoinHandle` 给 `App::history_undo_thread`；结果仍照常
/// 被代次决定是否进入当前界面（用户可能已切走，AE8）。
pub(crate) fn spawn_undo(
    tx: &Sender<HistoryEvent>,
    page_gen: u64,
    ledger: PathBuf,
    run_id: String,
) -> thread::JoinHandle<()> {
    let tx = tx.clone();
    thread::spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            undo_run_at(&ledger, &run_id)
        }));
        let event = match outcome {
            Ok(report) => HistoryEvent::Undone { page_gen, run_id, report },
            Err(e) => HistoryEvent::UndoFailed {
                page_gen,
                run_id,
                error: format!("恢复时内部错误: {e:?}"),
            },
        };
        let _ = tx.send(event);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::history::{CategoryStat, HistoryCommand, RestoreEntry};
    use mc_core::restore::RestoreOutcome;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use tempfile::{tempdir, TempDir};

    // ===== 构造辅助 =====

    fn entry(run_id: &str, timestamp: u64, command: HistoryCommand) -> HistoryEntry {
        HistoryEntry {
            run_id: run_id.into(),
            timestamp,
            command,
            freed: 0,
            count: 0,
            categories: vec![],
            deleted_paths: vec![],
            restorable: vec![],
        }
    }

    /// 写一批条目到账本（`record` 逐条 append，与真实写入同路径）。
    fn write_ledger(path: &Path, entries: &[HistoryEntry]) {
        for e in entries {
            history::record(e, path).unwrap();
        }
    }

    /// 在 `trash` 下建一个落点文件，返回指向 `orig/name`（默认不存在）的映射，
    /// `trashed_ino` 取落点真实 inode 使身份校验通过。
    fn mapping(trash: &Path, orig: &Path, name: &str) -> RestoreEntry {
        let trashed_to = trash.join(name);
        fs::write(&trashed_to, "payload").unwrap();
        let trashed_ino = fs::symlink_metadata(&trashed_to).unwrap().ino();
        RestoreEntry { original: orig.join(name), trashed_to, trashed_ino }
    }

    /// 一套 tempdir：账本 + 废纸篓落点目录 + 原址目录。
    struct Fixture {
        _dir: TempDir,
        ledger: PathBuf,
        trash: PathBuf,
        orig: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempdir().unwrap();
        let trash = dir.path().join("trash");
        let orig = dir.path().join("orig");
        fs::create_dir_all(&trash).unwrap();
        fs::create_dir_all(&orig).unwrap();
        Fixture { ledger: dir.path().join("history.jsonl"), trash, orig, _dir: dir }
    }

    fn outcome(status: RestoreStatus, original: &str, error: Option<&str>) -> RestoreOutcome {
        RestoreOutcome {
            original: PathBuf::from(original),
            trashed_to: PathBuf::from(format!("/T{original}")),
            status,
            error: error.map(str::to_string),
        }
    }

    // ===== 加载：空态 / 坏行 / 截断 / 顺序（R2、R3）=====

    #[test]
    fn load_missing_ledger_is_normal_empty_not_error() {
        // 首次使用：账本文件根本不存在。必须是正常空态（AE2）。
        let f = fixture();
        let listing = load_summaries_at(&f.ledger, DEFAULT_LIMIT);
        assert!(listing.entries.is_empty());
        assert_eq!(listing.total_matched, 0);
        assert_eq!(listing.skipped_lines, 0, "文件不存在不是「跳过了行」");
        assert!(!listing.truncated());
        assert!(
            listing.ledger_path.ends_with("history.jsonl"),
            "空态也要标注数据来源路径：{}",
            listing.ledger_path
        );
    }

    #[test]
    fn load_empty_ledger_is_normal_empty() {
        let f = fixture();
        fs::write(&f.ledger, "").unwrap();
        let listing = load_summaries_at(&f.ledger, DEFAULT_LIMIT);
        assert!(listing.entries.is_empty());
        assert_eq!(listing.skipped_lines, 0);
    }

    #[test]
    fn load_discloses_skipped_malformed_lines_but_keeps_valid_ones() {
        // 坏行被跳过时必须显式披露条数，且合法记录照常显示（AE2）。
        // 合法行经 `history::record` 写入（与真实写入同一条路径，不手搓 JSON 以免与 schema 漂移），
        // 中间手工 append 一行坏 JSON + 一个空行。
        let f = fixture();
        history::record(&entry("ok1", 5, HistoryCommand::Clean), &f.ledger).unwrap();
        {
            use std::io::Write;
            let mut fh = fs::OpenOptions::new().append(true).open(&f.ledger).unwrap();
            fh.write_all("这不是JSON\n\n".as_bytes()).unwrap();
        }
        history::record(&entry("ok2", 6, HistoryCommand::Clean), &f.ledger).unwrap();

        let listing = load_summaries_at(&f.ledger, DEFAULT_LIMIT);
        assert_eq!(listing.entries.len(), 2, "坏行不得丢掉整本账本");
        assert_eq!(listing.skipped_lines, 1, "必须披露真实坏行数；空行不算坏行");
    }

    #[test]
    fn load_truncates_to_limit_and_discloses_real_total() {
        // 超过上限：披露未截断的真实总数（R3），且**保留的是最新那批**。
        let f = fixture();
        let all: Vec<HistoryEntry> = (0..7)
            .map(|i| entry(&format!("r{i}"), i, HistoryCommand::Clean))
            .collect();
        write_ledger(&f.ledger, &all);

        let listing = load_summaries_at(&f.ledger, 3);
        assert_eq!(listing.entries.len(), 3);
        assert_eq!(listing.total_matched, 7, "必须披露未截断的真实条数");
        assert!(listing.truncated());
        let ids: Vec<&str> = listing.entries.iter().map(|e| e.run_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["r4", "r5", "r6"],
            "截断必须取最新那批（否则砍掉用户最可能要撤销的记录），且存储保持时间正序"
        );
    }

    #[test]
    fn load_stores_ledger_order_leaving_newest_first_to_the_display_layer() {
        // KTD3：存储按账本顺序（时间正序），"最新在前"是渲染层的置换决定，不是存储不变量。
        // 这条钉住存储序——U3 的置换测试才有可打红的对象；若这里就倒序存，置换层退化为
        // 恒等，"绕过置换直接用 cursor 取值"的变异将无法被任何测试抓到。
        let f = fixture();
        write_ledger(
            &f.ledger,
            &[
                entry("oldest", 100, HistoryCommand::Clean),
                entry("middle", 200, HistoryCommand::Purge),
                entry("newest", 300, HistoryCommand::Orphans),
            ],
        );

        let listing = load_summaries_at(&f.ledger, DEFAULT_LIMIT);
        let ids: Vec<&str> = listing.entries.iter().map(|e| e.run_id.as_str()).collect();
        assert_eq!(ids, vec!["oldest", "middle", "newest"], "存储序 == 账本顺序（时间正序）");
        // 时间戳单调递增即可证明存储序就是时间序，无需依赖 run_id 命名。
        assert!(
            listing.entries.windows(2).all(|w| w[0].timestamp <= w[1].timestamp),
            "存储序的时间戳必须非递减"
        );
    }

    #[test]
    fn summary_numbers_are_self_consistent_with_own_categories() {
        // AE1：每行的释放量/项数与自身分类合计自洽。
        let f = fixture();
        let mut e = entry("r1", 1, HistoryCommand::Purge);
        e.freed = 300;
        e.count = 3;
        e.categories = vec![
            CategoryStat { name: "node_modules".into(), size: 200, count: 2 },
            CategoryStat { name: "target".into(), size: 100, count: 1 },
        ];
        write_ledger(&f.ledger, &[e]);

        let listing = load_summaries_at(&f.ledger, DEFAULT_LIMIT);
        let s = &listing.entries[0];
        assert_eq!(s.command, "purge", "命令类型投影为展示串");
        assert_eq!(s.freed, 300);
        assert_eq!(s.count, 3);
        assert_eq!(s.categories.iter().map(|c| c.size).sum::<u64>(), s.freed, "分类 size 合计 == freed");
        assert_eq!(s.categories.iter().map(|c| c.count).sum::<usize>(), s.count, "分类 count 合计 == count");
    }

    #[test]
    fn summary_carries_no_path_lists_only_counts() {
        // 投影边界（本模块存在的主要理由）：摘要不携带 deleted_paths / restorable 的路径集合，
        // 只保留"有多少条落点映射"这个计数。
        let f = fixture();
        let mut e = entry("r1", 1, HistoryCommand::Clean);
        e.deleted_paths = (0..50).map(|i| PathBuf::from(format!("/x/{i}"))).collect();
        e.restorable = (0..7)
            .map(|i| RestoreEntry {
                original: PathBuf::from(format!("/x/{i}")),
                trashed_to: PathBuf::from(format!("/T/{i}")),
                trashed_ino: i,
            })
            .collect();
        write_ledger(&f.ledger, &[e]);

        let s = &load_summaries_at(&f.ledger, DEFAULT_LIMIT).entries[0];
        assert_eq!(s.restorable_total, 7, "只保留落点映射的条数");
        // 结构性断言：摘要的 Debug 表示里不得出现任何被删路径或落点路径。
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("/x/0"), "摘要不得携带 deleted_paths：{dbg}");
        assert!(!dbg.contains("/T/0"), "摘要不得携带 restorable 落点：{dbg}");
    }

    // ===== 探测：按 run_id 精确命中 + 五类状态（R5、R7、AE3、AE5）=====

    #[test]
    fn probe_hits_only_the_given_run_id_ignoring_newer_entries() {
        // AE3/R5：账本含更晚条目时，探测仍只命中指定 run_id。
        // 变异锚：把实现改成 `select_entry(&entries, None)` 会取"最近含落点条目"= newer，
        // 于是 total 变成 newer 的项数、且 old 的落点不被探测——本断言转红。
        let f = fixture();
        let old_map = mapping(&f.trash, &f.orig, "old.txt");
        let new_a = mapping(&f.trash, &f.orig, "new_a.txt");
        let new_b = mapping(&f.trash, &f.orig, "new_b.txt");
        let mut old = entry("old", 100, HistoryCommand::Clean);
        old.restorable = vec![old_map];
        let mut newer = entry("newer", 200, HistoryCommand::Clean);
        newer.restorable = vec![new_a, new_b];
        write_ledger(&f.ledger, &[old, newer]);

        let counts = probe_run_at(&f.ledger, "old");
        assert_eq!(counts.total, 1, "只应探测 old 那一条的 1 项，而非 newer 的 2 项");
        assert_eq!(counts.restored, 1, "old 的落点仍在废纸篓、原址空 → 可放回");
    }

    #[test]
    fn probe_missing_run_or_no_mapping_gives_all_zero_counts() {
        // 未命中 / 命中但无落点 → 全零（不报错）。界面据此显示"无确定性落点记录"。
        let f = fixture();
        write_ledger(&f.ledger, &[entry("r1", 1, HistoryCommand::Clean)]);

        assert_eq!(probe_run_at(&f.ledger, "nope"), RestoreCounts::default());
        assert_eq!(probe_run_at(&f.ledger, "r1"), RestoreCounts::default());
        assert_eq!(probe_run_at(&f.ledger, "r1").total, 0, "无落点时总数为 0，而非假装探测过");
    }

    #[test]
    fn probe_separates_all_five_physical_states_and_moves_nothing() {
        // AE5/R7：五类状态各自独立计数，且探测绝不移动文件。
        // Failed 无法经 dry-run 产出（restore.rs 的 `if dry_run` 早退），故这里覆盖四类，
        // 第五类由 project_report 的合成报告测试直接施压（见下）。
        let f = fixture();

        // ① 可放回：落点在、原址空。
        let ok = mapping(&f.trash, &f.orig, "ok.txt");
        // ② 原址被占：落点在、原址已有别的文件。
        let occupied = mapping(&f.trash, &f.orig, "occupied.txt");
        fs::write(&occupied.original, "USER DATA").unwrap();
        // ③ 落点缺失且无法证明已放回：落点从未存在、原址也空。
        let gone = RestoreEntry {
            original: f.orig.join("gone.txt"),
            trashed_to: f.trash.join("never-existed"),
            trashed_ino: 0,
        };
        // ④ 已在原处：先真放回一次，落点被移走而原址 inode 与账本记录一致。
        let already = mapping(&f.trash, &f.orig, "already.txt");
        assert_eq!(
            restore::restore(std::slice::from_ref(&already), false).restored_count(),
            1,
            "前置：先真放回一次"
        );

        let mut e = entry("r1", 1, HistoryCommand::Clean);
        e.restorable = vec![ok.clone(), occupied.clone(), gone, already.clone()];
        write_ledger(&f.ledger, &[e]);

        let counts = probe_run_at(&f.ledger, "r1");
        assert_eq!(counts.total, 4);
        assert_eq!(counts.restored, 1, "可放回 1 项");
        assert_eq!(counts.skipped_target_occupied, 1, "原址占用 1 项");
        assert_eq!(counts.skipped_trash_missing, 1, "落点缺失 1 项");
        assert_eq!(counts.already_at_original, 1, "已在原处 1 项");
        assert_eq!(counts.failed, 0);
        assert_eq!(
            counts.restored
                + counts.skipped_target_occupied
                + counts.skipped_trash_missing
                + counts.already_at_original
                + counts.failed,
            counts.total,
            "五类计数之和必须等于总数——不得有项落进任何兜底档"
        );

        // 探测不动文件。
        assert!(ok.trashed_to.exists(), "探测不应移走落点");
        assert!(!ok.original.exists(), "探测不应创建原址");
        assert_eq!(fs::read_to_string(&occupied.original).unwrap(), "USER DATA");
    }

    // ===== 撤销：精确命中 / 不覆盖 / 逐项降级 / 空报告不冒充（R6、R8、AE4）=====

    #[test]
    fn undo_restores_only_the_given_run_leaving_other_runs_untouched() {
        // AE4/R6：撤销只处理该 run，更晚与更早的其他落点不被直接处理。
        // 变异锚：`select_entry(&entries, None)` 会去恢复 newer 那条——old 的原址不出现、
        // newer 的原址反而出现，两条断言同时转红。
        let f = fixture();
        let old_map = mapping(&f.trash, &f.orig, "old.txt");
        let new_map = mapping(&f.trash, &f.orig, "new.txt");
        let mut old = entry("old", 100, HistoryCommand::Clean);
        old.restorable = vec![old_map.clone()];
        let mut newer = entry("newer", 200, HistoryCommand::Clean);
        newer.restorable = vec![new_map.clone()];
        write_ledger(&f.ledger, &[old, newer]);

        let report = undo_run_at(&f.ledger, "old");
        assert!(!report.no_mapping);
        assert_eq!(report.counts.restored, 1);
        assert!(old_map.original.exists(), "指定 run 的项应回到原址");
        assert!(!new_map.original.exists(), "更晚 run 的项不得被放回");
        assert!(new_map.trashed_to.exists(), "更晚 run 的落点应原样保留");
    }

    #[test]
    fn undo_never_overwrites_original_and_keeps_going_after_one_failure() {
        // R8：不覆盖原址；单项失败继续处理其余项；报告保留各类结果。
        let f = fixture();
        let ok = mapping(&f.trash, &f.orig, "ok.txt");
        let occupied = mapping(&f.trash, &f.orig, "occupied.txt");
        fs::write(&occupied.original, "USER DATA").unwrap();
        // 失败项：原址父路径是一个已存在的普通文件 → create_dir_all 必失败。
        let blocker = f.orig.join("blocker");
        fs::write(&blocker, "i am a file").unwrap();
        let mut failing = mapping(&f.trash, &f.orig, "fail.txt");
        failing.original = blocker.join("child/fail.txt");

        let mut e = entry("r1", 1, HistoryCommand::Clean);
        e.restorable = vec![occupied.clone(), failing.clone(), ok.clone()];
        write_ledger(&f.ledger, &[e]);

        let report = undo_run_at(&f.ledger, "r1");
        assert_eq!(report.counts.total, 3);
        assert_eq!(report.counts.failed, 1, "失败项如实计数");
        assert_eq!(report.counts.skipped_target_occupied, 1);
        assert_eq!(
            report.counts.restored, 1,
            "失败/跳过之后必须继续处理其余项（优雅降级），ok 应已放回"
        );
        assert!(ok.original.exists(), "排在失败项之后的 ok 仍应被放回");
        assert_eq!(
            fs::read_to_string(&occupied.original).unwrap(),
            "USER DATA",
            "原址内容绝不被覆盖"
        );
        assert!(failing.trashed_to.exists(), "失败时落点应留在废纸篓，数据不丢");
        assert_eq!(report.counts.failure_sample.len(), 1, "失败应带可诊断样例");
        assert!(!report.counts.failure_sample[0].reason.is_empty());
    }

    #[test]
    fn undo_distinguishes_no_mapping_from_executed_but_all_skipped() {
        // R8：空报告不冒充成功或失败。两种物理情形必须分开表达。
        let f = fixture();
        let mut no_map = entry("no_map", 100, HistoryCommand::Clean);
        no_map.count = 3; // 删过东西，但当初没捕获落点（如永久删除）
        let all_skipped = {
            let occupied = mapping(&f.trash, &f.orig, "occ.txt");
            fs::write(&occupied.original, "USER").unwrap();
            let mut e = entry("all_skipped", 200, HistoryCommand::Clean);
            e.restorable = vec![occupied];
            e
        };
        write_ledger(&f.ledger, &[no_map, all_skipped]);

        // ① 命中但无落点映射 → 没有执行 restore。
        let a = undo_run_at(&f.ledger, "no_map");
        assert!(a.no_mapping, "无落点映射必须标记为「没有可放回的东西」");
        assert_eq!(a.counts.total, 0);
        // ② 未命中同样是 no_mapping（账本行已不在）。
        assert!(undo_run_at(&f.ledger, "nope").no_mapping);
        // ③ 执行了但每一项都被跳过 → **不是** no_mapping：有事可做但都没做成。
        let c = undo_run_at(&f.ledger, "all_skipped");
        assert!(!c.no_mapping, "执行过就不能报成「无事可做」——那是两种不同的物理事实");
        assert_eq!(c.counts.total, 1);
        assert_eq!(c.counts.restored, 0);
        assert_eq!(c.counts.skipped_target_occupied, 1);
    }

    #[test]
    fn probe_and_undo_share_one_ruler_so_the_delta_is_meaningful() {
        // R9/U4 的支点：探测与执行的计数必须出自同一个投影，否则"探测说 N、实际 M"的落差
        // 是在比较两套实现。此处让两侧看到**同一个**物理世界，断言计数逐字段相同。
        let f = fixture();
        let ok = mapping(&f.trash, &f.orig, "ok.txt");
        let occupied = mapping(&f.trash, &f.orig, "occ.txt");
        fs::write(&occupied.original, "USER").unwrap();
        let mut e = entry("r1", 1, HistoryCommand::Clean);
        e.restorable = vec![ok, occupied];
        write_ledger(&f.ledger, &[e]);

        let probed = probe_run_at(&f.ledger, "r1");
        let executed = undo_run_at(&f.ledger, "r1").counts;
        assert_eq!(
            probed, executed,
            "同一物理世界下，探测与执行的五类计数必须完全一致（同一把尺子）"
        );
    }

    #[test]
    fn undo_probe_delta_shows_up_when_world_changed_between_them() {
        // AE6：探测显示可放回，执行前落点消失 → 执行结果如实反映落差，不沿用旧探测。
        let f = fixture();
        let vanishing = mapping(&f.trash, &f.orig, "vanishing.txt");
        let stable = mapping(&f.trash, &f.orig, "stable.txt");
        let mut e = entry("r1", 1, HistoryCommand::Clean);
        e.restorable = vec![vanishing.clone(), stable.clone()];
        write_ledger(&f.ledger, &[e]);

        let probed = probe_run_at(&f.ledger, "r1");
        assert_eq!(probed.restored, 2, "探测时两项都可放回");

        // 世界变了：用户清空了废纸篓里的一项。
        fs::remove_file(&vanishing.trashed_to).unwrap();

        let executed = undo_run_at(&f.ledger, "r1").counts;
        assert_eq!(executed.restored, 1, "实际只恢复 1 项");
        assert_eq!(executed.skipped_trash_missing, 1, "消失那项如实归入落点缺失");
        assert!(
            executed.restored < probed.restored,
            "落差必须可被界面算出：探测 {} 项 vs 实际 {} 项",
            probed.restored,
            executed.restored
        );
    }

    // ===== 投影：失败样例上限（直接喂合成报告，不靠 dry-run 那条恒真路径）=====

    #[test]
    fn failure_sample_is_capped_and_truncation_is_disclosed() {
        // 护栏必须被真正压到：dry-run 产不出 Failed，只经 probe_run_at 施压等于断言 0 <= 20。
        let over = FAILURE_SAMPLE_LIMIT + 5;
        let report = RestoreReport {
            outcomes: (0..over)
                .map(|i| outcome(RestoreStatus::Failed, &format!("/x/{i}"), Some("跨卷 rename")))
                .collect(),
            dry_run: false,
        };

        let counts = project_report(&report);
        assert_eq!(counts.failed, over, "失败总数如实计数，不受样例上限影响");
        assert_eq!(counts.failure_sample.len(), FAILURE_SAMPLE_LIMIT, "样例必须有上限");
        assert!(counts.sample_truncated, "超出上限必须显式披露截断");
    }

    #[test]
    fn failure_sample_not_marked_truncated_at_exactly_the_limit() {
        // 边界：恰好等于上限时不得虚报截断（否则界面对着完整样例说"仅列出前 N 条"）。
        let report = RestoreReport {
            outcomes: (0..FAILURE_SAMPLE_LIMIT)
                .map(|i| outcome(RestoreStatus::Failed, &format!("/x/{i}"), None))
                .collect(),
            dry_run: false,
        };
        let counts = project_report(&report);
        assert_eq!(counts.failure_sample.len(), FAILURE_SAMPLE_LIMIT);
        assert!(!counts.sample_truncated, "恰好等于上限不算截断");
        assert_eq!(counts.failure_sample[0].reason, "未知错误", "缺错误详情时给出占位而非空串");
    }

    #[test]
    fn project_report_counts_every_status_variant_without_a_catch_all() {
        // R7：五个变体各自成档。若把某一档折进另一档（如 SkippedTargetOccupied 落入
        // "已无法放回"），本断言转红。
        let report = RestoreReport {
            outcomes: vec![
                outcome(RestoreStatus::Restored, "/a", None),
                outcome(RestoreStatus::AlreadyAtOriginal, "/b", None),
                outcome(RestoreStatus::SkippedTargetOccupied, "/c", None),
                outcome(RestoreStatus::SkippedTrashMissing, "/d", None),
                outcome(RestoreStatus::Failed, "/e", Some("boom")),
            ],
            dry_run: false,
        };
        let c = project_report(&report);
        assert_eq!(
            (c.restored, c.already_at_original, c.skipped_target_occupied, c.skipped_trash_missing, c.failed),
            (1, 1, 1, 1, 1),
            "五个变体必须各占一档，不合并、不兜底"
        );
        assert_eq!(c.total, 5);
    }

    // ===== 相对时间分档 =====

    #[test]
    fn humanize_age_buckets_match_the_cli_wording() {
        assert_eq!(humanize_age(0), "刚刚");
        assert_eq!(humanize_age(59), "刚刚");
        assert_eq!(humanize_age(60), "1 分钟前");
        assert_eq!(humanize_age(3599), "59 分钟前");
        assert_eq!(humanize_age(3600), "1 小时前");
        assert_eq!(humanize_age(86_399), "23 小时前");
        assert_eq!(humanize_age(86_400), "1 天前");
        assert_eq!(humanize_age(200_000), "2 天前");
    }

    // ===== 覆盖声明（R15/AE10）=====

    // ===== U2/U4：状态机、代次与生命周期 =====
    //
    // 这些测试**不启动真实后台线程**（那会让时序不可控、让"旧响应在途"这个窗口压不上去），
    // 而是直接把 `HistoryEvent` 喂给 `handle_history_event`——它就是唯一的写回归口。
    // 于是"A 先发、B 后发、先放行 B 再放行 A"这类序列可以逐帧构造，这正是代次机制要防的场景
    // （见 `docs/solutions/logic-errors/in-flight-guard-blocks-the-reprobe-that-must-win.md`
    // 「测这条护栏必须让请求真的悬停在途」）。

    use crate::app::{newest_first_order, App, AppState, ProbeState};
    use crossbeam_channel::{unbounded, Receiver, Sender};

    /// 造一份含 `n` 条记录的快照（`run_id` 为 `r0..rn`，时间戳递增，按账本正序存储）。
    fn listing(n: usize) -> HistoryListing {
        HistoryListing {
            entries: (0..n)
                .map(|i| HistorySummary {
                    run_id: format!("r{i}"),
                    timestamp: 100 + i as u64,
                    command: "clean".into(),
                    freed: 10,
                    count: 1,
                    categories: vec![],
                    restorable_total: 1,
                })
                .collect(),
            total_matched: n,
            skipped_lines: 0,
            ledger_path: "/tmp/fake-ledger.jsonl".into(),
        }
    }

    fn counts_with_restorable(n: usize) -> RestoreCounts {
        RestoreCounts { restored: n, total: n, ..RestoreCounts::default() }
    }

    /// 阻塞等一条后台事件。
    ///
    /// **不能用 `try_recv`**：`spawn_*` 是真线程，主线程紧接着 try 一下极可能抢在它 send 之前，
    /// 于是"任务已发出"这条断言变成一个偶发失败的时序赌博（首版就这么炸了两条）。
    fn expect_event(rx: &Receiver<HistoryEvent>) -> HistoryEvent {
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("应在超时内收到一条后台事件")
    }

    /// 喂一条**当前页面代次**的探测结果。
    ///
    /// 存在的理由不只是省字：`page_gen: app.history_page_gen` 写在 `handle_history_event(&mut app, ..)`
    /// 的实参里会触发借用冲突，于是每个调用点都要先 `let pg = app.history_page_gen;`。
    /// 十几处样板既遮住测试意图，也让"这条事件用的是哪个代次"变成需要逐处核对的细节。
    /// 刻意**不**封装陈旧代次的情形——那正是被测行为，必须在测试里显式写出代次从哪来。
    fn feed_probed(app: &mut App, run_id: &str, probe_gen: u64, counts: RestoreCounts) {
        let page_gen = app.history_page_gen;
        handle_history_event(
            app,
            HistoryEvent::Probed { page_gen, probe_gen, run_id: run_id.into(), counts },
        );
    }

    /// 喂一条当前页面代次的撤销报告（同上理由）。
    fn feed_undone(app: &mut App, run_id: &str, report: UndoReport) {
        let page_gen = app.history_page_gen;
        handle_history_event(
            app,
            HistoryEvent::Undone { page_gen, run_id: run_id.into(), report },
        );
    }

    /// 断言"没有发出任何后台任务"。
    ///
    /// 判据首选**代次没有前进**（`probe_run`/`refresh_history` 真发任务时必先递增代次，
    /// 那是同步发生的、不受线程调度影响）；channel 为空只作为辅证，因为"此刻还没到"与
    /// "根本没发"在 `try_recv` 眼里长得一样。
    fn expect_no_dispatch(rx: &Receiver<HistoryEvent>) {
        assert!(
            rx.try_recv().is_err(),
            "不应发出后台任务，但 channel 里已经有事件了"
        );
    }

    /// 一个处于 History 浏览态、已加载 `n` 条记录的 App，外加一条可观测的事件通道。
    ///
    /// 账本路径指向不存在的 tempdir 文件：本组测试只验状态机，任何被误发的后台任务都会
    /// 读到空账本而非开发者的真实账本。
    fn app_in_history(n: usize) -> (App, Sender<HistoryEvent>, Receiver<HistoryEvent>) {
        let (tx, rx) = unbounded();
        let mut app = App::new();
        app.history_ledger = PathBuf::from("/nonexistent/mc-test/history.jsonl");
        app.history_page_gen = 7; // 非零起点，防"恰好等于默认值"的假通过
        app.history = Some(HistoryView::new(listing(n), 1_000));
        app.state = AppState::History;
        (app, tx, rx)
    }

    #[test]
    fn newest_first_order_is_a_valid_reversed_permutation() {
        assert_eq!(newest_first_order(0), Vec::<usize>::new());
        assert_eq!(newest_first_order(1), vec![0]);
        assert_eq!(newest_first_order(3), vec![2, 1, 0], "显示序 0 应指向最新（末存储位）");
        // 是 0..n 的合法排列。
        let mut sorted = newest_first_order(5);
        sorted.sort_unstable();
        assert_eq!(sorted, (0..5).collect::<Vec<_>>());
    }

    #[test]
    fn display_cursor_resolves_run_id_through_the_permutation() {
        // KTD3 的核心：光标是显示坐标，倒序置换下首行对应**最后一个存储项**。
        // 变异锚：把 `run_id_at_display` 改成直接 `entries.get(display_idx)`（绕过置换），
        // 首行会解析到 "r0" 而非 "r2"，本断言转红。
        let (app, _tx, _rx) = app_in_history(3);
        let view = app.history.as_ref().unwrap();
        assert_eq!(view.run_id_at_display(0), Some("r2"), "首行 = 最新 = 末存储项");
        assert_eq!(view.run_id_at_display(1), Some("r1"));
        assert_eq!(view.run_id_at_display(2), Some("r0"), "末行 = 最旧 = 首存储项");
        assert_eq!(view.run_id_at_display(3), None, "越界一律 None（no-op），不 panic");
        assert_eq!(view.current_run_id(), Some("r2"), "cursor=0 时当前行是最新那条");
    }

    #[test]
    fn arbitrary_permutation_is_honored_not_assumed_reversed() {
        // 计划的 U3 场景：置换为 [2, 0, 1] 时首行应解析到**第三个存储项**。
        // 这条与上一条的区别在于它不依赖"倒序"这个具体形状——任何绕过置换的实现都会红，
        // 包括"直接倒着索引"这种看起来对但其实把置换硬编码进消费侧的写法。
        let (mut app, _tx, _rx) = app_in_history(3);
        {
            let view = app.history.as_mut().unwrap();
            view.display_order = vec![2, 0, 1];
        }
        let view = app.history.as_ref().unwrap();
        assert_eq!(view.run_id_at_display(0), Some("r2"));
        assert_eq!(view.run_id_at_display(1), Some("r0"), "第二显示行 → 存储位 0");
        assert_eq!(view.run_id_at_display(2), Some("r1"));
    }

    #[test]
    fn stale_display_cursor_after_shrink_is_a_noop_not_a_wrong_hit() {
        // R10：列表收缩（刷新后变短）而光标还停在旧位置 → 解析失败即 no-op。
        let (mut app, tx, rx) = app_in_history(5);
        app.history.as_mut().unwrap().cursor = 4;
        // 模拟刷新后只剩 2 条：置换与列表都变短，cursor 仍是 4。
        app.history = Some(HistoryView::new(listing(2), 1_000));
        app.history.as_mut().unwrap().cursor = 4;

        let view = app.history.as_ref().unwrap();
        assert_eq!(view.current_run_id(), None, "陈旧坐标不得命中任何 run");
        // 展开动作因此什么也不做，且不发出探测。
        toggle_expand_at_cursor(&mut app, &tx);
        assert!(app.history.as_ref().unwrap().expanded.is_none());
        expect_no_dispatch(&rx);
    }

    #[test]
    fn stale_listing_response_cannot_end_the_newer_loads_loading_state() {
        // KTD7 的**收尾**校验：连续刷新 A/B，先返回 B 再返回 A，只有 B 可获胜；
        // 且 A 回来时不得把已经属于 B 的界面改写。
        let (mut app, _tx, _rx) = app_in_history(1);
        let gen_a = app.history_page_gen; // A 的代次
        app.history_page_gen += 1;
        let gen_b = app.history_page_gen; // B 的代次（更晚发出）
        app.state = AppState::HistoryLoading;

        // B 先返回：获胜。
        handle_history_event(
            &mut app,
            HistoryEvent::Listed { page_gen: gen_b, listing: listing(2), loaded_at: 2_000 },
        );
        assert!(matches!(app.state, AppState::History));
        assert_eq!(app.history.as_ref().unwrap().len(), 2);
        assert_eq!(app.history.as_ref().unwrap().loaded_at, 2_000);

        // A 后返回：必须被丢弃（既不改列表，也不改快照时点）。
        handle_history_event(
            &mut app,
            HistoryEvent::Listed { page_gen: gen_a, listing: listing(9), loaded_at: 1_111 },
        );
        assert_eq!(app.history.as_ref().unwrap().len(), 2, "陈旧快照不得覆盖新快照");
        assert_eq!(app.history.as_ref().unwrap().loaded_at, 2_000);
    }

    #[test]
    fn stale_listing_failure_cannot_clobber_the_newer_success() {
        // KTD7 的**失败**校验：一次陈旧的失败不得把新快照改写成错误态。
        let (mut app, _tx, _rx) = app_in_history(1);
        let gen_a = app.history_page_gen;
        app.history_page_gen += 1;
        let gen_b = app.history_page_gen;

        handle_history_event(
            &mut app,
            HistoryEvent::Listed { page_gen: gen_b, listing: listing(3), loaded_at: 2_000 },
        );
        handle_history_event(
            &mut app,
            HistoryEvent::ListFailed { page_gen: gen_a, error: "旧的失败".into() },
        );
        let view = app.history.as_ref().unwrap();
        assert_eq!(view.len(), 3, "陈旧失败不得清空新列表");
        assert!(view.load_error.is_none(), "陈旧失败不得给新快照贴上错误");
    }

    #[test]
    fn load_failure_leaves_loading_state_instead_of_spinning_forever() {
        // 失败也必须离开 loading，否则界面永远转圈（panic 收敛存在的理由）。
        let (mut app, _tx, _rx) = app_in_history(0);
        app.state = AppState::HistoryLoading;
        let gen = app.history_page_gen;
        handle_history_event(
            &mut app,
            HistoryEvent::ListFailed { page_gen: gen, error: "读盘炸了".into() },
        );
        assert!(matches!(app.state, AppState::History), "失败也要进入可交互的浏览态");
        assert_eq!(
            app.history.as_ref().unwrap().load_error.as_deref(),
            Some("读盘炸了"),
            "错误原因必须留在界面上，而不是伪装成「暂无记录」"
        );
    }

    #[test]
    fn repeat_probe_on_same_row_is_merged_but_forced_reprobe_always_fires() {
        // KTD7：幂等补探合并；强制重探即便旧请求在途也要发出。
        let (mut app, tx, rx) = app_in_history(2);
        probe_run(&mut app, &tx, "r1", false);
        let _ = expect_event(&rx); // 首次探测必须真的发出
        let first_gen = app.history_probe_gen;

        // 重复触发（非强制）：合并，不再发。
        probe_run(&mut app, &tx, "r1", false);
        expect_no_dispatch(&rx);
        assert_eq!(app.history_probe_gen, first_gen, "合并不得消耗代次");

        // 强制重探：必须发出，并使旧代次作废。
        probe_run(&mut app, &tx, "r1", true);
        let _ = expect_event(&rx); // 强制重探必须发出，不得被在途请求挡掉
        assert!(app.history_probe_gen > first_gen);
        assert!(
            !app.history.as_ref().unwrap().probe_response_is_current("r1", first_gen),
            "旧代次响应必须已失去写回资格"
        );
    }

    #[test]
    fn stale_probe_success_error_and_probing_state_all_lose_to_the_newer_one() {
        // 三条路径逐一施压：陈旧的成功、陈旧的失败，都不得改写新探测的状态，
        // 也不得把新探测的 Probing 结束掉（Rust 里 finally 的等价物）。
        let (mut app, tx, _rx) = app_in_history(2);
        probe_run(&mut app, &tx, "r1", false);
        let gen_a = app.history_probe_gen;
        probe_run(&mut app, &tx, "r1", true); // 强制重探 B
        let gen_b = app.history_probe_gen;
        assert_ne!(gen_a, gen_b);

        // ① 陈旧成功：丢弃，该行仍是 Probing（B 还在飞）。
        feed_probed(&mut app, "r1", gen_a, counts_with_restorable(5));
        assert_eq!(
            app.history.as_ref().unwrap().probe_of("r1"),
            Some(&ProbeState::Probing),
            "陈旧成功不得写回，也不得把 B 的 Probing 结束掉"
        );

        // ② 陈旧失败：同样丢弃。
        let pg = app.history_page_gen;
        handle_history_event(
            &mut app,
            HistoryEvent::ProbeFailed {
                page_gen: pg,
                probe_gen: gen_a,
                run_id: "r1".into(),
                error: "旧失败".into(),
            },
        );
        assert_eq!(
            app.history.as_ref().unwrap().probe_of("r1"),
            Some(&ProbeState::Probing),
            "陈旧失败不得把新探测标成 Failed"
        );

        // ③ B 返回：获胜。
        feed_probed(&mut app, "r1", gen_b, counts_with_restorable(2));
        assert_eq!(
            app.history.as_ref().unwrap().probe_of("r1"),
            Some(&ProbeState::Ready(counts_with_restorable(2))),
            "最后发出的那次才有资格写回"
        );
    }

    #[test]
    fn probe_generation_is_per_run_so_expanding_another_row_keeps_the_first_valid() {
        // 为什么代次判据必须是 per-run：用全局代次时，展开第二行会作废第一行仍在途的
        // 合法探测，而那次探测对第一行照样有效。
        let (mut app, tx, _rx) = app_in_history(3);
        probe_run(&mut app, &tx, "r0", false);
        let gen_r0 = app.history_probe_gen;
        probe_run(&mut app, &tx, "r1", false); // 另一行，代次更大
        assert!(app.history_probe_gen > gen_r0);

        let pg = app.history_page_gen;

        handle_history_event(
            &mut app,
            HistoryEvent::Probed {
                page_gen: pg,
                probe_gen: gen_r0,
                run_id: "r0".into(),
                counts: counts_with_restorable(4),
            },
        );
        assert_eq!(
            app.history.as_ref().unwrap().probe_of("r0"),
            Some(&ProbeState::Ready(counts_with_restorable(4))),
            "另一行的探测不得作废本行的合法结论"
        );
    }

    #[test]
    fn leaving_history_invalidates_in_flight_results_and_never_writes_back() {
        // AE8：History 页有在途任务时返回菜单，旧响应不得改变新状态；代次单调不重置。
        let (mut app, _tx, _rx) = app_in_history(2);
        let in_flight_gen = app.history_page_gen;

        app.back_to_menu();
        assert!(matches!(app.state, AppState::Menu));
        assert!(app.history.is_none(), "离开时应丢弃快照");
        assert!(app.history_page_gen > in_flight_gen, "离开必须递增代次作废在途任务");

        // 旧加载现在回来了：既不得重建视图，也不得把状态从 Menu 拽走。
        handle_history_event(
            &mut app,
            HistoryEvent::Listed {
                page_gen: in_flight_gen,
                listing: listing(9),
                loaded_at: 3_000,
            },
        );
        assert!(matches!(app.state, AppState::Menu), "旧响应不得把界面拉回 History");
        assert!(app.history.is_none(), "旧响应不得重建快照");
    }

    #[test]
    fn page_generation_never_resets_so_a_second_visit_cannot_collide() {
        // 若 `leave_history` 把代次归零，第二次进入后的新代次会与上一轮在途任务的代次撞号，
        // 旧响应于是获胜。这条钉住单调性。
        let (mut app, _tx, _rx) = app_in_history(1);
        let first = app.history_page_gen;
        app.back_to_menu();
        let after_leave = app.history_page_gen;
        assert!(after_leave > first);
        // 再进一次（不启动线程，只看代次怎么走）。
        app.history_page_gen = app.history_page_gen.wrapping_add(1);
        assert!(app.history_page_gen > after_leave, "跨会话代次必须继续单调递增");
    }

    #[test]
    fn undo_requires_expanded_row_with_a_probed_restorable_count() {
        // R6/A3 的防误触链：未展开、未探测、探测中、探测结论为 0 —— 四种都不得启动写任务。
        let (mut app, tx, rx) = app_in_history(2);

        // ① 未展开、未探测。
        assert!(!start_undo_at_cursor(&mut app, &tx));
        // ② 展开但仍在探测中。
        toggle_expand_at_cursor(&mut app, &tx);
        let _ = expect_event(&rx); // 展开应发出探测
        assert!(!start_undo_at_cursor(&mut app, &tx), "探测中不得撤销");
        // ③ 探测结论为 0 项可放回。
        let gen = app.history_probe_gen;
        feed_probed(&mut app, "r1", gen, RestoreCounts { total: 3, skipped_trash_missing: 3, ..RestoreCounts::default() });
        assert!(!start_undo_at_cursor(&mut app, &tx), "无可放回项时不得撤销");
        assert!(app.history_undo_thread.is_none());
        assert!(matches!(app.state, AppState::History), "被拦下时不得进入 Undoing");
        // ④ 探测确认有可放回项 → 放行（账本不存在，故线程会立刻回报空报告，但状态必须已转）。
        feed_probed(&mut app, "r1", gen, counts_with_restorable(3));
        assert!(start_undo_at_cursor(&mut app, &tx), "展开 + 确认可放回后应放行");
        assert!(matches!(app.state, AppState::Undoing { .. }));
        assert!(app.history_undo_thread.is_some(), "写任务必须留下可 join 的句柄");
        if let Some(h) = app.history_undo_thread.take() {
            let _ = h.join();
        }
    }

    #[test]
    fn undo_targets_the_cursor_row_run_id_not_the_newest_one() {
        // AE4/R6：光标停在较早的 run 上时，撤销必须打到那一条。
        // 这里断言 `AppState::Undoing` 携带的 run_id——它就是交给后台的授权身份。
        let (mut app, tx, _rx) = app_in_history(3);
        // 显示序 2 = 最旧 = 存储位 0 = "r0"
        app.history.as_mut().unwrap().cursor = 2;
        toggle_expand_at_cursor(&mut app, &tx);
        let gen = app.history_probe_gen;
        feed_probed(&mut app, "r0", gen, counts_with_restorable(1));
        assert!(start_undo_at_cursor(&mut app, &tx));
        match &app.state {
            AppState::Undoing { run_id } => {
                assert_eq!(run_id, "r0", "必须撤销光标所在的那条，而不是最新那条");
            }
            other => panic!("应进入 Undoing，实际 {other:?}"),
        }
        if let Some(h) = app.history_undo_thread.take() {
            let _ = h.join();
        }
    }

    #[test]
    fn second_undo_trigger_while_one_is_running_is_merged() {
        // U4：同一行快速连按只启动一次写任务，绝不并发第二个动文件的线程。
        let (mut app, tx, _rx) = app_in_history(2);
        toggle_expand_at_cursor(&mut app, &tx);
        let gen = app.history_probe_gen;
        feed_probed(&mut app, "r1", gen, counts_with_restorable(2));
        assert!(start_undo_at_cursor(&mut app, &tx), "第一次应启动");
        assert!(!start_undo_at_cursor(&mut app, &tx), "在途时第二次必须合并");
        if let Some(h) = app.history_undo_thread.take() {
            let _ = h.join();
        }
    }

    #[test]
    fn undo_completion_captures_the_probe_side_number_before_caches_are_cleared() {
        // R9：落差左值必须在整份重载清空 probes **之前**取走，否则再也算不出来。
        let (mut app, tx, _rx) = app_in_history(2);
        toggle_expand_at_cursor(&mut app, &tx);
        let gen = app.history_probe_gen;
        feed_probed(&mut app, "r1", gen, counts_with_restorable(3));
        // 撤销实际只恢复 1 项、2 项落点已消失。
        feed_undone(&mut app, "r1", UndoReport {
                    counts: RestoreCounts {
                        restored: 1,
                        skipped_trash_missing: 2,
                        total: 3,
                        ..RestoreCounts::default()
                    },
                    no_mapping: false,
                });
        let pending = app.pending_history_undo.as_ref().expect("应记下撤销结果待重载");
        assert_eq!(pending.probed_restorable, Some(3), "落差左值 = 撤销前探测说的 3 项");
        assert_eq!(pending.report.counts.restored, 1);
        assert_eq!(
            pending.probe_execution_gap(),
            Some((3, 1)),
            "界面必须能算出「探测 3 项 vs 实际 1 项」的落差"
        );
        assert!(matches!(app.state, AppState::HistoryLoading), "撤销完成应转入重载");
        assert!(app.history_undo_thread.is_none(), "线程已完成，句柄应释放");
    }

    #[test]
    fn undo_report_survives_the_post_undo_reload_and_reaches_the_view() {
        // 真机抓到的缺陷回归锚：撤销成功 → 整份重载 → 报告必须**出现在新视图上**。
        //
        // 首版把报告存进 `pending_history_undo` 就算完，而 `HistoryView::new` 恒把 `last_undo`
        // 置空，于是文件确实回到了原址、界面却一个字都不说（R8 的计数与 R9 的落差全部消失），
        // 且那个字段还一直挂着不释放。此前的测试只断言"pending 被设上"，压不到交接这一步。
        let (mut app, tx, _rx) = app_in_history(2);
        probe_run(&mut app, &tx, "r1", false);
        let probe_gen = app.history_probe_gen;
        feed_probed(&mut app, "r1", probe_gen, counts_with_restorable(3));
        feed_undone(&mut app, "r1", UndoReport {
                    counts: RestoreCounts {
                        restored: 1,
                        skipped_trash_missing: 2,
                        total: 3,
                        ..RestoreCounts::default()
                    },
                    no_mapping: false,
                });
        assert!(app.pending_history_undo.is_some(), "前置：报告已暂存待重载");

        // 重载（模拟 reload_after_undo 之后新快照到达）。
        let new_gen = app.history_page_gen.wrapping_add(1);
        app.history_page_gen = new_gen;
        handle_history_event(
            &mut app,
            HistoryEvent::Listed { page_gen: new_gen, listing: listing(2), loaded_at: 9_000 },
        );

        let view = app.history.as_ref().expect("重载后应有视图");
        let outcome = view
            .last_undo
            .as_ref()
            .expect("撤销报告必须活过重载并落在新视图上——否则界面永远不显示它");
        assert_eq!(outcome.run_id, "r1");
        assert_eq!(outcome.report.counts.restored, 1);
        assert_eq!(
            outcome.probe_execution_gap(),
            Some((3, 1)),
            "落差也必须一起活过来（R9）"
        );
        assert!(
            app.pending_history_undo.is_none(),
            "交接后暂存位必须清空，否则下一次重载会重复弹同一份报告"
        );
        assert!(view.probes.is_empty(), "探测缓存仍应按 KTD6 整份清空");
    }

    #[test]
    fn undo_reload_clears_every_rows_probe_cache_not_just_the_undone_one() {
        // KTD6：多个 run 可引用同一原址，故失效域是整份快照。
        // 这条钉住"重载后所有行的探测缓存都没了"，而不只是被撤销那一行。
        let (mut app, tx, _rx) = app_in_history(3);
        for id in ["r0", "r1", "r2"] {
            probe_run(&mut app, &tx, id, false);
            let gen = app.history_probe_gen;
            let pg = app.history_page_gen;
            handle_history_event(
                &mut app,
                HistoryEvent::Probed {
                    page_gen: pg,
                    probe_gen: gen,
                    run_id: id.into(),
                    counts: counts_with_restorable(1),
                },
            );
        }
        assert_eq!(app.history.as_ref().unwrap().probes.len(), 3, "前置：三行都有结论");

        // 新快照到达（撤销后的重载）→ 全部 probe 缓存随视图重建而清空。
        let new_gen = app.history_page_gen.wrapping_add(1);
        app.history_page_gen = new_gen;
        handle_history_event(
            &mut app,
            HistoryEvent::Listed { page_gen: new_gen, listing: listing(3), loaded_at: 5_000 },
        );
        assert!(
            app.history.as_ref().unwrap().probes.is_empty(),
            "撤销后整份快照的探测缓存都必须失效——同一原址可出现在多个 run 里"
        );
    }

    #[test]
    fn undo_result_after_leaving_the_page_does_not_rewrite_the_menu() {
        // AE8/R13：用户离开后撤销仍完成，但结果不得进入后续界面。
        let (mut app, _tx, _rx) = app_in_history(2);
        let in_flight = app.history_page_gen;
        app.back_to_menu();

        handle_history_event(
            &mut app,
            HistoryEvent::Undone {
                page_gen: in_flight,
                run_id: "r1".into(),
                report: UndoReport { counts: counts_with_restorable(2), no_mapping: false },
            },
        );
        assert!(matches!(app.state, AppState::Menu), "旧撤销结果不得把界面拉回 History");
        assert!(app.pending_history_undo.is_none(), "也不得留下待重载标记");
        assert!(app.history_undo_thread.is_none(), "句柄仍应被释放（线程确实结束了）");
    }

    #[test]
    fn undo_failure_returns_to_browsing_with_a_reason_instead_of_hanging_in_undoing() {
        let (mut app, _tx, _rx) = app_in_history(2);
        app.state = AppState::Undoing { run_id: "r1".into() };
        let pg = app.history_page_gen;
        handle_history_event(
            &mut app,
            HistoryEvent::UndoFailed {
                page_gen: pg,
                run_id: "r1".into(),
                error: "线程炸了".into(),
            },
        );
        assert!(matches!(app.state, AppState::History), "失败不得停在 Undoing");
        assert!(
            app.status_message.as_deref().is_some_and(|m| m.contains("恢复失败")),
            "必须把失败原因说出来：{:?}",
            app.status_message
        );
    }

    #[test]
    fn empty_report_is_neither_success_nor_failure() {
        // R8：命中但无落点 → 空报告。它既不是"放回了 0 项"的成功，也不是失败。
        let outcome = UndoOutcome {
            run_id: "r1".into(),
            report: UndoReport { counts: RestoreCounts::default(), no_mapping: true },
            probed_restorable: None,
        };
        assert!(outcome.report.no_mapping);
        assert_eq!(
            outcome.probe_execution_gap(),
            None,
            "没有探测左值就没有落差可言，不得拿 0 冒充"
        );
    }

    #[test]
    fn cursor_navigation_clamps_at_both_edges_and_on_empty_list() {
        let (mut app, _tx, _rx) = app_in_history(3);
        cursor_up(&mut app, 5);
        assert_eq!(app.history.as_ref().unwrap().cursor, 0, "首行再上移不得下溢");
        cursor_down(&mut app, 99);
        assert_eq!(app.history.as_ref().unwrap().cursor, 2, "末行再下移不得越界");
        cursor_to_edge(&mut app, true);
        assert_eq!(app.history.as_ref().unwrap().cursor, 0);
        cursor_to_edge(&mut app, false);
        assert_eq!(app.history.as_ref().unwrap().cursor, 2);

        // 空列表：一切归零且不 panic。
        app.history = Some(HistoryView::new(listing(0), 1));
        cursor_down(&mut app, 3);
        cursor_to_edge(&mut app, false);
        assert_eq!(app.history.as_ref().unwrap().cursor, 0);
    }

    #[test]
    fn re_expanding_a_row_reprobes_instead_of_reusing_the_old_conclusion() {
        // R5：「展开行时」探测。收起再展开必须重探——否则详情区那句「此刻的恢复状态」
        // 会挂着一个任意旧的判定，而废纸篓可能早已被清空、原址可能已被重建。
        let (mut app, tx, rx) = app_in_history(2);
        toggle_expand_at_cursor(&mut app, &tx); // 展开 → 探测 A
        let gen_a = app.history_probe_gen;
        let _ = expect_event(&rx);
        feed_probed(&mut app, "r1", gen_a, counts_with_restorable(5));

        toggle_expand_at_cursor(&mut app, &tx); // 收起
        toggle_expand_at_cursor(&mut app, &tx); // 再展开 → 必须发出探测 B
        assert!(
            app.history_probe_gen > gen_a,
            "再次展开必须发出新探测，而不是复用上一次的结论"
        );
        let _ = expect_event(&rx);
        assert_eq!(
            app.history.as_ref().unwrap().probe_of("r1"),
            Some(&ProbeState::Probing),
            "重探期间该行应回到「探测中」，不得继续显示旧结论"
        );
    }

    #[test]
    fn collapsing_drops_the_rows_probe_so_an_in_flight_response_cannot_impersonate_it() {
        // 收起清槽位的三个后果，逐条钉住（跨模型评审发现的两个缺陷合并修在这里）。
        //
        // 原先这条测试断言的是"在途时再展开应合并、不得堆叠"，而那恰好把一个**错误**行为
        // 固化成了护栏：探测 A 可能早已算完、只是还没被主循环消费，于是它随后仍能通过代次
        // 校验、冒充"这一次展开"的结论。现在收起就把槽位连同写回资格一起丢掉。
        let (mut app, tx, rx) = app_in_history(2);

        // 展开 → 探测 A 发出。
        toggle_expand_at_cursor(&mut app, &tx);
        let gen_a = app.history_probe_gen;
        let _ = expect_event(&rx);
        assert_eq!(
            app.history.as_ref().unwrap().probe_of("r1"),
            Some(&ProbeState::Probing)
        );

        // 收起：槽位消失（列表因此不再显示任何结论，R7/时点诚实）。
        toggle_expand_at_cursor(&mut app, &tx);
        assert!(
            app.history.as_ref().unwrap().probe_of("r1").is_none(),
            "收起必须丢掉该行的探测结论，否则折叠行会把时点快照显示成当前承诺"
        );

        // A 迟到回来：槽位已不在 → 无写回资格，不得凭空造出一个结论。
        feed_probed(&mut app, "r1", gen_a, counts_with_restorable(5));
        assert!(
            app.history.as_ref().unwrap().probe_of("r1").is_none(),
            "收起前那次在途探测回来时不得冒充结论"
        );

        // 再展开：必然发出新探测（R5「展开行时」探测）。
        toggle_expand_at_cursor(&mut app, &tx);
        assert!(
            app.history_probe_gen > gen_a,
            "再展开必须重探，而不是复用收起前的结论"
        );
        let _ = expect_event(&rx);
    }

    #[test]
    fn expanding_another_row_implicitly_collapses_the_first_and_drops_its_conclusion() {
        // 第二轮跨模型评审发现：收起有**两条**路径，首版只处理了显式那条。
        //
        // 「展开 A → 得到可放回 N 项 → 展开 B」时 A 被隐式收起，但它的探测槽位留着，而
        // `render_list` 对所有行无条件显示 probe 提示，于是折叠的 A 行继续挂着旧结论；
        // A 的在途探测也仍有写回资格。此前的测试只覆盖"再按一次 Enter 收起 A"。
        let (mut app, tx, rx) = app_in_history(3);

        // 展开 A（显示序 0 = "r2"）并拿到结论。
        toggle_expand_at_cursor(&mut app, &tx);
        let _ = expect_event(&rx);
        let gen_a = app.history_probe_gen;
        feed_probed(&mut app, "r2", gen_a, counts_with_restorable(4));
        assert!(app.history.as_ref().unwrap().probe_of("r2").is_some(), "前置：A 有结论");

        // 移到 B 并展开 → A 被隐式收起。
        cursor_down(&mut app, 1);
        toggle_expand_at_cursor(&mut app, &tx);
        let _ = expect_event(&rx);

        let view = app.history.as_ref().unwrap();
        assert_eq!(view.expanded.as_deref(), Some("r1"), "展开的应是 B");
        assert!(
            view.probe_of("r2").is_none(),
            "隐式收起的 A 必须一并丢掉探测结论——否则折叠的 A 行会继续显示「可放回 4 项」"
        );
        assert!(view.probe_of("r1").is_some(), "B 应处于探测中");

        // A 的迟到响应也不得写回。
        feed_probed(&mut app, "r2", gen_a, counts_with_restorable(9));
        assert!(
            app.history.as_ref().unwrap().probe_of("r2").is_none(),
            "隐式收起后 A 的在途探测回来时不得冒充结论"
        );
    }

    #[test]
    fn only_the_expanded_row_can_hold_a_probe_slot() {
        // 上面那条的不变量形式：任何时刻 probes 里最多只有正在展开的那一行。
        // 这条比逐个场景断言更难被将来的改动绕过——新增任何"展开/收起"路径都要满足它。
        let (mut app, tx, rx) = app_in_history(4);
        for step in 0..4 {
            toggle_expand_at_cursor(&mut app, &tx);
            let _ = expect_event(&rx);
            let view = app.history.as_ref().unwrap();
            let open = view.expanded.clone();
            let keys: Vec<String> = view.probes.keys().cloned().collect();
            assert!(
                keys.len() <= 1,
                "第 {step} 步：probes 里出现了 {} 个槽位 {keys:?}",
                keys.len()
            );
            if let (Some(open), Some(only)) = (open.as_deref(), keys.first()) {
                assert_eq!(only, open, "第 {step} 步：持有槽位的必须是正在展开的那一行");
            }
            cursor_down(&mut app, 1);
        }
    }

    #[test]
    fn toggle_expand_collapses_the_same_row_and_switches_between_rows() {
        let (mut app, tx, _rx) = app_in_history(2);
        toggle_expand_at_cursor(&mut app, &tx);
        assert_eq!(app.history.as_ref().unwrap().expanded.as_deref(), Some("r1"));
        assert!(app.history.as_ref().unwrap().cursor_expanded());
        // 同一行再按 → 收起（且不再发探测）。
        toggle_expand_at_cursor(&mut app, &tx);
        assert!(app.history.as_ref().unwrap().expanded.is_none());
        assert!(!app.history.as_ref().unwrap().cursor_expanded());
        // 换一行展开 → 单展开语义，前一行自动让位。
        cursor_down(&mut app, 1);
        toggle_expand_at_cursor(&mut app, &tx);
        assert_eq!(app.history.as_ref().unwrap().expanded.as_deref(), Some("r0"));
    }

    // ===== U4：真账本 + 真文件的端到端闭环 =====

    #[test]
    fn end_to_end_ledger_probe_undo_reprobe_on_a_real_tempdir() {
        // 计划的 U4 Verification：tempdir 端到端覆盖 账本 → 探测 → 恢复 → 重探。
        // 这里不启动 TUI，但走的是**真** `App` 状态机 + 真后台线程 + 真 `fs::rename`。
        let f = fixture();
        let m1 = mapping(&f.trash, &f.orig, "a.txt");
        let m2 = mapping(&f.trash, &f.orig, "b.txt");
        let mut e = entry("run-e2e", 500, HistoryCommand::Clean);
        e.count = 2;
        e.freed = 2048;
        e.restorable = vec![m1.clone(), m2.clone()];
        write_ledger(&f.ledger, &[e]);

        let (tx, rx) = unbounded();
        let mut app = App::new();
        app.history_ledger = f.ledger.clone();

        // ① 进入 History：真加载。
        enter_history(&mut app, &tx);
        assert!(matches!(app.state, AppState::HistoryLoading));
        let evt = expect_event(&rx);
        handle_history_event(&mut app, evt);
        assert!(matches!(app.state, AppState::History));
        assert_eq!(app.history.as_ref().unwrap().len(), 1, "应加载到那一条记录");
        assert_eq!(app.history.as_ref().unwrap().current_run_id(), Some("run-e2e"));

        // ② 展开 → 真探测（dry-run，不动文件）。
        toggle_expand_at_cursor(&mut app, &tx);
        let evt = expect_event(&rx);
        handle_history_event(&mut app, evt);
        match app.history.as_ref().unwrap().probe_of("run-e2e") {
            Some(ProbeState::Ready(c)) => {
                assert_eq!(c.restored, 2, "两项都应判为此刻可放回");
                assert_eq!(c.total, 2);
            }
            other => panic!("应有就绪的探测结论，实际 {other:?}"),
        }
        assert!(m1.trashed_to.exists(), "探测不得移动文件");
        assert!(!m1.original.exists());

        // ③ 撤销 → 真 rename。
        assert!(start_undo_at_cursor(&mut app, &tx), "展开且确认可放回后应放行");
        assert!(matches!(app.state, AppState::Undoing { .. }));
        let evt = expect_event(&rx);
        handle_history_event(&mut app, evt);
        let pending = app.pending_history_undo.as_ref().expect("应带回撤销报告");
        assert_eq!(pending.report.counts.restored, 2, "两项都应真的放回");
        assert_eq!(pending.probed_restorable, Some(2));
        assert_eq!(pending.probe_execution_gap(), None, "一致时不应报落差");
        assert!(m1.original.exists(), "文件应回到原址");
        assert!(m2.original.exists());
        assert!(!m1.trashed_to.exists(), "废纸篓落点应已移走");

        // ④ 撤销后整份重载 + 重探：同一条现在应被证明「已在原处」。
        refresh_history(&mut app, &tx);
        let evt = expect_event(&rx);
        handle_history_event(&mut app, evt);
        assert!(matches!(app.state, AppState::History));
        assert!(
            app.history.as_ref().unwrap().probes.is_empty(),
            "重载后逐行探测缓存必须已清空"
        );
        probe_run(&mut app, &tx, "run-e2e", true);
        let evt = expect_event(&rx);
        handle_history_event(&mut app, evt);
        match app.history.as_ref().unwrap().probe_of("run-e2e") {
            Some(ProbeState::Ready(c)) => {
                assert_eq!(c.already_at_original, 2, "重探应证明两项已在原处（inode 身份）");
                assert_eq!(c.restored, 0, "已经放回过，此刻没有可再放回的项");
            }
            other => panic!("重探应有结论，实际 {other:?}"),
        }
    }

    #[test]
    fn undoing_one_run_changes_the_physical_verdict_of_another_run_sharing_the_original() {
        // KTD6 的**物理**依据（而非只验缓存被清空）：两个 run 引用同一 `original`。
        // 撤销 A 占住原址后，B 从"可放回"变成"原址被占用"——这就是为什么失效域必须是整份快照。
        let f = fixture();
        let shared_name = "shared.txt";
        // A 的落点。
        let a_map = mapping(&f.trash, &f.orig, shared_name);
        // B 指向**同一原址**，但落点是废纸篓里另一个文件。
        let b_trash = f.trash.join("shared-older.txt");
        fs::write(&b_trash, "older copy").unwrap();
        let b_map = RestoreEntry {
            original: f.orig.join(shared_name),
            trashed_to: b_trash.clone(),
            trashed_ino: fs::symlink_metadata(&b_trash).unwrap().ino(),
        };
        let mut ea = entry("run-a", 100, HistoryCommand::Clean);
        ea.restorable = vec![a_map.clone()];
        let mut eb = entry("run-b", 200, HistoryCommand::Clean);
        eb.restorable = vec![b_map.clone()];
        write_ledger(&f.ledger, &[ea, eb]);

        // 撤销前：两条都判为可放回（原址此刻是空的）。
        assert_eq!(probe_run_at(&f.ledger, "run-a").restored, 1);
        assert_eq!(probe_run_at(&f.ledger, "run-b").restored, 1);

        // 真撤销 A → 原址被 A 占住。
        let report = undo_run_at(&f.ledger, "run-a");
        assert_eq!(report.counts.restored, 1);
        assert!(a_map.original.exists());

        // B 的物理事实变了：现在是「仍在废纸篓但原址被占用」，而不是「可放回」。
        let b_after = probe_run_at(&f.ledger, "run-b");
        assert_eq!(b_after.restored, 0, "撤销 A 之后 B 不再可自动放回");
        assert_eq!(
            b_after.skipped_target_occupied, 1,
            "B 必须落到「原址被占用」这一档——若只刷新被撤销那一行，B 会继续显示撤销前的结论"
        );
        assert!(b_map.trashed_to.exists(), "B 的落点应原封不动留在废纸篓");
    }

    /// 覆盖声明必须覆盖**每一个**命令类型，且不留会被证伪的表述。
    ///
    /// 正向断言压在 `HistoryCommand::ALL` 上而不是复述关键词列表：复述判据的护栏会与判据
    /// 各自漂移，引用同一判据的护栏不会——新增一个变体而忘了改文案时，这条自己会红。
    ///
    /// 极性锚点分两组，缺一不可：
    /// - **不得出现笼统承诺**（补齐前就有这一组）。
    /// - **不得残留补齐前的缺口表述**。这一组是本轮新加的：补齐后「不写入账本」
    ///   「不会出现在这里」变成了谎言，而旧护栏查的是「含卸载」「含分析器」——新文案照样
    ///   含这两个概念（只不过是「记录」而非「不记录」），所以旧护栏对这次反转完全无感。
    ///   这正是本仓「关键词存在测试漏极性」那条学习的病灶，删旧断言之前必须先补上这一组。
    #[test]
    fn coverage_note_covers_every_command_type_and_promises_nothing_universal() {
        let note = LEDGER_COVERAGE_NOTE;
        for cmd in mc_core::history::HistoryCommand::ALL {
            assert!(
                note.contains(cmd.label()),
                "声明必须覆盖类型 `{}`：{note}",
                cmd.label()
            );
        }
        // 记录 ≠ 能放回：本轮唯一剩下的真实边界，不在场这句话就成了笼统承诺。
        assert!(
            note.contains("废纸篓") && note.contains("落点"),
            "必须说清只有移废纸篓且捕获到落点的项才能自动放回：{note}"
        );
        // 极性锚点 1：笼统承诺。
        assert!(!note.contains("所有清理"), "不得承诺「所有清理都会记录」：{note}");
        assert!(!note.contains("都会在此累计"), "不得给出会被证伪的笼统承诺：{note}");
        // 极性锚点 2：补齐前的缺口表述现在是谎言。
        assert!(
            !note.contains("不写入账本"),
            "五类命令现在全都记账，这句话已成谎言：{note}"
        );
        assert!(!note.contains("不会出现在这里"), "同上，缺口表述已失效：{note}");
    }

    /// 补充说明必须说出主声明装不下、但不说就会被证伪的三件事，且不反向承诺跨界面同步。
    #[test]
    fn scope_detail_names_per_surface_semantics_and_the_no_broadcast_boundary() {
        let d = LEDGER_SCOPE_DETAIL;
        assert!(
            d.contains("本体"),
            "必须说清卸载在各面含什么——同一个 uninstall 类型在三面表示不同的东西：{d}"
        );
        assert!(
            d.contains("analyze") && d.contains("从不删除"),
            "必须说清 analyze 来自界面里的删除手势，不是同名子命令：{d}"
        );
        assert!(
            d.contains("整份删除"),
            "产品不提供选择性删除记录，整份删除是用户唯一的补救手段，必须说出来：{d}"
        );
        assert!(
            !d.contains("自动同步") && !d.contains("会同步"),
            "不得反向承诺跨界面同步——放回不通知其他界面：{d}"
        );
    }
}
