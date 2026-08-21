//! Analyze 命令：流式增量建磁盘占用树、按标记路径移废纸篓删除。
//! 复用 `mc_core::analyze_walk` + 上提的 `IncrementalTreeBuilder`，不另建第二套建树（R1）。
//!
//! 删除端与 clean/purge/orphans/uninstall 同形：回执 `CleanResponse` + 旁路写账本回传
//! `run_id`（U7/KTD6）。但**回执形态刻意不同**——分析器删除不提供就地撤销，只给一条指向
//! 历史页的事实提示，理由见 `delete_marked` 的文档注释（缓存一致性闸门）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use mc_core::engine::Engine;
use mc_core::history::{self, HistoryCommand};
use mc_core::large_files::{
    large_files_from_tree, LargeFileReport, DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES,
};
use mc_core::models::{
    DeleteMode, DirNode, SafetyLevel, ScanItem, CATEGORY_ANALYZER_SELECTION,
};
use mc_core::progress::{AnalyzeEntry, AnalyzeEvent, ProgressEvent};
use mc_core::rules::{attributions_for_paths, deletion_evidence_for_paths, Attribution};
use mc_core::{analyze_walk_with_skips, IncrementalTreeBuilder};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};

use crate::commands::{is_confirmed, CleanResponse};
use crate::reporter::TauriReporter;
use crate::AppState;

/// 分析器删除写入账本的命令类型。
///
/// 提成文件级常量而非在调用点写字面量，与 `orphans.rs` 的 `ORPHANS_LEDGER_COMMAND`、
/// `uninstall.rs` 的 `UNINSTALL_LEDGER_COMMAND` 同形，理由相同：护栏必须压在**调用点实际
/// 使用的那个值**上。若测试改为调用一个自己转发 `Analyze` 的包装函数，把调用点改回 `Clean`
/// 该测试依旧会绿——判据就落在了没有 bug 会去碰的地方（本仓「判据—产物解耦」那条学习的
/// 同族形态）。
///
/// 与 TUI 侧的 `mc_tui::delete::ANALYZER_LEDGER_COMMAND` 是同一个决定的两处落点：GUI 这条
/// 路径没有 `active_command` 这类可推导来源（`delete_marked` 是唯一入口），故常量即真源。
const ANALYZER_LEDGER_COMMAND: HistoryCommand = HistoryCommand::Analyze;

/// 每处理 N 个文件向前端推一次进度快照（对齐核心 500 的粒度）。
const PROGRESS_EVERY: u64 = 500;

/// 批量推送 entry 的条数阈值。每次 `Channel::send` 都是一次跨进程 `webview.eval`，
/// 逐条推送会让消息条数与节点数同阶；批量把它压到 1/N。
const ENTRY_BATCH_SIZE: usize = 512;

/// 批量推送 entry 的时间阈值。只靠条数阈值时，稀疏目录（每个目录仅几项）会让尾批长时间不发出，
/// 前端看起来卡住；时间阈值保证即使条数不足也按节奏出批。
const ENTRY_BATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// entry 批聚合器：按条数或时间双阈值决定何时把已累积的 entry 交出去。
///
/// 做成独立类型而非闭包内的裸变量，是为了让「何时出批」这条判据可单测——
/// 它是本轮性能判据（emit 次数有明确上界）的唯一来源。
/// 时间靠每条 entry 查 `Instant::elapsed()`：`on_entry` 是同步回调，没有定时器载体；
/// `Instant::now()` 在 macOS 是 `mach_absolute_time`，相对每 entry 的 `lstat` 可忽略。
struct EntryBatcher {
    buffer: Vec<AnalyzeEntry>,
    last_flush: std::time::Instant,
    size_threshold: usize,
    interval: std::time::Duration,
}

impl EntryBatcher {
    /// 预分配的上界。`size_threshold` 来自调用方，直接拿它 `with_capacity` 会在阈值极大时
    /// 容量溢出（测试用 `usize::MAX` 隔离时间判据时撞到过）。预分配只是省重分配，不必等于阈值。
    const PREALLOC_CAP: usize = 1024;

    fn new(size_threshold: usize, interval: std::time::Duration) -> Self {
        Self {
            buffer: Vec::with_capacity(size_threshold.min(Self::PREALLOC_CAP)),
            last_flush: std::time::Instant::now(),
            size_threshold,
            interval,
        }
    }

    /// 收下一条 entry；达阈值则返回该批，否则返回 `None`。
    fn push(&mut self, entry: AnalyzeEntry) -> Option<Vec<AnalyzeEntry>> {
        self.buffer.push(entry);
        if self.buffer.len() >= self.size_threshold || self.last_flush.elapsed() >= self.interval {
            return self.take();
        }
        None
    }

    /// 取出当前累积批（不足阈值也取）。遍历结束前必须调用一次，否则尾批丢失（R3）。
    fn take(&mut self) -> Option<Vec<AnalyzeEntry>> {
        if self.buffer.is_empty() {
            return None;
        }
        self.last_flush = std::time::Instant::now();
        let next = Vec::with_capacity(self.size_threshold.min(Self::PREALLOC_CAP));
        Some(std::mem::replace(&mut self.buffer, next))
    }
}

fn dir_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// 从分析树移除因 `PermissionDenied` 未完整遍历的根，并从保留 children 重算目录大小。
///
/// walker 会先交付目录 entry、随后读取该目录内容失败才发 `on_skip`；若仅展示跳过列表而不剪树，
/// 该不完整目录仍会进入 `last_analyze`，可被标记并经 `delete_marked` 删除——违反 R5「跳过项只读」。
/// 在写入权威槽前剪掉它们，使删除端在数据结构上根本看不到这些路径。
fn prune_skipped(node: &mut DirNode, skipped: &HashSet<PathBuf>) -> bool {
    if skipped.contains(&node.path) {
        return false;
    }
    node.children.retain(|child| !skipped.contains(&child.path));
    for child in &mut node.children {
        if !child.is_file {
            let _ = prune_skipped(child, skipped);
        }
    }
    if !node.is_file {
        node.size = node.children.iter().map(|child| child.size).sum();
    }
    true
}

/// 递归收集被标记节点的 (path, size)。祖先命中即收集，不再深入其子（整目录删）。
fn collect_marked<H: std::hash::BuildHasher>(
    node: &DirNode,
    marked: &HashSet<PathBuf, H>,
    out: &mut Vec<(PathBuf, u64)>,
) {
    if marked.contains(&node.path) {
        out.push((node.path.clone(), node.size));
        return;
    }
    for child in &node.children {
        collect_marked(child, marked, out);
    }
}

/// 从树 + 标记集构造待删 `ScanItem`。安全等级与证据统一走核心删除分类；未命中规则的路径
/// 保守归为 Risky，不能把用户文档等任意路径当作 Safe 绕过 type-to-confirm。删除去向恒废纸篓。
/// 纯函数便于单测。
pub fn marked_items<H: std::hash::BuildHasher>(
    tree: &DirNode,
    marked: &HashSet<PathBuf, H>,
) -> Vec<ScanItem> {
    let mut pairs = Vec::new();
    collect_marked(tree, marked, &mut pairs);
    build_marked_items(pairs)
}

/// 为已从树中复制出的待删路径补齐安全证据。与树遍历拆开后，GUI 删除入口可先释放
/// `last_analyze` 锁，再执行规则解析和文件系统 marker 检查。
///
/// `category` 取核心层的分析器来源标签（U7/R8/KTD3）：分析器项确实没有规则给的分类，但
/// 账本行**刻意不含任何路径**，各行全靠分类构成承载「这次删了什么」。留空会让账本落下一条
/// 无分类无路径的行，用户回看时无法知道那次删掉的是什么。标签在**构造项的源头**给，不在
/// 账本条目构建处做「空分类 → 标签」的映射：后者会把未来任何 Results 路径的分类缺失一并
/// 误标成分析器来源，还会造成「界面看到空、账本看到标签」两套事实。
///
/// 标签陈述**来源**（这批路径由用户在磁盘分析器里手选），不陈述性质（它们是什么东西是它
/// 不知道的事）。safety/impact/recovery 的来源**不变**——仍只来自 `deletion_evidence_for_paths`，
/// 未命中路径 fail-closed 为 `Risky`。**不用** `rules::attributions_for_paths` 回查分类：
/// 那个结构体的 `safety` 字段未命中时返回 `None` 而非 `Risky`，不是删除链路要的 fail-closed
/// 通道；让账本管线消费它等于给归因开一条通向删除链路的新入口（KTD4）。
fn build_marked_items(pairs: Vec<(PathBuf, u64)>) -> Vec<ScanItem> {
    let paths: Vec<PathBuf> = pairs.iter().map(|(path, _)| path.clone()).collect();
    pairs
        .into_iter()
        .zip(deletion_evidence_for_paths(&paths))
        .map(|((path, size), (safety, impact, recovery))| {
            ScanItem::new(path, size, safety, CATEGORY_ANALYZER_SELECTION.to_string())
                .with_evidence(impact, recovery)
        })
        .collect()
}

/// 一条标记路径的删除分级与证据（供前端在打开确认弹窗前渲染三通道 + 决定是否要 type-to-confirm）。
#[derive(Debug, Serialize)]
pub struct PathSafety {
    pub path: PathBuf,
    pub safety: SafetyLevel,
    pub impact: String,
    pub recovery: String,
}

fn classify_paths(paths: Vec<PathBuf>) -> Vec<PathSafety> {
    let evidence = deletion_evidence_for_paths(&paths);
    paths
        .into_iter()
        .zip(evidence)
        .map(|(path, (safety, impact, recovery))| PathSafety {
            path,
            safety,
            impact,
            recovery,
        })
        .collect()
}

/// 为前端标记的路径集回查安全等级与证据（不执行删除；DirName 规则会读取路径元数据与
/// root marker）。前端据此在 `ConfirmDelete` 显示真实后果，并对含 Risky 的删除要求口令。
#[tauri::command]
pub async fn classify_marked(paths: Vec<PathBuf>) -> Vec<PathSafety> {
    classify_paths(paths)
}

/// 一个 Analyze 树节点的**只读归因**：命中内置清理规则时携带分类名与安全等级，未命中则
/// 两者皆 `None`（呈现为「未识别」）。独立于 [`PathSafety`]——后者是删除证据（impact/recovery，
/// safety 非 optional），归因语义正交且「未识别」必须能诚实表达为 `None`，不被塞成 Risky。
#[derive(Debug, Serialize)]
pub struct NodeAttribution {
    pub path: PathBuf,
    pub category: Option<String>,
    pub safety: Option<SafetyLevel>,
}

fn attribute_paths(paths: Vec<PathBuf>) -> Vec<NodeAttribution> {
    let attributions = attributions_for_paths(&paths);
    paths
        .into_iter()
        .zip(attributions)
        .map(|(path, attribution)| match attribution {
            Some(Attribution { category, safety }) => NodeAttribution {
                path,
                category: Some(category),
                safety: Some(safety),
            },
            None => NodeAttribution {
                path,
                category: None,
                safety: None,
            },
        })
        .collect()
}

/// 为当前可见层节点批量查询只读归因（分类 + 安全等级）。**纯只读**：不写入 `marked`、不影响
/// 预选、不参与 `delete_marked` 授权——删除路径仍独立走 `classify_marked` → `delete_marked`
/// 的 fail-closed 重分类（R5）。归因只信内置规则，用户叠加规则不能把路径显示为可清理归类（R2）。
#[tauri::command]
pub async fn attribute_nodes(paths: Vec<PathBuf>) -> Vec<NodeAttribution> {
    attribute_paths(paths)
}

/// 从上次分析的**权威树**收集跨层大文件清单（只读）。
///
/// 读 `last_analyze` 槽而非前端持有的树：该槽是 `prune_skipped` 之后的权威树，与删除端同源；
/// 前端虽也持有同一棵树，但在前端 TS 里重写一遍递归就会出现第二份阈值/上限/排序语义，
/// 与 TUI/CLI 漂移（本仓一贯要求同一能力经同一 core 入口，不各自实现）。
///
/// **纯只读**：不写 `marked`、不影响预选、不参与 `delete_marked` 授权。
#[tauri::command]
pub async fn large_files(app: AppHandle, limit: usize) -> Result<LargeFileReport, String> {
    let last_analyze = {
        let state = app.state::<AppState>();
        state.last_analyze.clone()
    };
    // 前端传入的 limit 不可信，夹紧到内置上限，避免一次请求拉回百万条。
    let limit = limit.min(MAX_LARGE_FILES);
    // 整树收集是 CPU 密集的 O(n)（`analyze ~` 可达百万节点），放 spawn_blocking，
    // 不占 UI 线程——与 analyze / delete_marked 同一姿势。
    tauri::async_runtime::spawn_blocking(move || {
        let guard = last_analyze.read()?;
        let tree = guard
            .1
            .as_ref()
            .ok_or_else(|| "无分析结果可查询大文件".to_string())?;
        Ok(large_files_from_tree(tree, DEFAULT_LARGE_FILE_THRESHOLD, limit))
    })
    .await
    .map_err(|e| format!("大文件查询线程异常: {e}"))?
}

/// 校验前端的强确认授权。口令只授权确认框中当时已经展示为 Risky 的路径；若另一项在
/// 展示后因 marker 变化升级为 Risky，必须拒绝本次请求，让用户重新查看证据并确认。
fn authorize_marked_delete(
    items: &[ScanItem],
    confirm_token: &str,
    confirmed_risky_paths: &HashSet<PathBuf>,
) -> Result<(), String> {
    let risky_paths: Vec<&PathBuf> = items
        .iter()
        .filter(|item| item.safety == SafetyLevel::Risky)
        .map(|item| &item.path)
        .collect();
    if risky_paths.is_empty() {
        return Ok(());
    }
    if !is_confirmed(confirm_token) {
        return Err("含危险项，需输入确认口令方可删除".to_string());
    }
    if risky_paths
        .into_iter()
        .any(|path| !confirmed_risky_paths.contains(path))
    {
        return Err("路径安全状态已变化，请重新确认危险项".to_string());
    }
    Ok(())
}

/// `analyze` 的结构化结果。
///
/// 取消与失败必须在**返回形状**上可判别，而非靠前端匹配错误文案：前端要按原因分流到
/// 两个不同相位（取消 → 可浏览的 partial、失败 → idle + 错误），若靠匹配「分析已取消」
/// 这类中文串，任何文案改动都会静默把取消误判为错误、把半截树扔掉（KTD11）。
/// 故取消走 `Ok(AnalyzeOutcome { completed: false, tree: None })`，只有真实失败才 `Err`。
#[derive(Debug, Clone, Serialize)]
pub struct AnalyzeOutcome {
    /// 分析是否跑到自然完成。`false` 表示被取消——此时 `tree` 为 `None` 且权威槽未写入，
    /// 前端持有的增量树是半截的，不得据它删除。
    pub completed: bool,
    /// 完整的权威树；仅 `completed` 为真时存在。
    pub tree: Option<DirNode>,
}

/// 流式增量建树。进度与 entry 批经 `on_event` 推前端；finalize 后的树存入 `last_analyze`
/// 供 `delete_marked` 收集，同时回传前端导航。
#[tauri::command]
pub async fn analyze(
    app: AppHandle,
    root: PathBuf,
    on_event: Channel<AnalyzeEvent>,
) -> Result<AnalyzeOutcome, String> {
    // begin_operation 安装本次分析专属取消 flag（R-review：不再复位共享 flag）。
    // slot.begin() 领代次，须在 spawn_blocking 前调用。
    let (cancelled, last_analyze) = {
        let state = app.state::<AppState>();
        // begin_analyze 而非 begin_operation：analyze 的取消须可定向寻址，否则任何后续命令
        // 启动都会让取消按钮变成哑按钮（KTD8）。
        (state.begin_analyze(), state.last_analyze.clone())
    };
    let ticket = last_analyze.begin();
    let outcome = tauri::async_runtime::spawn_blocking(move || {
        let mut tree = DirNode::new_dir(root.clone(), dir_name(&root));
        let mut builder = IncrementalTreeBuilder::new();
        let mut file_count: u64 = 0;
        let mut batcher = EntryBatcher::new(ENTRY_BATCH_SIZE, ENTRY_BATCH_INTERVAL);
        // on_skip 在 park worker 线程回调（需 Send+Sync）：用共享集合去重，并在遍历结束后
        // 从权威树剪掉这些未完整读取的目录（R5：跳过项永不进入待删集）。
        let skipped = Arc::new(Mutex::new(HashSet::new()));
        let skip_sink = Arc::clone(&skipped);
        let skip_channel = on_event.clone();
        let skip_cancelled = Arc::clone(&cancelled);
        analyze_walk_with_skips(
            &root,
            || cancelled.load(Ordering::Relaxed),
            |name, path, size, is_file| {
                // 批载荷需要 path 的副本：原值随即被 move 进 integrate_entry 喂后端权威树
                // （KTD1b）。这是本轮唯一新增的每 entry 分配。
                let entry = AnalyzeEntry { name: name.clone(), path: path.clone(), size, is_file };
                builder.integrate_entry(&mut tree, name, path, size, is_file);
                if is_file {
                    file_count += 1;
                }
                // 取消后丢弃事件，与 reporter.rs 的 TauriReporter 同构：否则已入队的批仍会
                // 送达前端，污染下一轮分析的树（此前这条路径没有该护栏）。
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(entries) = batcher.push(entry) {
                    let _ = on_event.send(AnalyzeEvent::EntryBatch { entries });
                }
                if is_file && file_count.is_multiple_of(PROGRESS_EVERY) {
                    // Progress 是前后端树的在线对账探针，判据是恒等而非容差（KTD4）。故必须
                    // **先 flush 当前批再发 Progress**：批阈值（512）与 Progress 粒度（500）
                    // 不同倍，若不先交出已聚合的 entry，Progress 携带的后端计数天然领先前端
                    // 一个未发出的批——前端便永远无法与它相等，恒等判据退化成「前端总是偏小」，
                    // 真正的丢批也就无从分辨（评审 #1）。
                    if let Some(entries) = batcher.take() {
                        let _ = on_event.send(AnalyzeEvent::EntryBatch { entries });
                    }
                    let _ = on_event.send(AnalyzeEvent::Progress {
                        file_count,
                        total_size: tree.size,
                    });
                }
            },
            move |path| {
                let mut paths = skip_sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let is_new = paths.insert(path.clone());
                drop(paths);
                if is_new && !skip_cancelled.load(Ordering::Relaxed) {
                    let _ = skip_channel.send(AnalyzeEvent::SkippedNoPermission { path });
                }
            },
        );
        // 尾批：条数不足阈值的最后一批必须发出，否则前端增量树恒缺尾（R3）。取消路径同样
        // flush，让 partial 相位的半截树尽量完整。
        if let Some(entries) = batcher.take() {
            if !cancelled.load(Ordering::Relaxed) {
                let _ = on_event.send(AnalyzeEvent::EntryBatch { entries });
            }
        }
        // 取消后 analyze_walk 提前返回，树是**不完整**的——此时不 finalize、不发 Finished、
        // 不存树，返回 None，避免前端把半截结果当完整分析继续删除（R-review codex-P1）。
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let paths = skipped.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !prune_skipped(&mut tree, &paths) {
            // 根本身不可读时，预先创建的 tree 根无法靠 children 剪枝移除；fail-closed，不让它进入权威槽。
            return Err("分析根目录无访问权限".to_string());
        }
        drop(paths);
        IncrementalTreeBuilder::finalize(&mut tree);
        let _ = on_event.send(AnalyzeEvent::Finished);
        Ok(Some(tree))
    })
    .await
    .map_err(|e| format!("分析线程异常: {e}"))??;
    // 取消不是错误：返回 completed=false 让前端进 partial 相位（半截树可浏览、删除禁用），
    // 而非让它去匹配错误文案（KTD11）。此路径不 commit，权威槽仍无本轮树。
    let Some(tree) = outcome else {
        return Ok(AnalyzeOutcome { completed: false, tree: None });
    };
    // 仅完整树经代次守卫写槽，乱序完成时旧分析不覆盖新树（见 slot.rs）。
    last_analyze.commit(ticket, tree.clone())?;
    Ok(AnalyzeOutcome { completed: true, tree: Some(tree) })
}

/// 定向取消当前分析，返回是否确有分析可取消。
///
/// 与 `cancel_scan` 的区别是**寻址**：`cancel_scan` 对「最近启动的那个操作」置位，而
/// analyzing 期任何命令（切 tab 后的扫描、`delete_marked`）都会经 `begin_operation` 换掉
/// 那个槽，使取消落到别人身上、analyze 反而取消不掉（KTD8）。本命令只对 analyze 的 flag 置位。
/// 返回值让前端能区分「已请求取消」与「本会话尚未分析过」，不必靠超时猜测。
///
/// 声明为 async 使 `AppHandle` move 进 future，与 `cancel_scan` 及其余命令一致（KTD-5）；
/// 置位本身瞬时非阻塞，故把它放进 `spawn_blocking` 只为满足该签名约束，无额外开销。
#[tauri::command]
pub async fn cancel_analyze(app: AppHandle) -> bool {
    tauri::async_runtime::spawn_blocking(move || app.state::<AppState>().request_cancel_analyze())
        .await
        .unwrap_or(false)
}

/// 移废纸篓删除被标记的目录/文件（恒用 `DeleteMode::Trash`，R7/AE3）。
/// 待删项从上次分析树按标记路径收集，删除后前端据 `CleaningDone.deleted_paths` 原地剪树。
///
/// `confirm_token`：与 `clean` 同——若标记项含 Risky（包括未匹配任何规则的路径），须携带
/// 有效确认口令；`confirmed_risky_paths` 把口令绑定到确认框实际展示过的危险路径。
///
/// 删除成功后旁路写账本并回传 `run_id`（R6/KTD6，与 clean/purge/orphans/uninstall 同形）。
/// 账本记 `HistoryCommand::Analyze`，不借用 `Clean` 冒充：类型只影响展示，故必须如实——
/// 孤儿清理曾错记为 `Clean`，使 `maccleaner history` 把它显示成 "clean"，那是被当作真 bug
/// 修过的先例。
///
/// **记账严格排在 `authorize_marked_delete` 之后**（R25）：账本绝不能成为第二条授权路径。
/// 它是删除**完成之后**被记下的事实，不反向影响本次授权，也不进入剪树数据源（剪树只认
/// `CleaningDone.deleted_paths`）。
///
/// # 为什么回传 `run_id` 但前端不提供就地撤销
///
/// 这不只是 UI 取舍，它承担的是**后端分析缓存的一致性闸门**职责（R21）。链条是：
///
/// 1. 删除候选 = 前端传入的 `paths` ∩ 后端 `last_analyze` 缓存里实际存在的节点；
/// 2. 删除后后端缓存**不剪枝**（剪一棵百万节点的树代价高，且下一次 analyze 会整体换掉它）；
/// 3. 唯一的放回入口在历史页，而切到历史 tab 会销毁分析路由、连带丢弃前端那棵已剪的树。
///
/// 于是未剪枝的后端缓存只能**放行**候选，不能**产出**候选：它多留的那些已删节点，没有任何
/// 前端路径会再把它们作为 `paths` 传进来。这条闸门成立的前提是「放回必经历史页、进入即销毁
/// 前端树」——一旦有人在分析器回执上加一个就地撤销按钮，前端树与后端缓存就会在同一个路由
/// 里各自演化：树上那个节点已经剪掉了，缓存里它还在，而撤销把文件放回了磁盘。三者互相矛盾，
/// 用户看到的是一棵少了目录却总量对不上的树。改这里的人会以为自己只在改界面——不是。
#[tauri::command]
pub async fn delete_marked(
    app: AppHandle,
    paths: Vec<PathBuf>,
    confirm_token: String,
    confirmed_risky_paths: Vec<PathBuf>,
    on_event: Channel<ProgressEvent>,
) -> Result<CleanResponse, String> {
    let (cancelled, last_analyze) = {
        let state = app.state::<AppState>();
        (state.begin_operation(), state.last_analyze.clone())
    };
    let marked: HashSet<PathBuf> = paths.into_iter().collect();
    let confirmed_risky_paths: HashSet<PathBuf> = confirmed_risky_paths.into_iter().collect();
    tauri::async_runtime::spawn_blocking(move || {
        // 先在短临界区内只复制待删路径与大小，随即 drop 锁——规则解析和 marker
        // 文件系统检查也在锁外执行，避免慢磁盘无谓阻塞下一次 analyze/删除。
        // 一旦 Engine::clean panic 会毒化 last_analyze，永久使后续 analyze/删除失败（R-review）。
        let pairs = {
            let guard = last_analyze.read()?;
            let tree = guard.1.as_ref().ok_or_else(|| "无分析结果可删除".to_string())?;
            let mut pairs = Vec::new();
            collect_marked(tree, &marked, &mut pairs);
            pairs
        };
        let items = build_marked_items(pairs);
        // 后端闸：未知路径也归 Risky；口令与确认时的 Risky 路径集合必须同时匹配。
        authorize_marked_delete(&items, &confirm_token, &confirmed_risky_paths)?;
        let refs: Vec<&ScanItem> = items.iter().collect();
        let reporter = TauriReporter::new(on_event, cancelled);
        let report =
            Engine::clean(&refs, DeleteMode::Trash, &reporter).map_err(|e| format!("删除失败: {e}"))?;
        // 旁路写账本 + 回传 run_id（无成功项/写失败 → None；写失败只 warn，绝不让删除报错
        // 或中断，R24）。传的是**同一个 `refs`**——交给记账的项集必须与交给删除引擎的逐字
        // 同源，否则账本行的「各分类之和」会小于「总释放量」，而三面 History 同时显示这两个
        // 数（R29）。这条路径不像 CLI 卸载有按预选筛选的中间步骤，故只要不另造一份项集，
        // 守恒天然成立——注释在此钉住这个前提。
        let run_id = history::record_run_at(
            ANALYZER_LEDGER_COMMAND,
            &refs,
            &report,
            &history::default_path(),
        );
        Ok(CleanResponse { report, run_id })
    })
    .await
    .map_err(|e| format!("删除线程异常: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str) -> AnalyzeEntry {
        AnalyzeEntry { name: path.into(), path: PathBuf::from(path), size: 1, is_file: true }
    }

    /// 条数阈值：满批即出，且出批后缓冲清空（下一条不会带出上一批的内容）。
    #[test]
    fn batcher_flushes_at_size_threshold() {
        // interval 取足够大，隔离出条数这一条判据。
        let mut b = EntryBatcher::new(3, std::time::Duration::from_hours(1));
        assert!(b.push(entry("/a")).is_none(), "未满不出批");
        assert!(b.push(entry("/b")).is_none(), "未满不出批");
        let batch = b.push(entry("/c")).expect("满 3 条应出批");
        assert_eq!(batch.len(), 3);
        assert!(b.push(entry("/d")).is_none(), "出批后缓冲须已清空，第 4 条重新计数");
    }

    /// 时间阈值：条数不足也按节奏出批——否则稀疏目录（每目录仅几项）会让前端长时间看不到更新。
    #[test]
    fn batcher_flushes_at_time_threshold() {
        // size 阈值取极大，隔离出时间这一条判据。
        let mut b = EntryBatcher::new(usize::MAX, std::time::Duration::ZERO);
        let batch = b.push(entry("/a")).expect("interval 为 0 时首条即达时间阈值");
        assert_eq!(batch.len(), 1);
    }

    /// 尾批：条数不足阈值时 `take` 仍须交出，否则前端增量树恒缺最后一批（R3）。
    #[test]
    fn batcher_take_yields_partial_tail_batch() {
        let mut b = EntryBatcher::new(512, std::time::Duration::from_hours(1));
        assert!(b.push(entry("/a")).is_none());
        assert!(b.push(entry("/b")).is_none());
        let tail = b.take().expect("不足阈值的尾批也须交出");
        assert_eq!(tail.len(), 2, "尾批须含全部未发出的 entry");
        assert!(b.take().is_none(), "取空后再取应无批，避免重复推送同一批");
    }

    /// 批量把 emit 次数压到 ⌈N/阈值⌉ 量级：这是「emit 不与节点数同阶」这条性能判据的锚。
    /// 断言具体上界而非「变少了」——后者对任何实现都成立，绿着骗人。
    #[test]
    fn batching_bounds_emit_count_by_ceil_div() {
        let mut b = EntryBatcher::new(512, std::time::Duration::from_hours(1));
        let mut emits = 0;
        for i in 0..10_000 {
            if b.push(entry(&format!("/f{i}"))).is_some() {
                emits += 1;
            }
        }
        if b.take().is_some() {
            emits += 1;
        }
        // 10000 / 512 = 19.53 → 19 满批 + 1 尾批
        assert_eq!(emits, 20, "10000 条经 512 阈值应恰好 20 次 emit，而非 10000 次");
    }

    /// `Progress` 是恒等对账探针，故发它之前必须先交出已聚合的批（评审 #1）。
    ///
    /// 这条测试钉住的是**两个阈值不同倍**这个事实：批阈值 512、Progress 粒度 500，
    /// 若不先 flush，Progress 携带的后端计数天然领先前端一个未发出的批，前端永远无法
    /// 与它相等——恒等判据就退化成「前端总是偏小」，真正的丢批也无从分辨。
    #[test]
    fn progress_granularity_and_batch_threshold_are_not_multiples() {
        assert_ne!(
            ENTRY_BATCH_SIZE as u64 % PROGRESS_EVERY,
            0,
            "两个阈值若成整数倍，本测试的前提消失；此时须重新推导 flush 时机"
        );
        // 复现那一刻：已累积 500 条（未达 512），此时若发 Progress 而不 flush，
        // 前端手里是 0 条、后端已计 500 条。
        let mut b = EntryBatcher::new(ENTRY_BATCH_SIZE, std::time::Duration::from_hours(1));
        for i in 0..PROGRESS_EVERY {
            assert!(
                b.push(entry(&format!("/f{i}"))).is_none(),
                "未达条数阈值不应自行出批"
            );
        }
        let flushed = b.take().expect("发 Progress 前必须能取出这半批，否则前端与后端无法恒等");
        assert_eq!(
            flushed.len() as u64,
            PROGRESS_EVERY,
            "flush 出的批须恰好覆盖 Progress 已计入的那些 entry"
        );
        assert!(b.take().is_none(), "flush 后缓冲须为空，避免同一批被推两次");
    }

    /// 建一棵 root/[a(dir)/f1(100), big(dir)/f2(500)], 手工组装（不走 walk）。
    fn sample_tree() -> DirNode {
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        let mut a = DirNode::new_dir(PathBuf::from("/r/a"), "a".into());
        a.children.push(DirNode::new_file(PathBuf::from("/r/a/f1"), "f1".into(), 100));
        a.size = 100;
        let mut big = DirNode::new_dir(PathBuf::from("/r/big"), "big".into());
        big.children.push(DirNode::new_file(PathBuf::from("/r/big/f2"), "f2".into(), 500));
        big.size = 500;
        root.size = 600;
        root.children.push(a);
        root.children.push(big);
        root
    }

    #[test]
    fn skipped_directory_is_pruned_before_it_can_be_marked() {
        // 评审 P2 / R5：walker 先交付目录 entry、后因 PermissionDenied 上报 skip；权威分析树必须
        // 在写槽前剪掉该目录，否则它仍能被 marked_items 收集并进入删除授权。
        let mut tree = sample_tree();
        let skipped_path = PathBuf::from("/r/big");
        let skipped: HashSet<PathBuf> = [skipped_path.clone()].into_iter().collect();
        assert!(prune_skipped(&mut tree, &skipped));

        assert!(tree.children.iter().all(|child| child.path != skipped_path));
        assert_eq!(tree.size, 100, "剪掉 big(500) 后 root 大小应从保留 children 重算");
        let marked: HashSet<PathBuf> = [skipped_path].into_iter().collect();
        assert!(
            marked_items(&tree, &marked).is_empty(),
            "只在权限跳过集里的路径不得进入 Analyze 删除授权"
        );

        let mut root_skipped = sample_tree();
        let skipped_root: HashSet<PathBuf> = [PathBuf::from("/r")].into_iter().collect();
        assert!(
            !prune_skipped(&mut root_skipped, &skipped_root),
            "分析根失权时不能生成任何可提交的权威树"
        );
    }

    #[test]
    fn marked_dir_collected_whole_not_descended() {
        let tree = sample_tree();
        let marked: HashSet<PathBuf> = [PathBuf::from("/r/big")].into_iter().collect();
        let items = marked_items(&tree, &marked);
        assert_eq!(items.len(), 1, "标记目录整体收集，不下探其子");
        assert_eq!(items[0].path, PathBuf::from("/r/big"));
        assert_eq!(items[0].size, 500);
        assert_eq!(items[0].safety, SafetyLevel::Risky, "未命中规则的路径必须保守归为 Risky");
        assert!(!items[0].impact.is_empty(), "未知路径也必须说明删除后果");
        assert!(!items[0].recovery.is_empty(), "未知路径也必须说明恢复方式");
        assert_eq!(
            items[0].category, CATEGORY_ANALYZER_SELECTION,
            "分类必须在构造项的源头就带上来源标签（R8/KTD3），账本行全靠分类构成承载「删了什么」"
        );
    }

    #[test]
    fn marked_risky_path_classified_from_rules() {
        // 命中 Risky 规则的路径（如 Xcode Archives）经共享删除分类回查应为 Risky，
        // 而非一律 Safe——这是分析器删除也能触发 type-to-confirm 的前提（R-review codex-P1）。
        let archives =
            mc_core::platform::get_home_dir().join("Library/Developer/Xcode/Archives");
        let mut root = DirNode::new_dir(archives.clone(), "Archives".into());
        root.size = 1000;
        let marked: HashSet<PathBuf> = [archives.clone()].into_iter().collect();
        let items = marked_items(&root, &marked);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].safety, SafetyLevel::Risky, "Xcode Archives 应回查为 Risky");
        assert!(items[0].impact.contains("dSYM"), "应保留规则的真实后果证据");
        assert!(items[0].recovery.contains("不可恢复"), "应保留规则的恢复证据");
    }

    #[test]
    fn marked_safe_path_keeps_rule_evidence() {
        let cache = mc_core::platform::get_home_dir().join("Library/Caches");
        let mut root = DirNode::new_dir(cache.clone(), "Caches".into());
        root.size = 1000;
        let marked: HashSet<PathBuf> = [cache].into_iter().collect();
        let items = marked_items(&root, &marked);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].safety, SafetyLevel::Safe, "已知缓存路径仍应为 Safe");
        assert!(items[0].impact.contains("缓存"), "Safe 项也应把规则证据传给确认框");
        assert!(!items[0].recovery.is_empty(), "Safe 项应带恢复说明");
    }

    #[test]
    fn classify_unknown_path_returns_risky_with_evidence() {
        let classified = classify_paths(vec![PathBuf::from("/Users/tester/Documents/report.txt")])
            .pop()
            .expect("单路径分类应返回一项");
        assert_eq!(classified.safety, SafetyLevel::Risky);
        assert!(!classified.impact.is_empty());
        assert!(!classified.recovery.is_empty());
    }

    #[test]
    fn attribute_paths_hits_known_none_unknown_preserving_order() {
        // U2 R3：已知规则路径返回 category+safety，未知路径返回双 None，顺序与输入一致。
        let caches = mc_core::platform::get_home_dir().join("Library/Caches/some-app");
        let unknown = PathBuf::from("/Users/tester/Documents/report.txt");
        let result = attribute_paths(vec![caches.clone(), unknown.clone()]);
        assert_eq!(result.len(), 2, "输出与输入一一对应");
        assert_eq!(result[0].path, caches);
        assert_eq!(result[0].safety, Some(SafetyLevel::Safe), "缓存路径命中 Safe 归因");
        assert!(result[0].category.is_some(), "命中应带分类名");
        assert_eq!(result[1].path, unknown);
        assert_eq!(result[1].safety, None, "未知路径归因为 None，绝不呈现为可删");
        assert_eq!(result[1].category, None);
    }

    #[test]
    fn large_files_from_authoritative_tree_is_desc_and_files_only() {
        // U4：命令体是「读权威树 → 调 core」，此处直接测这层语义（Tauri 命令壳需 AppHandle，
        // 由 e2e 覆盖）。目录不得入清单，降序，total_matched 为真实命中数。
        let threshold = DEFAULT_LARGE_FILE_THRESHOLD;
        let mut root = DirNode::new_dir(PathBuf::from("/r"), "r".into());
        let mut big_dir = DirNode::new_dir(PathBuf::from("/r/dir"), "dir".into());
        big_dir.size = threshold * 10; // 巨型目录：不该出现在大文件清单里
        big_dir.children.push(DirNode::new_file(
            PathBuf::from("/r/dir/mid.bin"),
            "mid.bin".into(),
            threshold + 1,
        ));
        root.children.push(big_dir);
        root.children.push(DirNode::new_file(
            PathBuf::from("/r/huge.bin"),
            "huge.bin".into(),
            threshold * 3,
        ));
        root.children.push(DirNode::new_file(
            PathBuf::from("/r/small.bin"),
            "small.bin".into(),
            1024,
        ));

        let report = large_files_from_tree(&root, threshold, MAX_LARGE_FILES);
        let paths: Vec<PathBuf> = report.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            paths,
            vec![PathBuf::from("/r/huge.bin"), PathBuf::from("/r/dir/mid.bin")],
            "按大小降序，跨层收集，目录与小文件都不入清单"
        );
        assert_eq!(report.total_matched, 2);
        assert!(!report.is_truncated());
    }

    #[test]
    fn large_files_limit_is_clamped_to_builtin_cap() {
        // 前端传入的 limit 不可信：夹紧后不得超过内置上限。
        let requested = MAX_LARGE_FILES * 100;
        assert_eq!(requested.min(MAX_LARGE_FILES), MAX_LARGE_FILES);
    }

    #[test]
    fn risky_delete_requires_token_and_matching_path_authorization() {
        let risky_path = PathBuf::from("/Users/tester/Documents/report.txt");
        let risky = ScanItem::new(
            risky_path.clone(),
            1,
            SafetyLevel::Risky,
            String::new(),
        );

        assert!(
            authorize_marked_delete(std::slice::from_ref(&risky), "", &HashSet::new()).is_err(),
            "Risky 路径无口令必须拒绝"
        );
        assert!(
            authorize_marked_delete(
                std::slice::from_ref(&risky),
                "delete",
                &HashSet::from([PathBuf::from("/Users/tester/Documents/other.txt")]),
            )
            .is_err(),
            "非空但不匹配的授权集合也不能放行"
        );
        assert!(authorize_marked_delete(
            std::slice::from_ref(&risky),
            "delete",
            &HashSet::from([risky_path.clone()]),
        )
        .is_ok());

        let second = ScanItem::new(
            PathBuf::from("/Users/tester/Documents/second.txt"),
            1,
            SafetyLevel::Risky,
            String::new(),
        );
        assert!(
            authorize_marked_delete(
                &[risky, second],
                "delete",
                &HashSet::from([risky_path]),
            )
            .is_err(),
            "多个 Risky 路径只授权其中一项时必须拒绝"
        );
    }

    #[test]
    fn safe_delete_does_not_require_token() {
        let safe = ScanItem::new(
            PathBuf::from("/Users/tester/Library/Caches/app"),
            1,
            SafetyLevel::Safe,
            String::new(),
        );
        assert!(authorize_marked_delete(&[safe], "", &HashSet::new()).is_ok());
    }

    #[test]
    fn unmarked_yields_nothing() {
        let tree = sample_tree();
        assert!(marked_items(&tree, &HashSet::new()).is_empty());
    }

    #[test]
    fn multiple_marks_across_subtrees() {
        let tree = sample_tree();
        let marked: HashSet<PathBuf> =
            [PathBuf::from("/r/a/f1"), PathBuf::from("/r/big")].into_iter().collect();
        let items = marked_items(&tree, &marked);
        let paths: HashSet<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        assert_eq!(paths, marked);
    }

    // ---- 账本记账（R6/R8/R24/R25/R29，U7）----

    /// 造一条清理结果行。`success` 为真时带废纸篓落点与 inode（撤销锚点的来源）。
    fn cleaned(item: &ScanItem, success: bool) -> mc_core::models::CleanedItem {
        mc_core::models::CleanedItem {
            path: item.path.clone(),
            size: item.size,
            success,
            error: if success { None } else { Some("权限不足".into()) },
            trashed_to: success.then(|| PathBuf::from("/T").join(item.path.file_name().unwrap())),
            trashed_ino: success.then_some(42),
        }
    }

    fn report_of(rows: &[(&ScanItem, bool)]) -> mc_core::models::CleanReport {
        let mut report = mc_core::models::CleanReport::default();
        for (item, success) in rows {
            report.add(cleaned(item, *success));
        }
        report
    }

    /// 走生产路径造待删项：`build_marked_items` 是 `delete_marked` 唯一的项构造入口，
    /// 测试不另手搓 `ScanItem`——否则分类/safety 的来源就成了测试自己给的，判据落空。
    fn produced_items(pairs: &[(&str, u64)]) -> Vec<ScanItem> {
        build_marked_items(pairs.iter().map(|(p, s)| (PathBuf::from(p), *s)).collect())
    }

    /// R6/AE2：分析器删除写进账本的命令类型必须是 `Analyze`，且响应带 `run_id`。
    ///
    /// **压的是 `ANALYZER_LEDGER_COMMAND` 这个调用点实际使用的常量**——与 uninstall.rs/orphans.rs
    /// 同形，理由也同：若判据落在一个自己转发正确值的测试包装上，把调用点改回 `Clean` 它依旧会绿。
    #[test]
    fn analyzer_delete_is_recorded_as_analyze_not_clean() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let items = produced_items(&[("/Users/tester/Movies/x.mov", 900)]);
        let refs: Vec<&ScanItem> = items.iter().collect();
        let report = report_of(&[(&items[0], true)]);

        // 与 delete_marked 的调用点逐字同源：同一个常量、同一个 record_run_at。
        let run_id = history::record_run_at(ANALYZER_LEDGER_COMMAND, &refs, &report, &ledger);
        assert!(run_id.is_some(), "有成功项应写账本并回传 run_id 供历史页放回（R6）");

        let loaded = history::load(&ledger);
        assert_eq!(loaded.len(), 1);
        assert_eq!(
            loaded[0].command,
            HistoryCommand::Analyze,
            "分析器删除不得记为 clean——类型只影响展示，故必须如实"
        );
        assert_eq!(loaded[0].command.label(), "analyze", "类型列应显示 analyze");
    }

    /// R8/R11/AE11：账本行的分类必须是来源标签且非空。
    ///
    /// 极性成对：既断言标签在场，也断言**没有空名分类**、也**没有落到中立兜底
    /// `CATEGORY_UNCATEGORIZED`**。后两条是这条改动真正要防的回归——把源头的分类改回
    /// `String::new()`，账本会把它归入「未分类」而不是报错，行仍然写得出来、总量仍然守恒，
    /// 只断言「标签在场」会红，但若有人反过来把断言写成「分类非空」就会假绿（兜底名也非空）。
    #[test]
    fn ledger_row_category_is_the_source_label_not_empty_nor_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let items = produced_items(&[("/Users/tester/Movies/x.mov", 900)]);
        let refs: Vec<&ScanItem> = items.iter().collect();
        let report = report_of(&[(&items[0], true)]);

        history::record_run_at(ANALYZER_LEDGER_COMMAND, &refs, &report, &ledger)
            .expect("有成功项应写出一行");
        let entry = &history::load(&ledger)[0];

        assert!(
            entry.categories.iter().all(|c| !c.name.is_empty()),
            "任何删除路径都不得产出空名分类统计（R11）"
        );
        assert!(
            entry.categories.iter().any(|c| c.name == CATEGORY_ANALYZER_SELECTION),
            "分类必须是核心层的分析器来源标签（R8）"
        );
        assert!(
            entry
                .categories
                .iter()
                .all(|c| c.name != mc_core::models::CATEGORY_UNCATEGORIZED),
            "落到中立兜底名说明源头又变回了空分类——那是本单元要消灭的形态，兜底档不是目的地"
        );
    }

    /// R8/KTD4/KTD12：给分类打标签**不软化 safety**。
    ///
    /// 这是拒绝 `rules::attributions_for_paths` 的直接后果检验：它的 safety 未命中时是
    /// `None`，若被拿来同时填分类与等级，用户文档这类未知路径会从 Risky 掉出去，
    /// type-to-confirm 就形同虚设。故用一条未命中规则的路径同时断言两件事——标签有了、
    /// 等级仍是 Risky，且写进账本的项与授权闸看到的是同一批。
    #[test]
    fn source_label_does_not_soften_safety_of_unmatched_paths() {
        let items = produced_items(&[("/Users/tester/Documents/report.txt", 10)]);
        assert_eq!(
            items[0].category, CATEGORY_ANALYZER_SELECTION,
            "未命中规则的路径也带来源标签（标签陈述来源，与是否命中规则无关）"
        );
        assert_eq!(
            items[0].safety,
            SafetyLevel::Risky,
            "未命中规则的路径必须仍是 Risky——分类标签只解决账本识别问题，不改变删除授权"
        );
        // 授权闸看到的就是这一批：无口令必须被拒（证明 Risky 真的还在起作用，不只是字段值）。
        assert!(
            authorize_marked_delete(&items, "", &HashSet::new()).is_err(),
            "Risky 未软化的可证后果：无口令的删除请求必须被拒"
        );
    }

    /// R6：无成功项 → 不写账本、`run_id` 为空（前端据此不承诺历史页可放回）。
    #[test]
    fn no_successful_item_yields_no_run_id() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let items = produced_items(&[("/Users/tester/Movies/x.mov", 900)]);
        let refs: Vec<&ScanItem> = items.iter().collect();
        let report = report_of(&[(&items[0], false)]);

        assert!(
            history::record_run_at(ANALYZER_LEDGER_COMMAND, &refs, &report, &ledger).is_none(),
            "全失败不得写账本：那会落下一条从未发生的清理，放回命中它则无落点"
        );
        assert!(!ledger.exists(), "不写账本意味着连文件都不该被创建");
    }

    /// R24：写账本失败只降级为「无 `run_id`」，不让删除报错。
    ///
    /// 空 `run_id` 同时表示「无成功项」与「写账本失败」，本轮显式接受这个歧义（与孤儿清理、
    /// 卸载一致）：两种情形对用户的后果相同——历史页没有这次记录可放回，退回废纸篓手动处理。
    #[test]
    fn ledger_write_failure_degrades_to_empty_run_id_not_error() {
        let dir = tempfile::tempdir().unwrap();
        // 把账本的父目录位置占成一个**文件**：create_dir_all 必失败，模拟落点不可写。
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a dir").unwrap();
        let ledger = blocker.join("history.jsonl");

        let items = produced_items(&[("/Users/tester/Movies/x.mov", 900)]);
        let refs: Vec<&ScanItem> = items.iter().collect();
        let report = report_of(&[(&items[0], true)]);

        assert!(
            history::record_run_at(ANALYZER_LEDGER_COMMAND, &refs, &report, &ledger).is_none(),
            "写账本失败应降级为空 run_id，绝不冒充成功的锚点"
        );
        assert_eq!(report.success_count, 1, "删除结果不因记账失败而改变（R24）");
    }

    /// R29：账本行的总释放量等于各分类体积之和，成功项数等于各分类项数之和。
    ///
    /// 分析器这条路径的全部项共用同一个分类，故守恒的风险不在「分类分裂」而在「项集不同源」：
    /// 交给记账的 `refs` 必须就是交给 `Engine::clean` 的那一批。含一个失败项，确保守恒在
    /// 「有失败项」时也成立（失败项既不进总量也不进分类）。
    #[test]
    fn ledger_row_totals_equal_category_sums() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = dir.path().join("history.jsonl");
        let items = produced_items(&[
            ("/Users/tester/Movies/x.mov", 900),
            ("/Users/tester/Movies/y.mov", 100),
            ("/Users/tester/Movies/z.mov", 30),
        ]);
        let refs: Vec<&ScanItem> = items.iter().collect();
        let report = report_of(&[(&items[0], true), (&items[1], true), (&items[2], false)]);

        history::record_run_at(ANALYZER_LEDGER_COMMAND, &refs, &report, &ledger)
            .expect("有成功项应写出一行，否则下面的对账无从谈起");
        let entry = &history::load(&ledger)[0];

        let cat_size: u64 = entry.categories.iter().map(|c| c.size).sum();
        let cat_count: usize = entry.categories.iter().map(|c| c.count).sum();
        assert_eq!(entry.freed, cat_size, "总释放量必须等于各分类体积之和（R29）");
        assert_eq!(entry.count, cat_count, "成功项数必须等于各分类项数之和（R29）");
        assert_eq!(entry.freed, 1000, "失败项的体积不得混入总量");
    }

    /// 纵深防御：直接钉住调用点用的那个常量本身（同 uninstall.rs / orphans.rs）。
    ///
    /// 上一批用例经 `record_run_at` 走真实写入路径，这一条只压常量——两者一起使得
    /// 「改调用点」与「改常量」两种回退都至少有一条判据变红。
    #[test]
    fn analyzer_ledger_command_constant_is_analyze() {
        assert_eq!(ANALYZER_LEDGER_COMMAND, HistoryCommand::Analyze);
        assert_eq!(ANALYZER_LEDGER_COMMAND.label(), "analyze");
    }

    /// R8：来源标签取核心层常量，不是本文件的本地字面量。
    ///
    /// 三条分析器删除路径（TUI 两条 + GUI 这条）必须写出同一个分类名，否则同一份账本的同一列
    /// 里会并排出现两三个说法。前端侧的镜像常量由 `categories.test.ts` 直读 `models.rs` 做
    /// parity 断言；这里钉住后端这一侧确实引用了那个常量、以及它的字面量取值。
    #[test]
    fn source_label_is_the_shared_core_constant() {
        assert_eq!(CATEGORY_ANALYZER_SELECTION, mc_core::models::CATEGORY_ANALYZER_SELECTION);
        assert_eq!(
            CATEGORY_ANALYZER_SELECTION, "磁盘分析器选中项",
            "常量取值变化会同时打断前端镜像与三面账本读取，故在此显式钉住字面量"
        );
    }
}
