use crate::models::{CategoryGroup, SafetyLevel, ScanItem, ScanResult};
use crate::park_walk::{park_walk, prefetch_sizes};
use crate::progress::{ProgressEvent, ProgressReporter};
use crate::rules::{
    clean_rules, matches_root_markers, purge_rules, user_rules, CleanRule, PathPattern, RootMarker,
};
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 需要在遍历时跳过的目录名（通用）
const SKIP_DIRS: &[&str] = &[".git", ".Spotlight-V100", ".fseventsd"];

/// purge 模式额外跳过的目录（不可能包含开发产物的大目录）
const PURGE_SKIP_DIRS: &[&str] = &[
    ".git",
    ".Spotlight-V100",
    ".fseventsd",
    "Library",
    "Applications",
    ".Trash",
    "Pictures",
    "Music",
    "Movies",
];

#[cfg(target_os = "macos")]
const WALK_THREADS: usize = 3;
#[cfg(not(target_os = "macos"))]
const WALK_THREADS: usize = 0;

/// 带预取 metadata 的 walker `类型别名：client_state` 存储文件大小 Option<u64>
pub type MetaWalkDir = jwalk::WalkDirGeneric<((), Option<u64>)>;

/// 主遍历并行度：默认 macOS 3 线程、其他平台 jwalk 默认池；
/// `MC_WALK_THREADS` 环境变量可在运行时覆盖（用于阶段 A 的线程数↔速度测量与阶段 C 调参，
/// 见 plan 009 U1/KTD1）。缺省时行为与改动前完全一致。
fn walk_parallelism() -> jwalk::Parallelism {
    let threads = std::env::var("MC_WALK_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(WALK_THREADS);
    if threads == 0 {
        jwalk::Parallelism::RayonDefaultPool { busy_timeout: std::time::Duration::from_secs(1) }
    } else {
        jwalk::Parallelism::RayonNewPool(threads)
    }
}

/// 并行 walk 的后端选择（issue #20 / plan 010）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WalkEngine {
    /// jwalk 0.8.1 自旋式并行。
    Jwalk,
    /// 自写 park 式阻塞 work-queue（空闲挂起，0 CPU）。见 `crate::park_walk`。
    Park,
}

/// 全部并行遍历默认 park：保留并行 I/O，同时避免 jwalk 消费端自旋。
const DEFAULT_WALK_ENGINE: WalkEngine = WalkEngine::Park;

/// 解析遍历引擎配置：合法环境值显式覆盖，未设或非法值回到默认。
///
/// 拆成纯函数便于测试，避免并行测试修改进程级环境变量导致串扰。
fn select_walk_engine(value: Option<&str>) -> WalkEngine {
    match value {
        Some("park") => WalkEngine::Park,
        Some("jwalk") => WalkEngine::Jwalk,
        _ => DEFAULT_WALK_ENGINE,
    }
}

/// `MC_WALK_ENGINE=park|jwalk` 可显式覆盖；未设或非法值默认 park。
fn walk_engine() -> WalkEngine {
    select_walk_engine(std::env::var("MC_WALK_ENGINE").ok().as_deref())
}

/// park 引擎 worker 数：`MC_WALK_THREADS`（≥1）覆盖，缺省 3（对齐 macOS 下 jwalk 默认并行度）。
/// park worker 空闲挂起、不自旋，故线程数只影响 I/O 重叠度而非 CPU 自旋（与 jwalk 关键区别）。
fn park_threads() -> usize {
    std::env::var("MC_WALK_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(3)
}

/// 磁盘分析（analyze）全树遍历：保持原三参数公共契约；不关心权限跳过的 CLI/TUI 继续用此入口。
pub fn analyze_walk<X, C>(root: &Path, is_cancelled: X, on_entry: C)
where
    X: Fn() -> bool,
    C: FnMut(String, PathBuf, u64, bool),
{
    analyze_walk_with_engine(root, walk_engine(), is_cancelled, on_entry, |_| {});
}

/// 同 [`analyze_walk`]，并在读目录遇 `PermissionDenied` 时调用 `on_skip(path)`（#23 GUI 分析入口对齐）。
/// 只有权限类升此回调——其它 IO 错误保持旧有静默跳过。park 分支在 worker 线程回调，
/// 故 `on_skip` 需 `Send + Sync`；jwalk 分支在消费线程回调。
pub fn analyze_walk_with_skips<X, C, S>(
    root: &Path,
    is_cancelled: X,
    on_entry: C,
    on_skip: S,
) where
    X: Fn() -> bool,
    C: FnMut(String, PathBuf, u64, bool),
    S: Fn(PathBuf) + Send + Sync,
{
    analyze_walk_with_engine(root, walk_engine(), is_cancelled, on_entry, on_skip);
}

/// 可注入引擎的遍历内核：产品入口由环境变量选引擎，测试直接传枚举，避免并发改进程环境变量。
fn analyze_walk_with_engine<X, C, S>(
    root: &Path,
    engine: WalkEngine,
    is_cancelled: X,
    mut on_entry: C,
    on_skip: S,
) where
    X: Fn() -> bool,
    C: FnMut(String, PathBuf, u64, bool),
    S: Fn(PathBuf) + Send + Sync,
{
    let file_name = |path: &Path| {
        path.file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    };
    match engine {
        WalkEngine::Jwalk => {
            let walker = create_walker(root).process_read_dir(|_d, _p, _s, children| {
                prefetch_metadata(children);
            });
            for result in walker {
                if is_cancelled() {
                    break;
                }
                // jwalk 把「读某目录内容失败」暴露在该目录 entry 的 read_children_error 字段
                // （不作为迭代 Err 交付）——仅 PermissionDenied 升 on_skip，其它错误静默跳过。
                let entry = match result {
                    Ok(entry) => entry,
                    Err(err) => {
                        // 根 metadata / 目录迭代 / file_type 失败可能直接作为迭代 Err 交付；
                        // jwalk 与 park 必须同样上报其中的 PermissionDenied（评审 #1）。
                        if jwalk_is_permission_denied(&err) {
                            if let Some(path) = err.path() {
                                on_skip(path.to_path_buf());
                            }
                        }
                        continue;
                    }
                };
                if entry
                    .read_children_error
                    .as_ref()
                    .is_some_and(jwalk_is_permission_denied)
                {
                    on_skip(entry.path());
                }
                let path = entry.path();
                if path == root {
                    continue; // 跳过根自身（jwalk 把根作为顶层 entry 上报）
                }
                let is_file = !entry.file_type().is_dir();
                let size = if is_file { entry.client_state.unwrap_or(0) } else { 0 };
                on_entry(file_name(&path), path, size, is_file);
            }
        }
        WalkEngine::Park => {
            park_walk(
                root,
                park_threads(),
                |children| prefetch_sizes(children),
                // 仅 PermissionDenied 升 on_skip（#23 分流，同 jwalk 分支与 emit_park_permission_denied）：
                |p, err| {
                    if err.kind() == std::io::ErrorKind::PermissionDenied {
                        on_skip(p.to_path_buf());
                    }
                },
                is_cancelled,
                |e| {
                    if e.path == root {
                        return; // 跳过根自身（park 同样把根作为 entry 交付）
                    }
                    on_entry(file_name(&e.path), e.path, e.size, !e.is_dir);
                },
            );
        }
    }
}

/// 创建带正确并行度配置的 walker（返回类型支持 `client_state` 预取）
///
/// 注意：此函数不设置 `process_read_dir`，调用方需自行设置并在回调中调用
/// `prefetch_metadata` 来预取文件大小。这是因为 `process_read_dir` 是替换型 API，
/// 后调用会覆盖前调用。
pub fn create_walker(path: &Path) -> MetaWalkDir {
    MetaWalkDir::new(path)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(walk_parallelism())
}

/// `dir_size` 专用 walker：**串行**遍历（`Parallelism::Serial`），并行度完全由外层
/// `dir_size_pool` 的 `par_iter` 提供。
///
/// 消除嵌套线程池 churn（plan 009 U6/KTD2）：改前 `dir_size` 走 `create_walker`→
/// `RayonNewPool(3)`，而它本身又在 4 线程池的 `par_iter` 内被调用——每个匹配目录都
/// `ThreadPoolBuilder::build()` 新建一个 3 线程池、用完即销毁（jwalk 0.8.1 `RayonNewPool`
/// 语义 = 每 walker 建全新池不复用），峰值 ~16 walker 线程 + 反复建池/销毁开销，是 macOS
/// 下扫描 CPU 被放大的真凶。串行 walker 把总线程数收敛到外层池的线程数（默认 4），
/// 不再有内层池。选串行而非 `RayonExistingPool` 复用同池，是为规避"同池嵌套消费"的
/// 潜在 self-lock（外层 `par_iter` 线程阻塞读 walk 结果、而 walk 又需同池线程产出）。
fn create_walker_serial(path: &Path) -> MetaWalkDir {
    MetaWalkDir::new(path)
        .skip_hidden(false)
        .follow_links(false)
        .parallelism(jwalk::Parallelism::Serial)
}

/// 在 `process_read_dir` 回调中预取每个条目的 metadata，将文件大小存入 `client_state`。
/// 在 rayon 工作线程上执行，消费端可零成本读取 `entry.client_state`。
pub fn prefetch_metadata(
    children: &mut Vec<jwalk::Result<jwalk::DirEntry<((), Option<u64>)>>>,
) {
    for dir_entry in children.iter_mut().flatten() {
        if !dir_entry.file_type.is_dir() {
            dir_entry.client_state =
                dir_entry.metadata().map(|m| m.len()).ok();
        }
    }
}

/// 规则派生的每项元数据，随扫描在各中间集合间流转（避免多元组膨胀）。
#[derive(Clone)]
struct Meta {
    safety: SafetyLevel,
    category: String,
    impact: String,
    recovery: String,
    preselect: bool,
}

impl Meta {
    fn from_rule(rule: &CleanRule) -> Self {
        Self {
            safety: rule.safety,
            category: rule.category.clone(),
            impact: rule.impact.clone(),
            recovery: rule.recovery.clone(),
            preselect: rule.preselect,
        }
    }

    fn into_item(self, path: PathBuf, size: u64) -> ScanItem {
        ScanItem::new(path, size, self.safety, self.category)
            .with_evidence(self.impact, self.recovery)
            .with_preselect(self.preselect)
    }

    fn found(&self, path: PathBuf, size: u64) -> ProgressEvent {
        ProgressEvent::Found {
            category: self.category.clone(),
            path,
            size,
            safety: self.safety,
            impact: self.impact.clone(),
            recovery: self.recovery.clone(),
            preselect: self.preselect,
        }
    }
}

/// clean 扫描中一个根路径及其被包含的子规则（最长前缀归类的候选）。
struct RootEntry {
    path: PathBuf,
    meta: Meta,
    children: Vec<(PathBuf, Meta)>,
}

/// clean 单根遍历的消费端：把「最长前缀归类 + 流式 delta 上报」从遍历后端解耦，
/// 供 jwalk（in-order 迭代）与 park（完成序批交付）**两路共用同一份逻辑**，避免分叉。
///
/// 只接收**文件** entry（目录在两路各自过滤掉），故交付顺序不影响结果（各文件独立归类、
/// size 累加到基路径）。承接 plan 009 R4 的流式聚合不变式（键 = 删除粒度的 `PathBuf`）。
struct CleanRootSink<'a> {
    root: &'a RootEntry,
    reporter: &'a dyn ProgressReporter,
    base_meta: &'a HashMap<PathBuf, Meta>,
    category_map: &'a mut HashMap<String, Vec<ScanItem>>,
    size_by_base: HashMap<PathBuf, u64>,
    emitted_by_base: HashMap<PathBuf, u64>,
    batch_count: usize,
    /// 达到某个 200-批时观测到取消——jwalk 路径据此 break；park 路径由引擎自身中止。
    cancelled: bool,
}

impl<'a> CleanRootSink<'a> {
    fn new(
        root: &'a RootEntry,
        reporter: &'a dyn ProgressReporter,
        base_meta: &'a HashMap<PathBuf, Meta>,
        category_map: &'a mut HashMap<String, Vec<ScanItem>>,
    ) -> Self {
        Self {
            root,
            reporter,
            base_meta,
            category_map,
            size_by_base: HashMap::new(),
            emitted_by_base: HashMap::new(),
            batch_count: 0,
            cancelled: false,
        }
    }

    /// 归类单个文件并累加大小；每 200 个触发一次流式 delta flush（让 TUI 边扫边填充）。
    fn push_file(&mut self, path: PathBuf, size: u64) {
        self.batch_count += 1;

        // 最长前缀匹配：文件归入最具体的子规则（连同其基路径），否则归入根规则。
        // size 累加到**基路径**而非分类名——流式 Found 才能挂在真实子路径上（P0）。
        let (base, meta) = self
            .root
            .children
            .iter()
            .rev()
            .find(|(child_path, _)| path.starts_with(child_path))
            .map_or_else(|| (&self.root.path, &self.root.meta), |(p, m)| (p, m));

        *self.size_by_base.entry(base.clone()).or_insert(0) += size;

        let item = meta.clone().into_item(path.clone(), size);
        self.category_map
            .entry(item.category.clone())
            .or_default()
            .push(item);

        if self.batch_count.is_multiple_of(200) {
            if self.reporter.is_cancelled() {
                self.cancelled = true;
                return;
            }
            self.reporter.on_event(ProgressEvent::Scanning { path });
            flush_base_deltas(
                self.reporter,
                &self.size_by_base,
                &mut self.emitted_by_base,
                self.base_meta,
            );
        }
    }

    /// 收尾：上报剩余增量（不足 200 的尾巴）。
    fn finish(&mut self) {
        flush_base_deltas(
            self.reporter,
            &self.size_by_base,
            &mut self.emitted_by_base,
            self.base_meta,
        );
    }
}

/// purge 剪枝判定：`name` 命中某条 `DirName` 规则且满足项目根守卫时，记录 `(path, meta)`
/// 到 `matched` 并返回 `true`（应剪枝、不深入其子树）。jwalk 与 park 两路共用。
fn purge_try_match(
    name: &str,
    entry_path: &Path,
    dirname_rules: &[(String, Vec<RootMarker>, Meta)],
    matched: &Mutex<Vec<(PathBuf, Meta)>>,
) -> bool {
    for (dir_name, markers, meta) in dirname_rules {
        if name == dir_name.as_str() {
            // 项目根守卫：不满足标记则跳过此规则（如无 Cargo.toml 的 target），消除误报。
            if !matches_root_markers(markers, entry_path) {
                continue;
            }
            if let Ok(mut dirs) = matched.lock() {
                dirs.push((entry_path.to_path_buf(), meta.clone()));
            }
            return true;
        }
    }
    false
}

pub struct Scanner;

impl Scanner {
    /// 使用 clean 规则扫描（用于 `maccleaner clean` 命令）
    pub fn scan_clean(reporter: &dyn ProgressReporter) -> anyhow::Result<ScanResult> {
        // 内置 clean 规则 + 用户叠加规则。scan_with_rules 只处理 Exact 模式，用户规则里的
        // DirName 模式在此被自然忽略（属 purge 语义）。user_rules() 已优雅降级：文件不存在/
        // 读失败/门禁不过均返回空。
        let mut rules = clean_rules();
        rules.extend(user_rules());
        Self::scan_with_rules(&rules, reporter)
    }

    /// 使用 purge 规则扫描指定目录（用于 `maccleaner purge` 命令）
    pub fn scan_purge(
        base_path: &Path,
        reporter: &dyn ProgressReporter,
    ) -> anyhow::Result<ScanResult> {
        // 内置 purge 规则 + 用户叠加规则。scan_purge_dir 按 DirName 剪枝，并处理落在 base_path
        // 之内的 Exact 路径（见 scan_purge_dir 内 exact_entries）——用户规则的 Exact 模式仅当目标
        // 恰在 purge 的 base 下才命中，base 之外不参与。user_rules() 已优雅降级。
        let mut rules = purge_rules();
        rules.extend(user_rules());
        Self::scan_purge_dir(base_path, &rules, reporter)
    }

    /// 按 Exact 规则扫描：合并重叠路径后遍历，每个文件只计入最具体的匹配规则
    fn scan_with_rules(
        rules: &[CleanRule],
        reporter: &dyn ProgressReporter,
    ) -> anyhow::Result<ScanResult> {
        let mut category_map: HashMap<String, Vec<ScanItem>> = HashMap::new();

        // 收集所有 (path, meta) 并按路径排序（短路径优先）
        let mut all_paths: Vec<(PathBuf, Meta)> = Vec::new();
        for rule in rules {
            for pattern in &rule.patterns {
                if let PathPattern::Exact(base) = pattern {
                    if base.exists() {
                        all_paths.push((base.clone(), Meta::from_rule(rule)));
                    }
                }
            }
        }
        all_paths.sort_by(|a, b| a.0.cmp(&b.0));

        // 识别根路径（不被其他路径包含的路径）
        // 对于被包含的路径，记录为子规则（RootEntry 定义已上移到模块级，供 CleanRootSink 引用）
        let mut roots: Vec<RootEntry> = Vec::new();
        for (path, meta) in &all_paths {
            let is_child = roots.iter_mut().any(|root| {
                if path.starts_with(&root.path) && path != &root.path {
                    root.children.push((path.clone(), meta.clone()));
                    true
                } else {
                    false
                }
            });
            if !is_child {
                roots.push(RootEntry {
                    path: path.clone(),
                    meta: meta.clone(),
                    children: Vec::new(),
                });
            }
        }

        let root_count = roots.len();
        // 遍历每个根路径
        for (root_idx, root) in roots.iter().enumerate() {
            if reporter.is_cancelled() {
                break;
            }

            reporter.on_event(ProgressEvent::RuleProgress {
                current: root_idx + 1,
                total: root_count,
                name: root.meta.category.clone(),
            });
            reporter.on_event(ProgressEvent::Scanning {
                path: root.path.clone(),
            });

            // 预计算本根下各**匹配基路径**的 meta，用于流式上报 Found。
            // 键必须是删除粒度的键（路径 PathBuf），不能是展示粒度的键（分类名）——
            // 否则同根下的子规则（如"浏览器缓存"，其基路径是 ~/Library/Caches/Google/Chrome）
            // 会顶着根路径 emit，导致 TUI 出现两个同 PathBuf 的条目、勾选耦合、计数失真（P0）。
            let mut base_meta: HashMap<PathBuf, Meta> = HashMap::new();
            base_meta.insert(root.path.clone(), root.meta.clone());
            for (child_path, m) in &root.children {
                base_meta.insert(child_path.clone(), m.clone());
            }

            // 归类 + 流式上报逻辑收敛到 CleanRootSink，jwalk / park 两路共用同一份。
            let mut sink = CleanRootSink::new(root, reporter, &base_meta, &mut category_map);

            match walk_engine() {
                WalkEngine::Jwalk => {
                    let walker = create_walker(&root.path).process_read_dir(
                        |_depth, _path, _state, children| {
                            children.retain(|entry| {
                                if let Ok(ref e) = entry {
                                    if e.file_type().is_dir() {
                                        let name = e.file_name().to_string_lossy();
                                        return !SKIP_DIRS.contains(&name.as_ref());
                                    }
                                }
                                true
                            });
                            prefetch_metadata(children);
                        },
                    );
                    for entry in walker {
                        let entry = match entry {
                            Ok(e) => e,
                            Err(err) => {
                                // 权限跳过升为结构化事件（#23）：只有 PermissionDenied 才进「需授权」区，
                                // 其它 IO 错误仍静默跳过（不误报成缺授权）。
                                emit_if_permission_denied(reporter, &err);
                                continue;
                            }
                        };
                        // jwalk 不把"目录读不进去"作为 Err yield：不可读目录本身作为 Ok 条目返回，
                        // 读子项失败挂在其 read_children_error 上。故权限跳过要从这里取（#23）。
                        if let Some(err) = &entry.read_children_error {
                            emit_if_permission_denied(reporter, err);
                        }
                        if entry.file_type().is_dir() {
                            continue;
                        }
                        sink.push_file(entry.path(), entry.client_state.unwrap_or(0));
                        if sink.cancelled {
                            break;
                        }
                    }
                }
                WalkEngine::Park => {
                    // park 按完成序批交付；文件独立归类，顺序无关。取消由引擎内部中止。
                    park_walk(
                        &root.path,
                        park_threads(),
                        |children| {
                            children.retain(|c| {
                                !(c.is_dir && SKIP_DIRS.contains(&c.file_name().as_ref()))
                            });
                            prefetch_sizes(children);
                        },
                        // 权限跳过（#23）：park 读目录失败时回调，仅 PermissionDenied 升结构化事件。
                        |p, err| emit_park_permission_denied(reporter, p, err),
                        || reporter.is_cancelled(),
                        |e| {
                            if !e.is_dir {
                                sink.push_file(e.path, e.size);
                            }
                        },
                    );
                }
            }

            sink.finish();
        }

        let result = build_scan_result(category_map, reporter);
        Ok(result)
    }

    /// 按 `DirName` 规则扫描：单遍遍历，就地累加匹配目录的大小
    fn scan_purge_dir(
        base_path: &Path,
        rules: &[CleanRule],
        reporter: &dyn ProgressReporter,
    ) -> anyhow::Result<ScanResult> {
        let mut category_map: HashMap<String, Vec<ScanItem>> = HashMap::new();

        if !base_path.exists() {
            reporter.on_event(ProgressEvent::Complete);
            return Ok(ScanResult::default());
        }

        reporter.on_event(ProgressEvent::Scanning {
            path: base_path.to_path_buf(),
        });

        let dirname_rules: Vec<(String, Vec<RootMarker>, Meta)> = rules
            .iter()
            .flat_map(|rule| {
                let meta = Meta::from_rule(rule);
                let markers = rule.root_markers.clone();
                rule.patterns.iter().filter_map(move |p| {
                    if let PathPattern::DirName(name) = p {
                        Some((name.clone(), markers.clone(), meta.clone()))
                    } else {
                        None
                    }
                })
            })
            .collect();

        // Exact 规则（如 DerivedData）单独处理——并行计算各路径大小
        let exact_entries: Vec<(PathBuf, Meta)> = rules
            .iter()
            .flat_map(|rule| {
                let meta = Meta::from_rule(rule);
                rule.patterns.iter().filter_map(move |p| {
                    if let PathPattern::Exact(exact_path) = p {
                        if exact_path.exists() && exact_path.starts_with(base_path) {
                            return Some((exact_path.clone(), meta.clone()));
                        }
                    }
                    None
                })
            })
            .collect();

        let dir_size_pool = build_dir_size_pool();

        // Exact 路径（如 Xcode DerivedData）体积可达数十 GB，其 dir_size 单个就要数秒。
        // 在并行 map 内：开算前报 Scanning(当前路径)、算完报 Found，避免这段静默造成
        // "扫描中: ~ + 长时间无反应"的冻结感。
        let exact_results: Vec<(PathBuf, u64, Meta)> =
            dir_size_pool.install(|| {
                exact_entries
                    .par_iter()
                    .map(|(path, meta)| {
                        if reporter.is_cancelled() {
                            return (path.clone(), 0, meta.clone());
                        }
                        reporter.on_event(ProgressEvent::Scanning { path: path.clone() });
                        let size = dir_size(path, reporter);
                        reporter.on_event(meta.found(path.clone(), size));
                        (path.clone(), size, meta.clone())
                    })
                    .collect()
            });

        for (path, size, meta) in exact_results {
            let category = meta.category.clone();
            let item = meta.into_item(path, size);
            category_map.entry(category).or_default().push(item);
        }

        // 剪枝遍历：匹配到目录名后立即剪枝（不进入子树），收集匹配路径
        // 遍历完成后再并行计算各目录大小
        let matched_dirs: Arc<Mutex<Vec<(PathBuf, Meta)>>> =
            Arc::new(Mutex::new(Vec::new()));

        let dirname_rules_arc = Arc::new(dirname_rules);

        // 剪枝遍历（剪枝后只触碰非匹配目录）：命中目录名 + 守卫即收集并剪枝。
        // 遍历整棵树可能耗时数秒——期间周期性上报当前目录，否则界面像卡死（对齐 Analyze）。
        // 匹配判定收敛到 purge_try_match，jwalk / park 两路共用；结果与遍历顺序无关。
        match walk_engine() {
            WalkEngine::Jwalk => {
                let matched_clone = matched_dirs.clone();
                let dirname_clone = dirname_rules_arc.clone();
                let walker = create_walker(base_path).process_read_dir(
                    move |_depth, _path, _state, children| {
                        children.retain(|entry| {
                            if let Ok(ref e) = entry {
                                if e.file_type().is_dir() {
                                    let name = e.file_name().to_string_lossy();
                                    if PURGE_SKIP_DIRS.contains(&name.as_ref()) {
                                        return false;
                                    }
                                    if purge_try_match(
                                        &name,
                                        &e.path(),
                                        &dirname_clone,
                                        &matched_clone,
                                    ) {
                                        return false; // 剪枝：不进入匹配的目录子树
                                    }
                                }
                            }
                            true
                        });
                    },
                );
                let mut walked: u64 = 0;
                for entry in walker {
                    if reporter.is_cancelled() {
                        break;
                    }
                    match entry {
                        Ok(e) => {
                            // 不可读目录作为 Ok 返回、错误挂在 read_children_error 上（见 scan_with_rules 注释）。
                            if let Some(err) = &e.read_children_error {
                                emit_if_permission_denied(reporter, err);
                            }
                            if e.file_type().is_dir() {
                                walked += 1;
                                if walked.is_multiple_of(48) {
                                    reporter.on_event(ProgressEvent::Scanning { path: e.path() });
                                }
                            }
                        }
                        // 权限跳过升为结构化事件（#23，仅 PermissionDenied）。
                        Err(err) => emit_if_permission_denied(reporter, &err),
                    }
                }
            }
            WalkEngine::Park => {
                let mut walked: u64 = 0;
                park_walk(
                    base_path,
                    park_threads(),
                    |children| {
                        children.retain(|c| {
                            if c.is_dir {
                                let name = c.file_name();
                                if PURGE_SKIP_DIRS.contains(&name.as_ref()) {
                                    return false;
                                }
                                if purge_try_match(
                                    &name,
                                    &c.path,
                                    &dirname_rules_arc,
                                    &matched_dirs,
                                ) {
                                    return false; // 剪枝
                                }
                            }
                            true
                        });
                    },
                    // 权限跳过（#23）：park 读目录失败时回调，仅 PermissionDenied 升结构化事件。
                    |p, err| emit_park_permission_denied(reporter, p, err),
                    || reporter.is_cancelled(),
                    |e| {
                        if e.is_dir {
                            walked += 1;
                            if walked.is_multiple_of(48) {
                                reporter.on_event(ProgressEvent::Scanning { path: e.path });
                            }
                        }
                    },
                );
            }
        }

        // 并行计算各匹配目录的大小。这是 Purge 最耗时的相位（大目录可达上百秒）——
        // 因此在并行 map 内**边算边流式 emit Found**，让 TUI 逐个填充列表、found 计数
        // 实时增长，而非静默上百秒后一次性爆出（对齐 Analyze 的实时反馈）。
        let dirs = Arc::try_unwrap(matched_dirs).map_or_else(|arc| arc.lock().unwrap().clone(), |mutex| mutex.into_inner().unwrap_or_default());

        let dir_sizes: Vec<(PathBuf, u64, Meta)> =
            dir_size_pool.install(|| {
                dirs.par_iter()
                    .map(|(path, meta)| {
                        if reporter.is_cancelled() {
                            return (path.clone(), 0, meta.clone());
                        }
                        let size = dir_size(path, reporter);
                        // 每算完一个目录立刻上报，供 TUI 增量渲染
                        reporter.on_event(meta.found(path.clone(), size));
                        (path.clone(), size, meta.clone())
                    })
                    .collect()
            });

        // 汇总用于返回值（CLI 路径）；Found 已在并行阶段发过，此处不再重复 emit
        for (path, size, meta) in dir_sizes {
            let category = meta.category.clone();
            let item = meta.into_item(path, size);
            category_map.entry(category).or_default().push(item);
        }

        let result = build_scan_result(category_map, reporter);
        Ok(result)
    }
}

/// 将 `category_map` 转换为 ScanResult，并报告进度
fn build_scan_result(
    category_map: HashMap<String, Vec<ScanItem>>,
    reporter: &dyn ProgressReporter,
) -> ScanResult {
    let mut categories: Vec<CategoryGroup> = category_map
        .into_iter()
        .map(|(name, items)| {
            let group = CategoryGroup::new(name, items);
            reporter.on_event(ProgressEvent::CategoryDone {
                category: group.name.clone(),
                total_size: group.total_size,
                count: group.file_count,
            });
            group
        })
        .collect();

    // 按名称排序保持稳定输出
    categories.sort_by(|a, b| a.name.cmp(&b.name));

    let result = ScanResult::from_categories(categories);
    reporter.on_event(ProgressEvent::Complete);
    result
}

/// 上报各**基路径**相对上次已报 size 的增量（delta），驱动 TUI 列表边扫边填充。
/// TUI 侧对同一 `(category, path)` 的重复 `Found` 会合并累加，故此处发 delta 即可，
/// 累加后各聚合项的大小与最终一次性上报完全一致。以基路径为键（而非分类名）保证
/// 同根下的子规则挂在其真实子路径上，条目独立可勾可删（P0 修）。
fn flush_base_deltas(
    reporter: &dyn ProgressReporter,
    size_by_base: &HashMap<PathBuf, u64>,
    emitted: &mut HashMap<PathBuf, u64>,
    base_meta: &HashMap<PathBuf, Meta>,
) {
    for (base, &cum) in size_by_base {
        let last = emitted.get(base).copied();
        // 已上报过且无新增（cum 单调不减，等于即无增量）则跳过；但**首次**出现即使当前
        // 累计为 0 也上报一条 size=0 的 Found 建项，让"全零大小分类"也能出现在 TUI（与 CLI 一致）。
        if last == Some(cum) {
            continue;
        }
        let delta = cum - last.unwrap_or(0);
        // 不变式：size_by_base 的键均来自 base_meta（root.path 或 child_path），故必然命中。
        let meta = &base_meta[base];
        reporter.on_event(meta.found(base.clone(), delta));
        emitted.insert(base.clone(), cum);
    }
}

/// 若 jwalk 错误的底层 IO 是 `PermissionDenied`，上报一条结构化「跳过（需授权）」事件（#23）。
/// 其它 IO 错误不上报此事件——保持"只有权限类才进需授权区"的分流不变式。
/// 取路径优先用 jwalk 记录的出错路径；缺失时不报（无路径的跳过对用户无意义）。
fn emit_if_permission_denied(reporter: &dyn ProgressReporter, err: &jwalk::Error) {
    if jwalk_is_permission_denied(err) {
        if let Some(path) = err.path() {
            reporter.on_event(ProgressEvent::SkippedNoPermission {
                path: path.to_path_buf(),
            });
        }
    }
}

/// jwalk 错误的底层 IO 是否 `PermissionDenied`（#23 分流判据）。`emit_if_permission_denied`
/// 与 `analyze_walk` 的 jwalk 分支共用，避免同一判据在两处漂移。
fn jwalk_is_permission_denied(err: &jwalk::Error) -> bool {
    err.io_error()
        .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
}

/// park 引擎读目录失败的分流回调（#23）：`park_walk` 把**所有** `read_dir` 失败原样回调过来
/// （引擎保持通用、不内嵌"权限"语义），由此处做与 jwalk `emit_if_permission_denied` 一致的分流——
/// 只有 `PermissionDenied` 升为结构化「跳过（需授权）」事件，其它 IO 错误静默跳过（与旧 jwalk 行为一致，
/// 不把"文件系统坏了"误报成"缺授权"）。在 park worker 线程上调用，故 `reporter` 需 `Sync`（trait 已保证）。
fn emit_park_permission_denied(reporter: &dyn ProgressReporter, path: &Path, err: &std::io::Error) {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        reporter.on_event(ProgressEvent::SkippedNoPermission {
            path: path.to_path_buf(),
        });
    }
}

/// 使用 jwalk 并行计算目录总大小。
///
/// 单个大目录（如 Docker/DerivedData 数十 GB）的遍历可达数秒~上百秒，故在消费循环里
/// 每 1024 个 entry 检查一次取消：用户取消后尽快中止，不再空耗 CPU/IO 与新扫描抢占磁盘。
fn dir_size(path: &Path, reporter: &dyn ProgressReporter) -> u64 {
    if !path.exists() {
        return 0;
    }

    // 串行 walker：并行度由外层 dir_size_pool 的 par_iter 提供，消除嵌套池 churn（U6）。
    let walker = create_walker_serial(path)
        .process_read_dir(|_depth, _path, _state, children| {
            prefetch_metadata(children);
        });
    let mut total: u64 = 0;
    let mut seen: u64 = 0;

    for entry in walker.into_iter().flatten() {
        seen += 1;
        if seen.is_multiple_of(1024) && reporter.is_cancelled() {
            break;
        }
        if !entry.file_type().is_dir() {
            total += entry.client_state.unwrap_or(0);
        }
    }

    total
}

#[cfg(target_os = "macos")]
extern "C" {
    fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32;
}

/// `dir_size` 池线程数：默认 4；`MC_DIRSIZE_THREADS` 可运行时覆盖（plan 009 U1/KTD1）。
/// 现在这是 Purge 目录大小计算的**唯一**并行度来源（`dir_size` walker 已改串行，U6），
/// 故调这个数即调整整体扫描并发。
fn dir_size_threads() -> usize {
    std::env::var("MC_DIRSIZE_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(4)
}

/// 构建 `dir_size` 专用线程池：默认 4 线程 + macOS I/O 优先级降级
fn build_dir_size_pool() -> rayon::ThreadPool {
    rayon::ThreadPoolBuilder::new()
        .num_threads(dir_size_threads())
        .thread_name(|i| format!("mc-dir-size-{i}"))
        .start_handler(|_| {
            #[cfg(target_os = "macos")]
            #[allow(unsafe_code)]
            unsafe {
                setiopolicy_np(0, 1, 4);
            }
        })
        .build()
        .expect("failed to build dir_size thread pool")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::{ProgressEvent, ProgressReporter};
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    use tempfile::tempdir;

    #[test]
    fn walk_engine_defaults_to_park_and_allows_explicit_override() {
        assert_eq!(select_walk_engine(None), WalkEngine::Park);
        assert_eq!(
            select_walk_engine(Some("jwalk")),
            WalkEngine::Jwalk
        );
        assert_eq!(select_walk_engine(Some("park")), WalkEngine::Park);
        assert_eq!(select_walk_engine(Some("unknown")), WalkEngine::Park);
    }

    /// 收集所有进度事件的测试用 reporter
    struct TestReporter {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl TestReporter {
        fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
            let events = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    events: events.clone(),
                },
                events,
            )
        }
    }

    impl ProgressReporter for TestReporter {
        fn on_event(&self, event: ProgressEvent) {
            let tag = match &event {
                ProgressEvent::Scanning { .. } => "Scanning".to_string(),
                ProgressEvent::Found { ref category, .. } => format!("Found:{category}"),
                ProgressEvent::CategoryDone { category, .. } => {
                    format!("CategoryDone:{category}")
                }
                ProgressEvent::RuleProgress { current, total, .. } => {
                    format!("RuleProgress:{current}/{total}")
                }
                ProgressEvent::SkippedNoPermission { path } => {
                    format!("Skipped:{}", path.display())
                }
                ProgressEvent::Complete => "Complete".to_string(),
                ProgressEvent::Error(msg) => format!("Error:{msg}"),
                ProgressEvent::CleaningFile { .. } => "CleaningFile".to_string(),
                ProgressEvent::CleaningDone { .. } => "CleaningDone".to_string(),
            };
            if let Ok(mut evts) = self.events.lock() {
                evts.push(tag);
            }
        }
    }

    #[test]
    fn test_dir_size_sums_files() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path();

        // 创建几个文件
        std::fs::write(dir.join("a.txt"), "hello").unwrap(); // 5 bytes
        std::fs::write(dir.join("b.txt"), "world!").unwrap(); // 6 bytes

        let sub = dir.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("c.txt"), "1234567890").unwrap(); // 10 bytes

        let size = dir_size(dir, &crate::progress::NoopReporter);
        assert_eq!(size, 21, "目录总大小应为 21 字节");
    }

    #[test]
    fn test_scan_purge_many_dirs_parallel_no_deadlock() {
        // U6 回归：dir_size 改串行 walker 后，并行度全由 dir_size_pool 的 par_iter 提供。
        // 多个匹配目录（>池线程数）在同一池内并发算大小，必须全部完成、无死锁，且每项大小正确。
        // 这是"消除嵌套池"改动的核心安全断言：不再每目录建新池，也不因同池嵌套而自锁。
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // 造 12 个各含 package.json 守卫 + node_modules（内有文件）的项目，>默认 4 线程。
        for i in 0..12u32 {
            let proj = base.join(format!("proj_{i}"));
            let nm = proj.join("node_modules");
            std::fs::create_dir_all(&nm).unwrap();
            std::fs::write(proj.join("package.json"), "{}").unwrap();
            // 每个 node_modules 放 3 个文件，含嵌套子目录，确保串行 walker 递归正确。
            std::fs::write(nm.join("a.js"), "xxxxx").unwrap(); // 5
            let sub = nm.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("b.js"), "yy").unwrap(); // 2
            std::fs::write(sub.join("c.js"), "zzz").unwrap(); // 3
        }

        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(base, &reporter).unwrap();

        let nm_items: Vec<&ScanItem> = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .filter(|i| i.path.file_name().is_some_and(|n| n == "node_modules"))
            .collect();

        assert_eq!(nm_items.len(), 12, "应找到全部 12 个 node_modules（无一因死锁丢失）");
        for item in &nm_items {
            assert_eq!(item.size, 10, "每个 node_modules 大小应为 10 字节（5+2+3）");
        }
    }

    #[test]
    fn test_dir_size_empty_dir() {
        let tmp = tempdir().unwrap();
        let size = dir_size(tmp.path(), &crate::progress::NoopReporter);
        assert_eq!(size, 0, "空目录大小应为 0");
    }

    #[test]
    fn test_dir_size_nonexistent() {
        let size = dir_size(Path::new("/nonexistent_path_xyz"), &crate::progress::NoopReporter);
        assert_eq!(size, 0, "不存在的路径大小应为 0");
    }

    #[test]
    fn test_scan_purge_finds_node_modules_and_venv() {
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // 创建 project_a/node_modules 结构（含 sibling package.json 守卫标记）
        let nm = base.join("project_a").join("node_modules");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(nm.join("pkg.js"), "console.log('hi')").unwrap();
        std::fs::write(base.join("project_a").join("package.json"), "{}").unwrap();

        // 创建 project_b/.venv 结构（含 inside pyvenv.cfg 守卫标记）
        let venv = base.join("project_b").join(".venv");
        std::fs::create_dir_all(&venv).unwrap();
        std::fs::write(venv.join("pyvenv.cfg"), "home = /usr").unwrap();

        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(base, &reporter).unwrap();

        // 应找到 node_modules 和 .venv
        let all_paths: Vec<String> = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .map(|i| i.path.file_name().unwrap().to_string_lossy().to_string())
            .collect();

        assert!(
            all_paths.contains(&"node_modules".to_string()),
            "应找到 node_modules，实际找到: {all_paths:?}"
        );
        assert!(
            all_paths.contains(&".venv".to_string()),
            "应找到 .venv，实际找到: {all_paths:?}"
        );
    }

    #[test]
    fn test_scan_purge_empty_dir_returns_empty() {
        let tmp = tempdir().unwrap();
        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(tmp.path(), &reporter).unwrap();

        assert!(
            result.categories.is_empty(),
            "空目录应返回空的扫描结果"
        );
        assert_eq!(result.total_size, 0);
        assert_eq!(result.file_count, 0);
    }

    #[test]
    fn test_scan_purge_reports_progress_events() {
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // 创建一个 node_modules 目录（含 sibling package.json 守卫标记）
        let nm = base.join("myproject").join("node_modules");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(nm.join("index.js"), "module.exports = {}").unwrap();
        std::fs::write(base.join("myproject").join("package.json"), "{}").unwrap();

        let (reporter, events) = TestReporter::new();
        Scanner::scan_purge(base, &reporter).unwrap();

        let evts = events.lock().unwrap();

        assert!(
            evts.contains(&"Scanning".to_string()),
            "应包含 Scanning 事件"
        );
        assert!(
            evts.iter().any(|e| e.starts_with("Found:")),
            "应包含 Found 事件"
        );
        assert!(
            evts.iter().any(|e| e.starts_with("CategoryDone:")),
            "应包含 CategoryDone 事件"
        );
        assert!(
            evts.contains(&"Complete".to_string()),
            "应包含 Complete 事件"
        );
    }

    /// 累加每个分类收到的 Found size（验证流式 delta 求和正确性）
    /// + 记录每个分类收到的 Found 路径集合（验证 P0：子规则挂在真实子路径上）
    struct SizeReporter {
        found: Arc<Mutex<HashMap<String, u64>>>,
        found_paths: Arc<Mutex<HashMap<String, HashSet<PathBuf>>>>,
        found_events: Arc<Mutex<usize>>,
    }

    impl ProgressReporter for SizeReporter {
        fn on_event(&self, event: ProgressEvent) {
            if let ProgressEvent::Found { category, path, size, .. } = event {
                *self.found.lock().unwrap().entry(category.clone()).or_insert(0) += size;
                self.found_paths
                    .lock()
                    .unwrap()
                    .entry(category)
                    .or_default()
                    .insert(path);
                *self.found_events.lock().unwrap() += 1;
            }
        }
    }

    #[test]
    fn scan_clean_streamed_found_deltas_sum_to_true_total() {
        // 超过 200 个文件以触发遍历途中的增量 flush（而非仅收尾一次），
        // 验证流式 delta 求和后与目录真实总大小完全一致、不重复计数。
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("cache");
        std::fs::create_dir_all(&root).unwrap();
        let mut expected: u64 = 0;
        for i in 0..250u32 {
            let content = format!("file-{i}-payload");
            expected += content.len() as u64;
            std::fs::write(root.join(format!("f{i}.bin")), content).unwrap();
        }

        let rules = vec![CleanRule {
            name: "test".into(),
            description: String::new(),
            patterns: vec![PathPattern::Exact(root.clone())],
            safety: SafetyLevel::Safe,
            category: "测试缓存".into(),
            impact: String::new(),
            recovery: String::new(),
            root_markers: Vec::new(),
            preselect: true,
        }];

        let found = Arc::new(Mutex::new(HashMap::new()));
        let found_events = Arc::new(Mutex::new(0usize));
        let reporter = SizeReporter {
            found: found.clone(),
            found_paths: Arc::new(Mutex::new(HashMap::new())),
            found_events: found_events.clone(),
        };

        let result = Scanner::scan_with_rules(&rules, &reporter).unwrap();

        // 多次增量 flush：Found 事件数应 > 1（否则未真正流式）
        assert!(
            *found_events.lock().unwrap() > 1,
            "250 个文件应触发多次流式 Found，实际次数: {}",
            *found_events.lock().unwrap()
        );
        // 流式 delta 求和 == 真实总大小
        assert_eq!(
            found.lock().unwrap().get("测试缓存").copied().unwrap_or(0),
            expected,
            "流式 Found delta 求和应等于目录真实总大小"
        );
        // 返回值（CLI 路径）总大小同样正确
        assert_eq!(result.total_size, expected);
    }

    #[test]
    fn scan_clean_streams_multiple_categories_under_one_root() {
        // 根规则 + 最长前缀子规则：根分类以 path=root、子分类以 path=sub 流式 emit Found
        // （P0 修：子规则挂在其真实基路径而非顶着根路径）。验证 (1) 各分类 size 求和独立正确、
        // (2) 各分类 Found 路径集合恰为其基路径——后者是"同一 PathBuf 跨分类重复聚合"的回归测试。
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("cache");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        // 直接位于 root 下的文件归"根缓存"；位于 sub 下的归"子缓存"。
        // 总数 >200 触发遍历途中的增量 flush。
        let mut root_expected: u64 = 0;
        for i in 0..150u32 {
            let content = format!("root-{i}-xx");
            root_expected += content.len() as u64;
            std::fs::write(root.join(format!("r{i}.bin")), content).unwrap();
        }
        let mut sub_expected: u64 = 0;
        for i in 0..100u32 {
            let content = format!("sub-{i}-payload-longer");
            sub_expected += content.len() as u64;
            std::fs::write(sub.join(format!("s{i}.bin")), content).unwrap();
        }

        let rules = vec![
            CleanRule {
                name: "root".into(),
                description: String::new(),
                patterns: vec![PathPattern::Exact(root.clone())],
                safety: SafetyLevel::Safe,
                category: "根缓存".into(),
                impact: String::new(),
                recovery: String::new(),
                root_markers: Vec::new(),
                preselect: true,
            },
            CleanRule {
                name: "sub".into(),
                description: String::new(),
                patterns: vec![PathPattern::Exact(sub.clone())],
                safety: SafetyLevel::Moderate,
                category: "子缓存".into(),
                impact: String::new(),
                recovery: String::new(),
                root_markers: Vec::new(),
                preselect: true,
            },
        ];

        let found = Arc::new(Mutex::new(HashMap::new()));
        let found_paths = Arc::new(Mutex::new(HashMap::new()));
        let found_events = Arc::new(Mutex::new(0usize));
        let reporter = SizeReporter {
            found: found.clone(),
            found_paths: found_paths.clone(),
            found_events: found_events.clone(),
        };

        let result = Scanner::scan_with_rules(&rules, &reporter).unwrap();

        let found = found.lock().unwrap();
        assert_eq!(
            found.get("根缓存").copied().unwrap_or(0),
            root_expected,
            "根分类流式 delta 求和应等于其真实大小（不被子分类污染）"
        );
        assert_eq!(
            found.get("子缓存").copied().unwrap_or(0),
            sub_expected,
            "子分类流式 delta 求和应等于其真实大小（最长前缀归类）"
        );
        assert_eq!(result.total_size, root_expected + sub_expected);

        // P0 回归：每个分类的 Found 路径集合恰为其基路径，二者不共享 PathBuf。
        let paths = found_paths.lock().unwrap();
        assert_eq!(
            paths.get("根缓存"),
            Some(&HashSet::from([root.clone()])),
            "根分类 Found 应只挂在 root 基路径上"
        );
        assert_eq!(
            paths.get("子缓存"),
            Some(&HashSet::from([sub.clone()])),
            "子分类 Found 应挂在其真实子路径 sub 上（而非顶着 root）"
        );
    }

    #[test]
    fn test_scan_purge_does_not_descend_into_matched_dirs() {
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // 创建 node_modules 内部嵌套 node_modules（proj 含 package.json 守卫标记）
        let outer_nm = base.join("proj").join("node_modules");
        let inner_nm = outer_nm.join("some_pkg").join("node_modules");
        std::fs::create_dir_all(&inner_nm).unwrap();
        std::fs::write(inner_nm.join("nested.js"), "x").unwrap();
        std::fs::write(base.join("proj").join("package.json"), "{}").unwrap();

        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(base, &reporter).unwrap();

        // 只应找到外层 node_modules，不应找到内层
        let nm_items: Vec<&ScanItem> = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .filter(|i| {
                i.path
                    .file_name()
                    .is_some_and(|n| n == "node_modules")
            })
            .collect();

        assert_eq!(
            nm_items.len(),
            1,
            "应只找到 1 个 node_modules（外层），实际找到 {}",
            nm_items.len()
        );

        // 但其大小应包含内部嵌套的文件
        assert!(
            nm_items[0].size > 0,
            "node_modules 大小应 > 0（包含嵌套文件）"
        );
    }

    #[test]
    fn test_symlinks_not_followed() {
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // 创建一个实际目录和文件
        let real_dir = base.join("real");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::write(real_dir.join("data.bin"), vec![0u8; 1000]).unwrap();

        // 创建一个伪 node_modules 内有符号链接指向 real 目录（project 含 package.json 守卫标记）
        let nm = base.join("project").join("node_modules");
        std::fs::create_dir_all(&nm).unwrap();
        std::fs::write(nm.join("small.js"), "x").unwrap();
        std::fs::write(base.join("project").join("package.json"), "{}").unwrap();

        // 创建符号链接 node_modules/linked -> real
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&real_dir, nm.join("linked")).unwrap();
        }

        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(base, &reporter).unwrap();

        // 找到 node_modules
        let nm_item = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .find(|i| {
                i.path
                    .file_name()
                    .is_some_and(|n| n == "node_modules")
            });

        assert!(nm_item.is_some(), "应找到 node_modules");

        let nm_size = nm_item.unwrap().size;
        // node_modules 大小不应包含 real 目录的 1000 字节（因为不跟随符号链接）
        assert!(
            nm_size < 1000,
            "不应跟随符号链接计算大小，实际大小: {nm_size}"
        );
    }

    #[test]
    fn test_rust_target_requires_cargo_toml() {
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // 项目 A：有 Cargo.toml，target 应被匹配
        let proj_a = base.join("rust_proj");
        std::fs::create_dir_all(proj_a.join("target")).unwrap();
        std::fs::write(proj_a.join("target").join("output.o"), "binary").unwrap();
        std::fs::write(proj_a.join("Cargo.toml"), "[package]\nname = \"test\"").unwrap();

        // 项目 B：没有 Cargo.toml，target 不应被匹配
        let proj_b = base.join("other_proj");
        std::fs::create_dir_all(proj_b.join("target")).unwrap();
        std::fs::write(proj_b.join("target").join("output.o"), "binary").unwrap();

        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(base, &reporter).unwrap();

        let target_items: Vec<&ScanItem> = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .filter(|i| i.path.file_name().is_some_and(|n| n == "target"))
            .collect();

        assert_eq!(
            target_items.len(),
            1,
            "应只匹配含 Cargo.toml 的 target 目录"
        );
        assert!(
            target_items[0].path.starts_with(&proj_a),
            "匹配的 target 应在 rust_proj 下"
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_purge_emits_skipped_for_permission_denied_dir() {
        // #23：purge 遍历撞到无权限读取的目录时，应产生结构化 SkippedNoPermission 事件
        // （TestReporter 记为 "Skipped:<path>" 标签），而非静默吞掉。
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempdir().unwrap();
        let base = tmp.path();
        let locked = base.join("locked_dir");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        // root 可穿透 0o000：若当前进程仍能读，环境不适合断言，复原后跳过。
        if std::fs::read_dir(&locked).is_ok() {
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));
            return;
        }

        let (reporter, events) = TestReporter::new();
        let _ = Scanner::scan_purge(base, &reporter);
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));

        let evts = events.lock().unwrap();
        assert!(
            evts.iter().any(|e| e.starts_with("Skipped:") && e.contains("locked_dir")),
            "无权限目录应产生 SkippedNoPermission 事件，实际: {evts:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn analyze_walk_invokes_on_skip_for_permission_denied_both_engines() {
        // #23 分析入口对齐：analyze_walk 遇 PermissionDenied 目录时对该路径调 on_skip；
        // park（默认）与 jwalk 两条引擎分支均须触发（最易实现错的双引擎供给路径）。
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Mutex;
        for engine in [WalkEngine::Park, WalkEngine::Jwalk] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let locked = root.join("locked_dir");
            std::fs::create_dir(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            // 不允许特权环境把关键断言静默跳成绿色：无法制造 PermissionDenied 就明确失败。
            assert!(
                std::fs::read_dir(&locked).is_err(),
                "当前环境可穿透 chmod 000，无法验证 {engine:?} 权限拒绝契约"
            );

            let skipped: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
            analyze_walk_with_engine(
                root,
                engine,
                || false,
                |_n, _p, _s, _f| {},
                |p| skipped.lock().unwrap().push(p),
            );
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755));

            let got = skipped.lock().unwrap();
            assert!(
                got.iter().any(|p| p == &locked),
                "{engine:?} 引擎下不可读目录应触发 on_skip，实际: {got:?}"
            );
        }
    }

    #[test]
    fn test_dirname_root_guards_sibling_and_inside() {
        let tmp = tempdir().unwrap();
        let base = tmp.path();

        // build：sibling package.json 才匹配（防 electron-builder build/ 等误删）
        let js = base.join("js_proj");
        std::fs::create_dir_all(js.join("build")).unwrap();
        std::fs::write(js.join("build").join("a.js"), "x").unwrap();
        std::fs::write(js.join("package.json"), "{}").unwrap();
        let data = base.join("data_dir"); // 无 package.json 的 build 不应匹配
        std::fs::create_dir_all(data.join("build")).unwrap();
        std::fs::write(data.join("build").join("photo.raw"), "x").unwrap();

        // venv：inside pyvenv.cfg 才匹配
        let py = base.join("py_proj");
        std::fs::create_dir_all(py.join("venv")).unwrap();
        std::fs::write(py.join("venv").join("pyvenv.cfg"), "home = /usr").unwrap();
        let py2 = base.join("py_proj2"); // 无 pyvenv.cfg 的 venv 不应匹配
        std::fs::create_dir_all(py2.join("venv")).unwrap();
        std::fs::write(py2.join("venv").join("note.txt"), "x").unwrap();

        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge(base, &reporter).unwrap();
        let matched: Vec<&PathBuf> = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .map(|i| &i.path)
            .collect();

        let build_hits: Vec<_> = matched.iter().filter(|p| p.ends_with("build")).collect();
        assert_eq!(build_hits.len(), 1, "只有含 package.json 的 build 应匹配");
        assert!(build_hits[0].starts_with(&js));

        let venv_hits: Vec<_> = matched.iter().filter(|p| p.ends_with("venv")).collect();
        assert_eq!(venv_hits.len(), 1, "只有含 pyvenv.cfg 的 venv 应匹配");
        assert!(venv_hits[0].starts_with(&py));
    }

    // ── 用户叠加规则接线（#2 规则外部化第一阶段）──────────────────────────────
    // scan_clean = clean_rules() + user_rules()，scan_purge = purge_rules() + user_rules()。
    // 薄封装本身只是 extend；正确性风险在于「混合规则集里各 pattern 被哪条策略处理」。
    //
    // 两条策略处理 pattern 的方式（已核实代码，与直觉不同）：
    //   - scan_with_rules（clean）：**只**处理 Exact 模式，遍历基路径下的文件，每个
    //     文件成为一个 ScanItem（item.path = 文件路径），DirName 模式被忽略。
    //   - scan_purge_dir（purge）：DirName 剪枝**加** Exact 路径（条件是 exact_path 在
    //     base_path 下），命中目录本身成为一个 ScanItem。
    // 故：用户 DirName 规则只在 purge 生效；用户 Exact 规则在 clean 生效，在 purge 里也仅当
    // 目标恰在 purge 的 base 下才生效（合理——purge 该目录时顺带清它）。

    /// 造一条用户风格 `Exact` 规则。模拟经 `user_rules_from_str` 门禁后的规则：门禁一律强制
    /// `preselect=false`，故此处也固定 false（与 `user_dirname_rule` 一致）。
    fn user_exact_rule(base: PathBuf, category: &str) -> CleanRule {
        CleanRule {
            name: "user-exact".into(),
            description: String::new(),
            patterns: vec![PathPattern::Exact(base)],
            safety: SafetyLevel::Safe,
            category: category.into(),
            impact: String::new(),
            recovery: String::new(),
            root_markers: Vec::new(),
            preselect: false,
        }
    }

    /// 造一条用户风格 `DirName` 规则（带 inside 守卫）。
    fn user_dirname_rule(dir: &str, marker: &str, category: &str) -> CleanRule {
        CleanRule {
            name: "user-dirname".into(),
            description: String::new(),
            patterns: vec![PathPattern::DirName(dir.into())],
            safety: SafetyLevel::Safe,
            category: category.into(),
            impact: String::new(),
            recovery: String::new(),
            root_markers: vec![RootMarker::Inside(marker.into())],
            preselect: false,
        }
    }

    #[test]
    fn clean_scan_includes_user_exact_rule_hits() {
        // R1：用户规则的 Exact 模式命中真实目录 → 目录下的文件出现在 clean 结果
        //（clean 以文件为项，item.path 是文件路径，归入基路径所属分类）。
        let tmp = tempdir().unwrap();
        let cache = tmp.path().join("my-tool-cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("blob.bin"), "payload").unwrap();

        let rules = vec![user_exact_rule(cache.clone(), "我的工具缓存")];
        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_with_rules(&rules, &reporter).unwrap();

        let hit = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .find(|i| i.path.starts_with(&cache));
        assert!(hit.is_some(), "用户 Exact 规则命中目录下的文件应出现在 clean 结果");
    }

    #[test]
    fn user_rule_hits_are_never_preselected() {
        // R3：用户规则经门禁被强制 preselect=false → 命中项 selected=false，--yes/默认勾选不删。
        // 此处显式传 preselect=false（门禁的效果），断言它正确流到 ScanItem.selected。
        let tmp = tempdir().unwrap();
        let cache = tmp.path().join("user-cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("f.bin"), "x").unwrap();

        let rules = vec![user_exact_rule(cache.clone(), "用户缓存")];
        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_with_rules(&rules, &reporter).unwrap();

        let hit = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .find(|i| i.path.starts_with(&cache))
            .expect("应命中用户缓存目录下的文件");
        assert!(!hit.selected, "用户规则命中项永不预选（preselect=false）");
    }

    #[test]
    fn clean_scan_ignores_dirname_user_rule() {
        // 跨策略隔离：只含 DirName 模式的用户规则塞进 clean 扫描 → 不产生任何项
        // （scan_with_rules 只处理 Exact，DirName 属 purge 语义）。这是薄封装把完整
        // user_rules() 附加给 scan_clean 的安全性依据。
        let tmp = tempdir().unwrap();
        let proj = tmp.path().join("proj");
        std::fs::create_dir_all(proj.join("node_modules")).unwrap();
        std::fs::write(proj.join("node_modules").join("a.js"), "x").unwrap();
        std::fs::write(proj.join("package.json"), "{}").unwrap();

        let rules = vec![user_dirname_rule("node_modules", "package.json", "开发产物")];
        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_with_rules(&rules, &reporter).unwrap();

        let count: usize = result.categories.iter().map(|c| c.items.len()).sum();
        assert_eq!(count, 0, "DirName 用户规则在 clean 扫描中应被忽略");
    }

    #[test]
    fn purge_scan_exact_rule_only_hits_within_base() {
        // scan_purge_dir 同时处理 DirName 剪枝与 Exact 路径（Exact 条件为在 base 下）。
        // 用户 Exact 规则若目标不在 purge 的 base 下 → 不命中（starts_with(base) 为假）。
        // 这钉死接线后的边界：把完整 user_rules() 附加给 purge 不会误清 base 之外的 Exact 目标。
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("code");
        std::fs::create_dir_all(&base).unwrap();
        // Exact 目标在 base 之外（模拟 ~/Library/Caches/xxx 而 purge 的是 ~/code）。
        let outside = tmp.path().join("outside-cache");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("f.bin"), "x").unwrap();

        let rules = vec![user_exact_rule(outside, "外部缓存")];
        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge_dir(&base, &rules, &reporter).unwrap();

        let count: usize = result.categories.iter().map(|c| c.items.len()).sum();
        assert_eq!(count, 0, "base 之外的 Exact 用户规则在 purge 扫描中不应命中");
    }

    #[test]
    fn purge_scan_includes_user_dirname_rule_hits() {
        // R2：用户规则的 DirName 模式（满足 root_markers 守卫）命中 → 出现在 purge 扫描结果。
        let tmp = tempdir().unwrap();
        let base = tmp.path();
        let proj = base.join("proj");
        let cache_dir = proj.join(".mytool-cache");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(cache_dir.join("blob"), "data").unwrap();
        // inside 守卫标记：cache_dir 内需有 .mytool-marker 才匹配
        std::fs::write(cache_dir.join(".mytool-marker"), "").unwrap();

        let rules = vec![user_dirname_rule(".mytool-cache", ".mytool-marker", "我的工具产物")];
        let (reporter, _events) = TestReporter::new();
        let result = Scanner::scan_purge_dir(base, &rules, &reporter).unwrap();

        let hit = result
            .categories
            .iter()
            .flat_map(|c| c.items.iter())
            .find(|i| i.path.ends_with(".mytool-cache"));
        assert!(hit.is_some(), "满足守卫的用户 DirName 规则应命中");
    }
}
