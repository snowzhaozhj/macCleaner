use crate::{Cli, Commands};
use mc_core::large_files::{LargeFileCollector, LargeFileReport, MAX_LARGE_FILES};
use mc_core::models::DirNode;
use mc_core::platform;

use anyhow::Result;
use humansize::{format_size, DECIMAL};
use std::path::{Path, PathBuf};

pub fn run(cli: &Cli) -> Result<()> {
    let (path, threshold_mb) = match &cli.command {
        Some(Commands::Analyze { path, threshold }) => {
            let p = path
                .as_ref().map_or_else(platform::get_home_dir, PathBuf::from);
            (p, *threshold)
        }
        _ => (platform::get_home_dir(), 100),
    };

    let threshold_bytes = threshold_mb * 1024 * 1024;

    if !path.exists() {
        anyhow::bail!("路径不存在: {}", path.display());
    }

    eprintln!("正在分析 {} ...\n", path.display());

    // 大文件收集**搭载在建树本来就要做的那次遍历上**，零额外 I/O：深过剪枝点的目录
    // 其体积已由 dir_size_fast 的全量 analyze_walk 走过一遍，顺手筛出超阈值文件即可。
    let mut collector = LargeFileCollector::new(threshold_bytes, MAX_LARGE_FILES);
    let tree = build_dir_tree(&path, 2, &mut collector)?;

    if cli.json {
        // --json 输出保持为 DirNode 的序列化（顶层就是树）。要携带大文件清单就必须把顶层
        // 包装成 { tree, large_files }，那是破坏性结构变更——见 plan Open Questions Q1，
        // 本版不做，故 JSON 分支照旧提前返回，大文件清单只影响文本输出。
        println!("{}", serde_json::to_string_pretty(&tree)?);
        return Ok(());
    }

    print_tree(&tree, 0, threshold_bytes);

    print!("{}", format_large_files_section(&collector.finish()));

    println!(
        "\n总计: {}",
        format_size(tree.size, DECIMAL),
    );

    Ok(())
}

fn build_dir_tree(
    path: &Path,
    max_depth: usize,
    collector: &mut LargeFileCollector,
) -> Result<DirNode> {
    build_dir_tree_recursive(path, 0, max_depth, collector)
}

fn build_dir_tree_recursive(
    path: &Path,
    depth: usize,
    max_depth: usize,
    collector: &mut LargeFileCollector,
) -> Result<DirNode> {
    let name = path
        .file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().to_string());

    let mut node = DirNode::new_dir(path.to_path_buf(), name);

    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(e) => {
            log::debug!("无法读取目录 {path:?}: {e}");
            return Ok(node);
        }
    };

    let mut children: Vec<DirNode> = Vec::new();

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };

        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };

        let child_path = entry.path();
        let child_name = entry.file_name().to_string_lossy().to_string();

        // 隐藏项跳过发生在 observe 之前——CLI 的分析树本就不含 `.` 开头的项，故隐藏目录
        // 整棵不被遍历。若只对隐藏**文件**破例 observe，会得到「隐藏文件能发现、隐藏目录里的
        // 不能」这种半吊子状态，比统一跳过更难解释。这是 CLI 与 TUI/GUI（走 analyze_walk，
        // 含隐藏项）的已知差异，见 plan KTD9 与 Risks；要改属独立变更（会改 --json 树形状）。
        if child_name.starts_with('.') {
            continue;
        }

        if meta.is_dir() {
            if depth < max_depth {
                let child = build_dir_tree_recursive(&child_path, depth + 1, max_depth, collector)?;
                children.push(child);
            } else {
                let size = dir_size_fast(&child_path, collector);
                let mut child = DirNode::new_dir(child_path, child_name);
                child.size = size;
                children.push(child);
            }
        } else if meta.is_file() {
            let size = meta.len();
            // 剪枝点之上的文件在这里 observe；剪枝点之下的由 dir_size_fast 覆盖，两者不重叠。
            collector.observe(&child_path, size, true);
            children.push(DirNode::new_file(child_path, child_name, size));
        }
    }

    children.sort_by_key(|c| std::cmp::Reverse(c.size));
    node.size = children.iter().map(|c| c.size).sum();
    node.children = children;

    Ok(node)
}

fn dir_size_fast(path: &Path, collector: &mut LargeFileCollector) -> u64 {
    // 语义与旧 create_walker 求和相同（lstat 取大小、不跟随符号链接、含隐藏项）。
    let mut total = 0u64;
    mc_core::analyze_walk(
        path,
        || false,
        |_name, path, size, is_file| {
            if is_file {
                total += size;
            }
            // 同一次遍历顺手收集大文件——这是「深过剪枝点的文件也能被发现」的实现要点。
            collector.observe(&path, size, is_file);
        },
    );
    total
}

fn print_tree(node: &DirNode, indent: usize, threshold: u64) {
    let prefix = "  ".repeat(indent);
    let size_str = format_size(node.size, DECIMAL);

    if node.is_file {
        let marker = if node.size >= threshold { " !!!" } else { "" };
        println!("{}{} — {}{}", prefix, node.name, size_str, marker);
    } else {
        println!("{}{} — {}", prefix, node.name, size_str);
        let top_n = 20;
        for child in node.children.iter().take(top_n) {
            print_tree(child, indent + 1, threshold);
        }
        if node.children.len() > top_n {
            println!("{}  ... 和 {} 个其他项", prefix, node.children.len() - top_n);
        }
    }
}

/// 渲染大文件段。无命中返回空串（不打印空标题）；被 limit 截断时标题必须带上**真实命中总数**，
/// 否则用户会把「显示的 200 个」当成「全部大文件」（R7 无静默截断）。
fn format_large_files_section(report: &LargeFileReport) -> String {
    use std::fmt::Write as _;

    if report.files.is_empty() {
        return String::new();
    }

    let threshold = format_size(report.threshold, DECIMAL);
    let mut out = if report.is_truncated() {
        format!(
            "\n大文件 (>= {threshold})，共 {} 个，显示最大 {} 个:\n\n",
            report.total_matched,
            report.files.len()
        )
    } else {
        format!("\n大文件 (>= {threshold}):\n\n")
    };

    for file in &report.files {
        // 写入 String 永不失败，忽略 Result（用 write! 而非 push_str(&format!) 省一次分配）。
        let _ = writeln!(
            out,
            "  {} — {}",
            file.path.display(),
            format_size(file.size, DECIMAL)
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_core::large_files::LargeFile;
    use std::fs;

    /// 建 `root/shallow.bin`（深度 1）与 `root/a/b/c/deep.bin`（深度 3），两者都超阈值；
    /// 另加一个低于阈值的小文件与一个空目录用于负向断言。
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("建临时目录");
        let root = dir.path();
        fs::write(root.join("shallow.bin"), vec![0u8; 2048]).expect("写浅层文件");
        fs::write(root.join("small.bin"), vec![0u8; 16]).expect("写小文件");
        let deep = root.join("a/b/c");
        fs::create_dir_all(&deep).expect("建深层目录");
        fs::write(deep.join("deep.bin"), vec![0u8; 4096]).expect("写深层文件");
        dir
    }

    fn scan(dir: &Path, threshold: u64) -> LargeFileReport {
        let mut collector = LargeFileCollector::new(threshold, MAX_LARGE_FILES);
        build_dir_tree(dir, 2, &mut collector).expect("建树");
        collector.finish()
    }

    fn names(report: &LargeFileReport) -> Vec<String> {
        report
            .files
            .iter()
            .filter_map(|f| f.path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect()
    }

    #[test]
    fn large_file_scan_covers_any_depth() {
        // 回归守卫：建树上限深度 2，而 deep.bin 在深度 3。旧实现只在 DirNode 树上找文件节点，
        // 深过剪枝点的文件不在树里，故一个都发现不了；现在它由 dir_size_fast 的遍历覆盖。
        let dir = fixture();
        let found = names(&scan(dir.path(), 1024));
        assert!(found.contains(&"shallow.bin".to_string()), "浅层大文件应被发现");
        assert!(found.contains(&"deep.bin".to_string()), "深层大文件也应被发现");
    }

    #[test]
    fn below_threshold_and_directories_excluded() {
        let dir = fixture();
        let report = scan(dir.path(), 1024);
        let found = names(&report);
        assert!(!found.contains(&"small.bin".to_string()), "低于阈值的文件不应出现");
        assert!(!found.contains(&"a".to_string()), "目录不应出现在大文件清单");
        assert_eq!(report.total_matched, 2, "只有两个文件超阈值");
    }

    #[test]
    fn section_is_empty_when_nothing_matched() {
        let dir = fixture();
        // 阈值高到无人命中。
        let report = scan(dir.path(), 1024 * 1024);
        assert!(report.files.is_empty());
        assert!(
            format_large_files_section(&report).is_empty(),
            "无命中时不该打印空标题"
        );
    }

    fn report_of(files: usize, total_matched: usize) -> LargeFileReport {
        LargeFileReport {
            files: (0..files)
                .map(|i| LargeFile {
                    path: PathBuf::from(format!("/f{i}")),
                    size: 2048,
                })
                .collect(),
            total_matched,
            threshold: 1024,
        }
    }

    #[test]
    fn section_omits_count_when_not_truncated() {
        let section = format_large_files_section(&report_of(3, 3));
        assert!(section.contains("大文件"));
        assert!(!section.contains("共 "), "未截断时不该出现「共 M 个」");
        assert!(section.contains("/f0"));
    }

    #[test]
    fn section_discloses_real_total_when_truncated() {
        let section = format_large_files_section(&report_of(2, 42));
        assert!(section.contains("共 42 个"), "必须披露未截断的真实总数");
        assert!(section.contains("显示最大 2 个"), "必须说明实际显示了几个");
    }

    #[test]
    fn json_output_shape_unchanged() {
        // --json 契约：顶层仍是 DirNode（无 tree/large_files 包装键），且树未被深化——
        // deep.bin 不在树里正是「建树策略未变」的证据（plan KTD9 / Q1）。
        let dir = fixture();
        let mut collector = LargeFileCollector::new(1024, MAX_LARGE_FILES);
        let tree = build_dir_tree(dir.path(), 2, &mut collector).expect("建树");
        let json = serde_json::to_string(&tree).expect("序列化");
        let value: serde_json::Value = serde_json::from_str(&json).expect("解析");
        let keys: std::collections::BTreeSet<&str> =
            value.as_object().expect("顶层是对象").keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["children", "is_file", "name", "path", "size"].into_iter().collect(),
            "顶层键应恰为 DirNode 的字段，不得新增包装键"
        );
        assert!(!json.contains("deep.bin"), "树不应被深化到剪枝点之下");
    }
}
