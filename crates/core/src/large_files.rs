//! 大文件收集：从「目录体积树」之外回答另一个问题——**哪个单文件最大**。
//!
//! ## 为什么是一个收集器 + 两个入口（plan 2026-07-25-001 KTD1）
//! 大文件在两种数据源上被发现：
//! - **流式**：调用方本来就在遍历文件系统（CLI 的 `analyze_walk` 求目录大小），逐个 entry 喂进来；
//! - **已建树**：调用方手里已有完整/部分 [`DirNode`] 树（TUI 的分析状态、GUI 的 `last_analyze` 槽）。
//!
//! 两条源不可避免，但**阈值判定、降序、截断、命中总数只在 [`LargeFileCollector`] 里存在一份**——
//! [`large_files_from_tree`] 是它的薄封装（遍历树 → 逐个 `observe` → `finish`），不是平行实现。
//! 若两处各写一遍，就会出现「CLI 说 ≥100 MB 而 TUI 说 >100 MiB」这类跨面漂移。
//!
//! ## 为什么不用堆做 top-N（KTD3）
//! 100 MiB 门槛下命中项有**物理上限**：命中一万个就意味着磁盘上有 ≥1 TB 的大文件。几千条
//! `(PathBuf, u64)` 不到 1 MB 内存，`BinaryHeap` 的渐进优势在这个量级换不来任何可感收益，
//! 只换来更难读的代码和更容易写错的等值序。故「全收集 → 稳定降序 → 截断」，别改成堆。

use crate::models::DirNode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 默认大文件阈值（100 MiB）：三面共用的单一真源。
///
/// TUI 的行内高亮直接引用本常量；GUI 前端因隔着 IPC 无法引用 Rust 常量，改由一条静态解析
/// 本文件的 vitest 断言其 TS 侧常量与此相等（见 plan KTD2）——**改这个数字会让那条测试变红，
/// 这是刻意的**：它是漂移守卫，不是碰巧耦合。
pub const DEFAULT_LARGE_FILE_THRESHOLD: u64 = 100 * 1024 * 1024;

/// 清单条数上限。截断时 [`LargeFileReport::total_matched`] 仍是**未截断**的真实命中数，
/// UI 必须据此显式披露「共 M 个，显示最大 N 个」——静默截断会让用户以为清单就是全部。
pub const MAX_LARGE_FILES: usize = 200;

/// 一个超阈值的大文件。
///
/// 与刻意**不** derive serde 的 [`crate::rules::Attribution`] 不同，本类型可直接作传输类型：
/// `Attribution` 携带 `SafetyLevel`，上线前必须把「未命中」投影成 `None` 以免前端把它读成可删；
/// `LargeFile` 只有路径与字节数，**不含任何安全/预选语义**，边界上没有需要收窄的东西。
/// 别照抄本类型给带安全语义的类型加 serde。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeFile {
    pub path: PathBuf,
    pub size: u64,
}

/// 一次大文件收集的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LargeFileReport {
    /// 按大小降序、已截断到 limit 的清单。
    pub files: Vec<LargeFile>,
    /// **未截断**的命中总数。`total_matched > files.len()` 即发生了截断（R7 的披露判据）。
    pub total_matched: usize,
    /// 本次使用的阈值（字节）。随报告回传，让 UI 的文案不必各自重算单位。
    pub threshold: u64,
}

impl LargeFileReport {
    /// 是否因 limit 被截断（UI 据此决定要不要显示「共 M 个」）。
    pub fn is_truncated(&self) -> bool {
        self.total_matched > self.files.len()
    }
}

/// 大文件收集器：喂入 entry，产出降序清单 + 真实命中总数。
///
/// 阈值语义是 `>=`（与 TUI 既有行内高亮一致）。目录**永不**参与——目录聚合体积大是它的常态，
/// 把它算成「大文件」会让清单被首屏那几个巨型目录占满，失去「哪个单文件最大」的全部意义。
pub struct LargeFileCollector {
    threshold: u64,
    limit: usize,
    matches: Vec<LargeFile>,
    total_matched: usize,
}

impl LargeFileCollector {
    pub fn new(threshold: u64, limit: usize) -> Self {
        Self {
            threshold,
            limit,
            matches: Vec::new(),
            total_matched: 0,
        }
    }

    /// 观察一个 entry。命中才克隆路径——非命中项占绝大多数，不该为它们分配。
    pub fn observe(&mut self, path: &Path, size: u64, is_file: bool) {
        if !is_file || size < self.threshold {
            return;
        }
        self.total_matched += 1;
        // 即便 limit 已满也继续计数：total_matched 必须是未截断的真实值，否则 UI 的
        // 「共 M 个」会缩水成「显示了几个」，披露形同虚设。
        self.matches.push(LargeFile {
            path: path.to_path_buf(),
            size,
        });
    }

    /// 稳定降序排序后截断到 limit。等大小项保持**观察序**（与 `IncrementalTreeBuilder::finalize`
    /// 和渲染层 `size_desc_order` 同一稳定序契约——等值抖动会让清单在两次快照间无谓重排）。
    pub fn finish(mut self) -> LargeFileReport {
        self.matches.sort_by_key(|f| std::cmp::Reverse(f.size));
        self.matches.truncate(self.limit);
        LargeFileReport {
            files: self.matches,
            total_matched: self.total_matched,
            threshold: self.threshold,
        }
    }
}

/// 从已建好的 [`DirNode`] 树收集大文件（TUI/GUI 入口）。
///
/// 用**显式工作栈**而非语言递归：`IncrementalTreeBuilder` 已为「深链不爆栈」付过一次代价，
/// 这里沿用同一姿势。子节点逆序入栈，使弹出顺序等于自然的前序遍历——让本入口与流式
/// `observe` 在等大小项上给出同一顺序（KTD1 的两路同结果契约靠这一点成立）。
pub fn large_files_from_tree(root: &DirNode, threshold: u64, limit: usize) -> LargeFileReport {
    let mut collector = LargeFileCollector::new(threshold, limit);
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        collector.observe(&node.path, node.size, node.is_file);
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    collector.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1000;

    fn file(path: &str, size: u64) -> DirNode {
        DirNode::new_file(PathBuf::from(path), path.into(), size)
    }

    fn dir(path: &str, size: u64, children: Vec<DirNode>) -> DirNode {
        let mut node = DirNode::new_dir(PathBuf::from(path), path.into());
        node.size = size;
        node.children = children;
        node
    }

    fn collect(entries: &[(&str, u64, bool)], threshold: u64, limit: usize) -> LargeFileReport {
        let mut c = LargeFileCollector::new(threshold, limit);
        for (path, size, is_file) in entries {
            c.observe(Path::new(path), *size, *is_file);
        }
        c.finish()
    }

    #[test]
    fn threshold_boundary_is_inclusive() {
        let report = collect(
            &[("/eq", T, true), ("/below", T - 1, true), ("/above", T + 1, true)],
            T,
            MAX_LARGE_FILES,
        );
        let paths: Vec<_> = report.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            paths,
            vec![PathBuf::from("/above"), PathBuf::from("/eq")],
            "阈值语义是 >=：等于阈值命中，小于阈值不命中"
        );
        assert_eq!(report.total_matched, 2);
    }

    #[test]
    fn directories_never_enter_the_list() {
        // 目录聚合体积再大也不是「大文件」——否则清单会被首屏巨型目录占满。
        let report = collect(&[("/huge-dir", T * 1000, false), ("/f", T, true)], T, MAX_LARGE_FILES);
        assert_eq!(report.files.len(), 1);
        assert_eq!(report.files[0].path, PathBuf::from("/f"));
        assert_eq!(report.total_matched, 1, "目录不得计入命中总数");
    }

    #[test]
    fn sorted_desc_and_stable_for_equal_sizes() {
        let report = collect(
            &[
                ("/a", T, true),
                ("/big", T * 3, true),
                ("/b", T, true),
                ("/mid", T * 2, true),
                ("/c", T, true),
            ],
            T,
            MAX_LARGE_FILES,
        );
        let names: Vec<_> = report
            .files
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["/big", "/mid", "/a", "/b", "/c"],
            "降序；等大小的 a/b/c 保持观察序（稳定排序契约）"
        );
    }

    #[test]
    fn truncation_keeps_largest_and_reports_real_total() {
        let overflow = 50;
        let total = MAX_LARGE_FILES + overflow;
        // size 递增：最小的是第 0 个，最大的是最后一个。
        let entries: Vec<(String, u64, bool)> = (0..total)
            .map(|i| (format!("/f{i}"), T + i as u64, true))
            .collect();
        let refs: Vec<(&str, u64, bool)> =
            entries.iter().map(|(p, s, f)| (p.as_str(), *s, *f)).collect();
        let report = collect(&refs, T, MAX_LARGE_FILES);

        assert_eq!(report.files.len(), MAX_LARGE_FILES, "清单截断到上限");
        assert_eq!(report.total_matched, total, "总数是未截断的真实命中数");
        assert!(report.is_truncated());
        // 保留的确实是最大的那批：保留项里最小的 > 被丢弃项里最大的。
        let smallest_kept = report.files.last().expect("清单非空").size;
        let largest_dropped = T + (overflow - 1) as u64;
        assert!(
            smallest_kept > largest_dropped,
            "保留最小 {smallest_kept} 应大于丢弃最大 {largest_dropped}"
        );
    }

    #[test]
    fn not_truncated_when_under_limit() {
        let report = collect(&[("/f", T, true)], T, MAX_LARGE_FILES);
        assert_eq!(report.total_matched, report.files.len());
        assert!(!report.is_truncated(), "未截断时 UI 不应显示「共 M 个」");
    }

    #[test]
    fn stream_and_tree_paths_agree() {
        // KTD1 的关系守卫：两个入口必须给出**完全相同**的报告（含等大小项的相对顺序）。
        // 树：/r [ /r/a(dir) [ /r/a/f1, /r/a/f2 ], /r/f3 ]，前序遍历顺序即下面的流序。
        let tree = dir(
            "/r",
            0,
            vec![
                dir("/r/a", 0, vec![file("/r/a/f1", T * 2), file("/r/a/f2", T)]),
                file("/r/f3", T),
            ],
        );
        let from_tree = large_files_from_tree(&tree, T, MAX_LARGE_FILES);
        let from_stream = collect(
            &[
                ("/r", 0, false),
                ("/r/a", 0, false),
                ("/r/a/f1", T * 2, true),
                ("/r/a/f2", T, true),
                ("/r/f3", T, true),
            ],
            T,
            MAX_LARGE_FILES,
        );
        assert_eq!(from_tree, from_stream, "流式与树两条路径必须同结果");
        assert_eq!(from_tree.files.len(), 3);
    }

    #[test]
    fn empty_and_all_below_threshold_yield_nothing() {
        let empty = large_files_from_tree(&dir("/r", 0, vec![]), T, MAX_LARGE_FILES);
        assert!(empty.files.is_empty());
        assert_eq!(empty.total_matched, 0);

        let below = large_files_from_tree(
            &dir("/r", T - 1, vec![file("/r/small", T - 1)]),
            T,
            MAX_LARGE_FILES,
        );
        assert!(below.files.is_empty());
        assert_eq!(below.total_matched, 0);
    }

    #[test]
    fn deep_chain_does_not_overflow_stack() {
        // 沿用 tree_builder 的 500 层深链契约：显式栈遍历不爆栈，且最深处的大文件被收集到。
        let mut node = file("/r/deep/leaf", T * 5);
        for i in (0..500).rev() {
            node = dir(&format!("/r/d{i}"), T * 5, vec![node]);
        }
        let report = large_files_from_tree(&dir("/r", T * 5, vec![node]), T, MAX_LARGE_FILES);
        assert_eq!(report.files.len(), 1, "深链里唯一的文件应被收集到");
        assert_eq!(report.files[0].path, PathBuf::from("/r/deep/leaf"));
    }

    #[test]
    fn zero_limit_still_counts_real_matches() {
        // 防御性：调用方传 0 只该清空清单，不该把披露用的总数也归零。
        let report = collect(&[("/a", T, true), ("/b", T, true)], T, 0);
        assert!(report.files.is_empty());
        assert_eq!(report.total_matched, 2);
        assert!(report.is_truncated());
    }

    #[test]
    fn serialized_field_names_are_the_ipc_contract() {
        // GUI 前端的 `LargeFileReport` / `LargeFile` 类型与 e2e 的 mock 都是**手写**的：
        // 若这里的字段名漂移，前端 mock 仍会全绿而真机拿到的键名对不上（静默失效）。
        // 故把序列化后的键集合钉死——改名必须同时改 src/lib/ipc.ts 与 e2e fixtures。
        // 已反向验证：给 total_matched 加 serde rename 后本断言确实变红。
        let report = collect(&[("/f", T, true)], T, MAX_LARGE_FILES);
        let value: serde_json::Value = serde_json::to_value(&report).expect("序列化报告");
        let keys: std::collections::BTreeSet<&str> =
            value.as_object().expect("报告是对象").keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["files", "threshold", "total_matched"].into_iter().collect(),
            "报告字段名是 IPC 契约（前端 LargeFileReport 依赖）"
        );

        let file_keys: std::collections::BTreeSet<&str> = value["files"][0]
            .as_object()
            .expect("清单项是对象")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            file_keys,
            ["path", "size"].into_iter().collect(),
            "清单项字段名是 IPC 契约（前端 LargeFile 依赖）"
        );
    }

    #[test]
    fn report_carries_threshold_for_ui_copy() {
        let report = collect(&[], DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES);
        assert_eq!(report.threshold, DEFAULT_LARGE_FILE_THRESHOLD);
    }
}
