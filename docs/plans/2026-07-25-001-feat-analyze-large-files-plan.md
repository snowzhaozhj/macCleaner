---
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
execution: code
product_contract_source: ce-plan-bootstrap
type: feat
title: "feat: Analyze 大文件专项只读清单——跨层发现单文件占用"
date: 2026-07-25
depth: standard
origin: docs/plans/2026-07-23-001-feat-analyze-attribution-plan.md#scope-boundaries（Deferred 第一项）· docs/ideation/2026-07-05-beat-mole-product-directions.md#6
tracking: "beat-mole #6 的另一半（大文件只读增强）；留在文档、暂不建 issue"
---

# feat: Analyze 大文件专项只读清单——跨层发现单文件占用

## Summary

在 Analyze 里增加**跨层的超阈值大文件清单**：不必逐层下钻，直接看到「整个分析范围内最大的那些单个文件」——路径、大小、以及命中内置清理规则时的归因（分类名 + 安全字形），未命中显示中性「未识别」。

三面（CLI / TUI / GUI）消费 **core 的同一收集语义**，不各自实现阈值/上限/排序。这是 beat-mole roadmap #6 的另一半（归因半已由 PR #63 出货），也是上一个计划 `Deferred to Follow-Up Work` 的第一项。

**为什么现在做（排序理由）：** #6 的归因半刚落地、底座（分析树、置换渲染、归因查询、批量 IPC 模式）都在，本项是同一方向上边际成本最低的闭合项；roadmap 里排在它之前的 #1–#5 全部已出货，#7（`.mc.toml` 策略）在其后，#26 GUI epic 仍需先 brainstorm 定边界。诚实定位：这是**追平 + 打磨**（Mole 的 `mo analyze` 已有 large files），不是竞争性打赢。

**顺带修一个真实缺陷：** CLI `mc analyze` 现有的大文件清单（`crates/cli/src/commands/analyze.rs` 的 `find_large_files`）只在**深度 ≤ 2** 的 `DirNode` 树上递归找文件节点——而更深的目录在建树时只算了体积、不保留子节点。结果是 `~/Library/Developer/Xcode/DerivedData/<proj>/Build/.../big.o`、`~/Library/Containers/<app>/Data/.../store.db` 这类**深层大文件一个都发现不了**，恰是开发者最需要的那部分。修复零额外 I/O：这些深层目录的体积本来就已由 `dir_size_fast` 的全量 `analyze_walk` 走过一遍，只需在同一回调里顺手筛出超阈值文件。

**只读定位（与归因 PR 一脉相承）：** 清单**不提供**标记/删除入口。roadmap 原文即「大文件**只读**视图」；用户要删仍走既有树导航（清单给出完整路径）。这让本 PR 新增零个删除授权面。

---

## Problem Frame

Analyze 现在是**逐层目录体积树**：每层按体积降序，可下钻。三面都已有「当前层里 ≥100 MiB 的文件」行内高亮（TUI `crates/tui/src/ui/analyzer.rs` 的 `LARGE_FILE_THRESHOLD`、GUI `crates/gui/frontend/src/routes/Analyze.svelte` 的 `LARGE_FILE`），但高亮**只对当前可见层生效**。

于是「哪个单文件吃掉了 12 GB」这个问题必须靠人肉逐层下钻回答——而单文件大占用天然分布在深处（VM 镜像、模型权重、Xcode 产物、容器数据库、录屏）。目录体积树擅长回答「哪个目录大」，不擅长回答「哪个文件大」，这是两个不同的问题。

三处现状缺口：

| 面 | 现状 | 缺口 |
| --- | --- | --- |
| CLI | 有大文件清单，但只覆盖深度 ≤ 2 | 深层大文件完全发现不了 |
| TUI | 仅当前层 `⚠` 行内高亮 | 无跨层清单 |
| GUI | 仅当前层 `.large` 名称着色 | 无跨层清单 |

**要解决的**：跨层的「最大单文件」只读发现，三面同源。

**不解决的**（见 Scope Boundaries）：重复文件、从清单删除、清单跳转到树中位置、自定义阈值 UI、treemap。

---

## Requirements

- **R1** — core 提供**单一**大文件收集语义：给定阈值与条数上限，产出按大小降序的文件清单，并同时给出**命中总数**（即使清单被上限截断）。目录聚合体积不算大文件——只有 `is_file` 的 entry 参与。
- **R2** — 同一语义覆盖**两种数据源**且结果一致：① 流式（遍历回调逐个喂入，供 CLI 挂在既有 `analyze_walk` 上）；② 已建好的 `DirNode` 树（供 TUI/GUI 从内存树收集）。两者不得各写一份阈值/排序/截断逻辑。
- **R3** — CLI `mc analyze` 的大文件清单（**文本输出**）覆盖**任意深度**（修复现有深度 ≤ 2 的残缺），且不增加任何额外文件系统遍历。`--json` 输出保持不变（见 Q1）。
- **R4** — TUI 在 Analyze（`Analyzing` 与 `AnalyzingLive` 两态）提供大文件清单视图：可滚动、显示完整路径 + 大小 + 归因，**纯只读**。
- **R5** — GUI 在 Analyze 就绪态提供大文件清单区块：显示路径 + 大小 + 归因标签（复用 `AttributionTag`），**纯只读**。
- **R6** — **只读边界**：清单不写入 `marked`/`marked` 映射、不影响预选、不提供删除入口、不参与任何删除授权。删除路径完全不变（TUI `confirm_accept` → `deletion_evidence_for_paths`；GUI `classify_marked` → `delete_marked`）。
- **R7** — **无静默截断**：清单被条数上限截断时，UI 必须显式披露「共 M 个，显示最大 N 个」。未截断时不显示冗余计数。
- **R8** — 归因只信 `builtin_rules()`，与 [Analyze 未知路径] / [用户叠加规则] 同一信任边界：用户叠加规则不能让某个大文件显示为「可清理归类」。未命中即「未识别」，绝不呈现为 Safe 或可删。
- **R9** — 清单在增量建树进行中获取是安全的：按值快照，不持有树引用、不依赖 `children` 索引，与 `size_desc_order` 置换底座（见 `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md`）不冲突。

---

## Key Technical Decisions

- **KTD1 — 一个收集器，两个入口。** core 新增 `crates/core/src/large_files.rs`：`LargeFileCollector { threshold, limit }` 提供 `observe(path, size, is_file)` 与 `finish() -> LargeFileReport`；`large_files_from_tree(&DirNode, threshold, limit)` 内部**递归喂给同一个 collector** 后 `finish()`。阈值判定、降序、截断、总数统计**只在 collector 里存在一份**。
  - _Rationale:_ 两种数据源（遍历流 / 已建树）不可避免，但语义分家就会漂移——CLI 说「≥100 MB」而 TUI 说「>100 MiB」这类不一致正是本仓一贯要封的（参见 [[forcing-one-trust-axis-misses-sibling-axis]] 的教训：同一属性在每个消费面都要问一次）。`large_files_from_tree` 是 collector 的薄封装而非平行实现，U1 用「同一批数据两条路径结果相等」的测试把这层关系钉死。

- **KTD2 — 阈值与上限收敛到 core 常量，GUI 前端用静态解析测试锚定而非运行时回传。** `DEFAULT_LARGE_FILE_THRESHOLD = 100 * 1024 * 1024`（100 MiB）与 `MAX_LARGE_FILES = 200` 定义在 core。TUI 的 `LARGE_FILE_THRESHOLD` 直接改为引用 core 常量（同一 Rust workspace，编译期即单一真源）。GUI 前端**保留**一个 TS 常量，但由一条 vitest **静态解析** `crates/core/src/large_files.rs` 取出 `DEFAULT_LARGE_FILE_THRESHOLD` 的字面值并断言相等——改 core 不改前端即红。CLI 的 `--threshold`（MB，已存在，见 `crates/cli/src/main.rs:42`）继续作为 CLI 侧覆盖值——**不造新参数**。
  - _Rationale:_ 同一个「大文件」概念现在在三处各写一遍数字，任何一次调阈值都会漏改。GUI 侧最初的设想是「由后端命令回传阈值」，但那与 U4 的**惰性加载**直接矛盾：`large_files` 只在用户首次展开区块时才调用，而**行内高亮在普通浏览时就要着色**——回传方案下浏览态根本还没有阈值可用。静态解析守卫解决同一个漂移问题而不引入任何运行时管道，且复用本仓已有的姿势（`e2e/contract.test.ts` 就是靠解析 Rust 源文件守卫 IPC 契约）。报告里回传的 `threshold` 仍然有用——它只服务于区块头部的文案（「大文件 ≥ 100 MB」），不服务于行内高亮。

- **KTD3 — 截断用「全量收集后排序截断」，不用堆。** collector 内部累积所有命中项，`finish()` 时降序排序并截断到 `limit`，同时返回未截断的 `total_matched`。
  - _Rationale:_ 100 MiB 门槛下命中项的物理量级有硬上限——命中 1 万个就意味着 ≥1 TB 的大文件，几千条 `(PathBuf, u64)` 不到 1 MB 内存。`BinaryHeap` 的渐进优势在这个量级换不来任何可感收益，只换来更难读的代码和更容易写错的等值序。选简单方案并把理由记在代码注释里，避免后来者「优化」成堆。

- **KTD4 — 排序稳定：等大小保持发现序。** 与 `IncrementalTreeBuilder::finalize` 和 `size_desc_order` 一致（都用稳定排序 + `Reverse(size)`）。
  - _Rationale:_ 等值抖动会让清单在两次快照间无谓重排，用户以为内容变了。既有两处排序已经是这个契约，第三处必须对齐。

- **KTD5 — TUI 用「进入面板时快照一次」，面板内不随流刷新。** 面板状态 `App.large_files: Option<LargeFilePanel>` 持有 `LargeFileReport` 的**值拷贝** + `cursor` + 快照时的已发现文件数；`AnalyzingLive` 下打开即对当前部分树快照，标题标注快照时点（如「快照于 12.3 万文件」）。
  - _Rationale:_ 逐帧对整树递归是 O(n)——既有列表渲染专门做了「只为可见行构建 ListItem」的 O(visible) 优化（`analyzer.rs` 的视口注释），在它旁边放一个每帧 O(百万) 的递归会直接掉帧。快照也顺带满足 R9：值拷贝不持有树引用，与增量重排彻底解耦。代价是面板内容不实时——用标题的快照时点诚实标注，关闭再打开即刷新。

- **KTD6 — GUI 走后端命令，不在前端 TS 重实现递归。** 新增 `#[tauri::command] large_files(limit) -> LargeFileReport`，从 `AppState.last_analyze` 槽读**权威树**后调 core。前端只渲染，不自己遍历 `tree`。
  - _Rationale:_ 前端确实持有整棵树（`analyze` 返回值），前端递归看起来更省一次 IPC——但那就是第二份收集实现，阈值/上限/排序会各自演进（正是 [[per-component-guards-miss-cross-surface-races]] 的形状：同一动作多入口时护栏要上提到共享祖先）。另外 `last_analyze` 是 `prune_skipped` 之后的树，与删除端同源；前端树虽同源但依赖前端不再变形这一额外假设。返回 ≤200 条，IPC 开销可忽略。

- **KTD7 — 归因不进 core 的 `LargeFile`，由 UI 侧按需查。** `LargeFile { path, size }` 只有这两个字段；归因经既有 `attributions_for_paths`（TUI 直接调，只查可见窗口）与既有 `attribute_nodes` 命令（GUI 对清单里的 ≤200 条批量查一次）获取。
  - _Rationale:_ 收集与归因语义正交，耦合进来会让 core 的收集函数被迫加载规则表、并让 `LargeFile` 变成一个跨越两种语义的复合类型。复用既有归因入口也意味着 R8 的信任边界（只信 `builtin_rules`）**自动继承**，不需要在新代码里重述一遍——新增一份归因查询才是风险。

- **KTD8 — `LargeFile` / `LargeFileReport` 可直接作传输类型（derive serde）。** 与刻意**不** derive serde 的 `rules::Attribution`（IPC 前映射成 `NodeAttribution`）不同。
  - _Rationale:_ `Attribution` 携带 `SafetyLevel`，上线前必须把「未命中」投影成 `None` 以免被前端误读为可删；`LargeFile` 只有路径与字节数，不含任何安全/预选语义，没有需要在边界上收窄的东西。在类型注释里写明这个区别，避免后来者照抄 `Attribution` 的模式做无用映射，也避免反向照抄本类型给带安全语义的类型加 serde。

- **KTD9 — CLI 保持现有建树策略，只挂 collector；不统一成 `analyze_walk` + `IncrementalTreeBuilder`。** collector 在 CLI 的两条既有遍历路径上接线：`build_dir_tree_recursive` 的 `is_file` 分支（覆盖浅层文件）与 `dir_size_fast` 的 `analyze_walk` 回调（覆盖深层文件）。
  - _Rationale:_ 把 CLI 也改成 TUI/GUI 那套全量建树，确实能让三面**完全**同源并顺带修掉隐藏项差异——但会带两个真实回归：① `mc analyze --json` 当前输出深度 ≤ 2 的树（小），改成整树后对 `~` 会产出上百 MB JSON，是输出契约的破坏性变更；② 整树驻留内存（TUI 已付这个代价，CLI 一次性命令没必要）。取小改动、零契约变更，把统一遍历列入 Deferred。
  - _代价（诚实）：_ CLI 建树跳过 `.` 开头的项，故前两层的隐藏**目录**（如 `~/.docker`、`~/.ollama`）整棵不被遍历，其中的大文件 CLI 发现不了，而 TUI/GUI 走 `analyze_walk`（含隐藏项）能发现。这是**既有**的 CLI 行为差异，本 PR 不引入也不修复，但必须在 Risks 与 Scope Boundaries 里写明，避免「三面同源」被误读为「三面结果逐字节相同」。

- **KTD10 — 递归收集用显式工作栈，不用语言递归。** `large_files_from_tree` 遍历树时用 `Vec` 作栈迭代。
  - _Rationale:_ `IncrementalTreeBuilder` 已经为「深链不爆栈」付过一次代价（其 `insert_or_stash` 的显式队列 + 500 层深链测试）。新的树遍历直接沿用同一姿势，U1 补一条同形状的深链测试。

---

## High-Level Technical Design

两种数据源汇聚到同一收集语义，再分发给三个消费面：

```mermaid
flowchart TD
    subgraph 数据源
      A["CLI: build_dir_tree 的 read_dir<br/>（浅层文件）"]
      B["CLI: dir_size_fast 的 analyze_walk<br/>（深层文件，零额外 I/O）"]
      C["TUI: AppState 的 tree_root<br/>（增量/已 finalize）"]
      D["GUI: last_analyze 槽的权威树<br/>（prune_skipped 后）"]
    end

    A -->|observe| E
    B -->|observe| E
    C --> F
    D --> F

    E["LargeFileCollector<br/>阈值 · 降序 · 截断 · 总数"]
    F["large_files_from_tree<br/>（显式栈遍历 → 逐个 observe）"]
    F --> E
    E -->|finish| G["LargeFileReport<br/>{ files: ≤200, total_matched }"]

    G --> H["CLI 文本段<br/>共 M 个 / 显示最大 N"]
    G --> I["TUI 覆盖层面板<br/>快照 + 光标滚动"]
    G --> J["GUI 大文件区块<br/>LargeFiles.svelte"]

    I -.->|可见窗口路径| K["attributions_for_paths<br/>（既有，只信 builtin_rules）"]
    J -.->|≤200 条批量| L["attribute_nodes 命令<br/>（既有）"]

    style E fill:#2d4a6b,stroke:#8ab4f8,color:#fff
    style G fill:#2d4a6b,stroke:#8ab4f8,color:#fff
```

只读边界的数据流位置——归因与清单都在**浏览态**这一侧，删除授权链完全不变：

```mermaid
flowchart LR
    subgraph 浏览态["浏览态（本 PR 新增只在此侧）"]
      M["大文件清单"] --> N["归因标注"]
    end
    subgraph 授权态["删除授权（本 PR 零改动）"]
      O["marked 标记集"] --> P["deletion_evidence_for_path(s)<br/>fail-closed 重分类"]
      P --> Q["type-to-confirm（含 Risky 时）"]
      Q --> R["Engine::clean → 废纸篓"]
    end
    M -.->|"✗ 无连线：清单不写 marked"| O
    style M fill:#2d4a6b,stroke:#8ab4f8,color:#fff
    style O fill:#6b2d2d,stroke:#f88,color:#fff
```

---

## Assumptions

无上游 requirements 文档，以下是规划时替用户做的判断（headless 运行，未逐项确认）；实现前若有异议应先改计划：

- **A1** — 首版**纯只读**（清单无标记/删除入口）。依据 roadmap 原文「大文件**只读**视图」，且这样新增零删除授权面。
- **A2** — 三面（CLI/TUI/GUI）本 PR 一次覆盖，而非先做一面。依据本仓一贯的跨面对齐约束（同一能力不允许只有一面有）。
- **A3** — 阈值不新增 UI 调节：CLI 复用既有 `--threshold`，TUI/GUI 用 core 默认 100 MiB。调节 UI 列入 Deferred。
- **A4** — 上限 200 条，配 R7 的显式披露。
- **A5** — TUI 采用覆盖层（overlay）而非替换列表区，按键 `F`（`Analyzing` / `AnalyzingLive` 两态均未占用 `F`；已占用为 j/k/h/l/g/G/Space/d/x/q/Enter/Backspace/^u/^d/?）。
- **A6** — GUI 采用默认折叠的区块 + 独立组件 `LargeFiles.svelte`（`Analyze.svelte` 已 831 行，延续 PR #61 的组件化方向）。

---

## Implementation Units

### U1. core 大文件收集语义

**Goal:** 提供阈值 + 上限 + 降序 + 总数统计的单一收集实现，覆盖流式与树两种数据源。

**Requirements:** R1, R2, R7（数据侧）, R9（按值快照）; KTD1, KTD2, KTD3, KTD4, KTD8, KTD10

**Dependencies:** 无

**Files:**
- `crates/core/src/large_files.rs`（新建：`LargeFile`、`LargeFileReport`、`LargeFileCollector`、`large_files_from_tree`、`DEFAULT_LARGE_FILE_THRESHOLD`、`MAX_LARGE_FILES`；含 `mod tests`）
- `crates/core/src/lib.rs`（加 `pub mod large_files;`，并按既有风格 `pub use` 常用项）

**Approach:**
- `LargeFile { path: PathBuf, size: u64 }`，`LargeFileReport { files: Vec<LargeFile>, total_matched: usize, threshold: u64 }`——`threshold` 随报告回传，让 UI 的披露文案不必各自重算单位（GUI 前端尤其需要，见 KTD2）。两者 derive `Serialize`/`Deserialize`（KTD8 的注释写明与 `Attribution` 的区别）。
- `LargeFileCollector::new(threshold, limit)`；`observe(&mut self, path, size, is_file)` 只在 `is_file && size >= threshold` 时累积并 `total_matched += 1`；`finish(self) -> LargeFileReport` 稳定降序排序后截断到 `limit`。
- `large_files_from_tree(root, threshold, limit)`：显式 `Vec` 栈遍历（KTD10），对每个节点 `observe`，末尾 `finish`。
- 阈值语义 `>=`（与既有 TUI `child.size >= LARGE_FILE_THRESHOLD` 一致；GUI 前端现用 `>`，本 PR 统一到 `>=` 并在 U4 说明这一 1 字节边界的口径统一）。

**Patterns to follow:** `crates/core/src/tree_builder.rs`（显式栈避免深递归、稳定 `sort_by_key(Reverse(size))`、模块级「为什么」注释密度）；`crates/core/src/rules.rs` 的 `attributions_for_paths`（批量入口的文档姿势）。

**Test scenarios:**
- 阈值边界：`size == threshold` 命中；`size == threshold - 1` 不命中。
- 目录 entry（`is_file == false`）即使 size 极大也**永不**进入清单——目录聚合体积不是大文件。
- 降序排序正确，且等大小项保持**发现序**（稳定性契约，KTD4）。
- 上限截断：喂入 `MAX_LARGE_FILES + 50` 个命中项，`files.len() == MAX_LARGE_FILES`、`total_matched == MAX + 50`，且保留的确实是最大的那 200 个（断言最小保留项 > 被丢弃的最大项）。
- 未截断时 `total_matched == files.len()`（U2/U3/U4 的披露逻辑依赖这个等式判断是否需要显示计数）。
- 两条路径同结果：同一组 `(path, size, is_file)` 分别经 ① 逐个 `observe` ② 组装成 `DirNode` 树后 `large_files_from_tree`，两个 `LargeFileReport` 相等（KTD1 的关系守卫）。
- 空树 / 全部低于阈值 → `files` 空且 `total_matched == 0`。
- 500 层深链树不爆栈，且最深处的大文件被收集到（KTD10）。
- `limit == 0` 时 `files` 空但 `total_matched` 仍为真实命中数（防御性，避免调用方传 0 导致计数也归零）。

**Verification:** `cargo test -p mc-core large_files::` 全绿；`cargo clippy -p mc-core --all-targets` 无警告。

---

### U2. CLI 接线——修深层大文件发现残缺

**Goal:** `mc analyze` 的大文件清单覆盖任意深度，零额外遍历，并按 R7 披露截断。

**Requirements:** R1, R2, R3, R7; KTD1, KTD2, KTD9

**Dependencies:** U1

**Files:**
- `crates/cli/src/commands/analyze.rs`（删除本地 `find_large_files` / `find_large_files_recursive`；`build_dir_tree*` 与 `dir_size_fast` 增加 `&mut LargeFileCollector` 参数；新增纯函数 `format_large_files_section`；含新增 `mod tests`）
- `crates/cli/Cargo.toml`（新增 `[dev-dependencies] tempfile = "3"`——core/tui 已用同版本）

**Approach:**
- 在 `run` 里创建一个 collector（threshold 取 `--threshold` 换算的字节数，limit 取 `MAX_LARGE_FILES`），穿过整个建树过程，末尾一次 `finish()`。
- 两处 `observe` 接线：① `build_dir_tree_recursive` 的 `meta.is_file()` 分支；② `dir_size_fast` 的 `analyze_walk` 回调（那里已有 `is_file` 与 `size`）。深层覆盖由 ② 提供，这是 R3 的实现要点。
- `--json` 输出**完全不变**（顶层仍是 `DirNode` 的序列化）：现有实现是 `serde_json::to_string_pretty(&tree)`，顶层就是树本身，要携带大文件清单就必须把顶层包装成 `{ tree, large_files }` —— 那是**破坏性**结构变更。本 PR 不做，见 Open Questions Q1。因此 `--json` 分支照旧提前返回，大文件清单只影响**文本**输出。
- 文本输出把现有「大文件」段替换为 `format_large_files_section` 的结果。
- `format_large_files_section(report) -> String` 为纯函数以便单测：无命中返回空串（不打印空标题）；未截断时标题为 `大文件 (>= X)：`；截断时为 `大文件 (>= X)，共 M 个，显示最大 N 个：`。

**Execution note:** 先写「深度 3 的大文件能被发现」这条失败测试（它在当前代码下必然红），再接线让它变绿——这是本单元要修的缺陷的直接证据。

**Patterns to follow:** `crates/cli/src/commands/purge.rs` / `orphans.rs` / `history.rs` 的 `mod tests` 组织方式（CLI 层测纯函数，不测 IO 编排）。

**Test scenarios:**
- **回归守卫（先红）**：`tempfile` 建 `root/a/b/c/big.bin`（深度 3，超阈值）+ `root/shallow.bin`（深度 1，超阈值），断言两者都出现在报告里。这条断言在接线前会因 `big.bin` 缺失而失败——先看到它红，是本单元修复生效的证据（测试本身只断言新行为，不描述旧行为）。
- 低于阈值的文件不出现；目录不出现。
- `format_large_files_section`：无命中 → 空串。
- `format_large_files_section`：`total_matched == files.len()` → 标题**不含**「共 M 个」。
- `format_large_files_section`：`total_matched > files.len()` → 标题含真实的 M 与 N 两个数字。
- `--json` 契约未破：`--json` 分支的输出仍是 `DirNode` 的序列化（顶层是树，无新增包装键），且树最大深度仍为 2。

**Verification:** `cargo test -p mc` 全绿；`cargo clippy -p mc --all-targets` 无警告；手动 `cargo run -p mc -- analyze ~ --threshold 500` 能列出深层大文件（对照 `find ~ -type f -size +500M` 抽查若干条）。

---

### U3. TUI 大文件覆盖层面板

**Goal:** Analyze 两态（`Analyzing` / `AnalyzingLive`）均可按 `F` 打开跨层大文件清单，可滚动、带归因、纯只读。

**Requirements:** R4, R6, R7, R8, R9; KTD2, KTD5, KTD7

**Dependencies:** U1

**Files:**
- `crates/tui/src/app.rs`（新增 `LargeFilePanel { report, cursor, at_file_count }` 与 `App.large_files: Option<LargeFilePanel>`；`App::new` 初始化；光标移动/clamp 辅助方法）
- `crates/tui/src/lib.rs`（键分发：面板打开时**先**拦截按键，与 `show_help` 同一层次；`F` 打开时对当前 `tree_root` 快照；进入 `Sorting` 时关闭面板）
- `crates/tui/src/mouse.rs`（**必须**把面板加入既有覆盖层守卫 `if app.show_help || app.filter_active { return; }`，见 Approach 的鼠标条）
- `crates/tui/src/ui/analyzer.rs`（`LARGE_FILE_THRESHOLD` 改为引用 core 常量）
- `crates/tui/src/ui/large_files.rs`（新建：覆盖层渲染）
- `crates/tui/src/ui/mod.rs`（`draw` 里在 analyzer 之后绘制面板覆盖层，位置与 `draw_help_overlay` 同层）
- `crates/tui/src/keymap.rs`（两个 Analyze 态各加 `F 大文件` hint，priority 2）

**Approach:**
- 打开时 `large_files_from_tree(tree_root, DEFAULT_LARGE_FILE_THRESHOLD, MAX_LARGE_FILES)` 取**值快照**存入面板（KTD5/R9），同时记录当时的已发现文件数用于标题。
- 面板打开时按键拦截：`j/k/^d/^u/g/G` 滚动，`Esc/F/q` 关闭，**其余键一律吞掉**——尤其 `x`（删除）、`Space/d`（标记）在面板打开时必须无效（R6 的按键层守卫）。
- **鼠标也必须拦截（R6 的第二入口，勿漏）**：`crates/tui/src/mouse.rs:45` 的既有覆盖层守卫是**显式标志白名单** `if app.show_help || app.filter_active { return; }`。面板是第三个覆盖层，若不加入该条件，覆盖层之下的 analyzer 列表仍会接收左键点击并**命中标记**（`path_at_display_index` 是键盘与鼠标共用的标记路径）——只读边界会从鼠标这一侧漏空。这正是 [[per-component-guards-miss-cross-surface-races]] 的形状：护栏必须上提到所有共享该动作的入口，不能只加在按键分发。
- 状态转移：进入 `Sorting`（扫描完成触发 finalize，或 live 删除前的 finalize）时**关闭面板**。理由有二——① 快照来自旧树，跨过 finalize 后语义过期；② `Sorting` 屏的按键语义是 `Esc/Backspace` 取消并返回，若面板仍在拦截按键会把取消键吞掉，用户会觉得界面卡死。
- 渲染沿用既有姿势：`chrome::list_visible_height` / `chrome::window_start` 取可见窗口，只为可见行构建 `ListItem`；归因经 `attributions_for_paths` 只查**可见窗口**路径（KTD7）；安全字形/色走 `theme::safety_symbol` / `theme::safety_color`；路径列用 `text::fit_width` 按显示宽度裁剪（CJK 双宽，沿用 KTD9 教训）。路径过长时保留尾部（文件名比前缀更有信息量）。
- 标题：`大文件 ≥ 100 MB`；截断时追加 `（共 M 个，显示最大 200）`；`AnalyzingLive` 下追加快照时点 `· 快照于 N 个文件`。
- 空清单：面板显示中性空态文案（如「未发现超过 100 MB 的文件」），不显示为异常。

**Patterns to follow:** `crates/tui/src/ui/mod.rs` 的 `draw_help_overlay`（覆盖层布局与关闭语义）；`crates/tui/src/ui/analyzer.rs` 的 `render_children_list`（视口 O(visible) 构建、归因列渲染、`fit_width` 用法）。

**Test scenarios:**
- **只读（R6，按键入口）**：面板打开时按 `x` 不弹确认框（`app.confirm_delete` 仍为 `None`）；按 `Space` / `d` 不改变 `app.marked`。
- **只读（R6，鼠标入口）**：面板打开时对 analyzer 列表行坐标发左键点击，`app.marked` 不变（若守卫漏加，此测试在实现前必然红——它是 F1 类漏洞的回归锚）。
- **只读（R6）**：打开并关闭面板前后 `marked`、`nav_path`、`cursor` 全部不变。
- **状态转移**：面板打开时进入 `Sorting`，面板被关闭（`app.large_files` 为 `None`），且 `Sorting` 的 `Esc` 取消键正常生效（不被覆盖层吞掉）。
- **快照语义（KTD5）**：打开面板后再喂入若干 `AnalyzeEvent::Entry`（含一个超阈值大文件），面板内容**不变**；关闭再打开后新文件出现。
- 归因：清单里命中内置规则的路径渲染出分类名 + 安全字形；未命中渲染中性占位（不显示 Safe、不留空到误导）。
- 截断披露（R7）：`total_matched > files.len()` 时标题含「共 M」；相等时不含。
- 光标 clamp：空清单下 `j/k` 不 panic；单项清单光标恒 0；项数超一屏时 `G` 到末项、`g` 回首项、`^d/^u` 翻页且不越界。
- keymap：两个 Analyze 态的 `hints_for` 都含 `F` 大文件条目。
- `AnalyzingLive` 下打开面板不影响后台建树（打开期间仍能收到事件、关闭后树完整）。

**Verification:** `cargo test -p mc-tui` 全绿；`cargo clippy -p mc-tui --all-targets` 无警告；手动 `cargo run -p mc` → Analyze → 扫描中与就绪后各按一次 `F`，滚动、关闭、确认标记与导航状态未变，且面板打开时**鼠标点击列表区不产生标记**。

---

### U4. GUI 大文件区块

**Goal:** GUI Analyze 就绪态提供跨层大文件清单区块，带归因标签，纯只读。

**Requirements:** R5, R6, R7, R8; KTD2, KTD6, KTD7, KTD8

**Dependencies:** U1

**Files:**
- `crates/gui/src/commands/analyze.rs`（新增 `#[tauri::command] large_files(app, limit) -> Result<LargeFileReport, String>`：从 `last_analyze` 槽读树后调 core；含 `mod tests` 新增用例）
- `crates/gui/src/lib.rs`（`generate_handler!` 注册 `commands::analyze::large_files`）
- `crates/gui/frontend/src/lib/ipc.ts`（`LargeFile` / `LargeFileReport` 类型 + `largeFiles(limit)` 包装）
- `crates/gui/frontend/src/lib/LargeFiles.svelte`（新建：默认折叠区块，展开时拉取清单 + 归因）
- `crates/gui/frontend/src/routes/Analyze.svelte`（`ready` 态挂载该组件；`LARGE_FILE` 常量保留但比较符从 `>` 改为 `>=` 与 core 对齐）
- `crates/gui/frontend/src/lib/large-file-threshold.test.ts`（新建：静态解析 core 的 `DEFAULT_LARGE_FILE_THRESHOLD` 并断言前端常量相等，KTD2）
- `crates/gui/frontend/e2e/analyze.spec.ts`（新增只读 / 渲染 / 披露 / 空态用例）

**Approach:**
- 命令内锁 `last_analyze` 的临界区**只做树读取 + 收集**，无分析结果时返回明确错误（与既有 `无分析结果可删除` 同姿势）；`limit` 由前端传 `MAX_LARGE_FILES`，后端对其做上限夹紧（不信任前端传入的超大值）。
- 区块默认折叠，首次展开才拉取（避免 ready 后立刻多一次 IPC）；拿到清单后对其路径调既有 `attributeNodes` **一次**批量查归因（KTD7），用 `AttributionTag` 渲染。
- 每行：文件名 + 折叠中段的完整路径（复用 `PathText`）+ 大小（`formatBytes`）+ 归因标签 + `CopyButton`（复制路径——这是「只读」下把路径交给用户的方式，替代跳转）。
- 行**不可点选、无复选框**（R6）：不绑定任何写 `marked` 的处理器。
- 头部：`大文件 · N 项`；截断时 `大文件 · 共 M 项（显示最大 200）`；阈值文案用报告回传的 `threshold` 渲染（不复用行内高亮的前端常量，见 KTD2）；空清单显示中性空态。

**Patterns to follow:** `crates/gui/frontend/src/lib/SkippedNoPermission.svelte`（只读信息区块的组件形状，PR #61 组件化后的样式）；`crates/gui/src/commands/analyze.rs` 的 `attribute_nodes` / `classify_marked`（批量命令 + 锁内最小临界区）；`crates/gui/frontend/e2e/analyze.spec.ts` 现有归因用例的 mock 姿势。

**Test scenarios:**
- Rust：无分析结果（槽为空）时 `large_files` 返回错误，不 panic。
- Rust：给定手工组装的树，返回清单按大小降序、只含文件、`total_matched` 正确。
- Rust：前端传入超大 `limit` 被夹紧到 `MAX_LARGE_FILES`。
- e2e：ready 态展开区块 → 调用了 `large_files`；渲染出各行的文件名、大小、归因标签（命中）与中性标签（未命中）。
- e2e **只读（R6）**：点击大文件行后 `marked` 计数不变（确认按钮仍不可用 / 计数文案不变），且**未**调用 `classify_marked`。
- e2e 披露（R7）：mock `total_matched > files.length` → 头部出现「共 M」；相等 → 不出现。
- e2e 空态：mock 空清单 → 显示中性空态文案，不显示错误。
- e2e 惰性：未展开区块时**不**调用 `large_files`（并佐证 KTD2：行内高亮在未展开、无阈值回传时依然工作）。
- vitest：前端 `LARGE_FILE` 常量与静态解析出的 core `DEFAULT_LARGE_FILE_THRESHOLD` 相等（KTD2 的漂移守卫；故意改一侧应变红）。
- `contract.test.ts` 自动守卫命令三方一致（新命令只需命名/参数对齐，无需新增用例）。

**Verification:** `cargo test -p mc-gui` 全绿；`cargo clippy -p mc-gui --all-targets` 无警告；`npm test`（vitest 含 contract）与 `analyze.spec.ts` 的 Playwright 用例通过（沙箱下按 [[gui-e2e-sandbox-webserver-workaround]]：手动起 dev server + `PW_NO_WEBSERVER=1`）；手动跑 GUI 展开区块核对清单与树里的大文件一致。

---

## Scope Boundaries

**In scope:**
- core 单一大文件收集语义（流式 + 树两入口，同一阈值/上限/排序/计数）。
- CLI 深层大文件发现修复 + 截断披露 + `--json` 增加 `large_files` 字段。
- TUI 覆盖层清单（快照、可滚动、带归因、只读）。
- GUI 折叠区块清单（带归因、只读、可复制路径）。
- 把三处硬编码的 100 MiB 阈值收敛到 core 常量。

**Deferred to Follow-Up Work:**
- **从清单跳转到树中该文件所在层**（路径 → `nav_path` 翻译 + 光标定位）——交互价值高但涉及导航状态翻译，独立增量。
- **从清单标记/删除**——需要复核多入口共享删除动作的护栏位置（[[per-component-guards-miss-cross-surface-races]]），且与 A1 的只读定位冲突，独立决策。
- **CLI 遍历统一到 `analyze_walk` + `IncrementalTreeBuilder`**（顺带修隐藏目录不参与分析）——涉及 `--json` 输出契约与内存占用变更，见 KTD9。
- **`--json` 携带大文件清单**——需把顶层从 `DirNode` 包装成 `{ tree, large_files }`，是破坏性结构变更，见 Open Questions Q1。
- **TUI/GUI 的阈值调节 UI**（滑杆/输入框）。
- **按扩展名/类型分组**、**treemap 可视化**、**大文件年龄维度**（「3 年没动过的 8 GB 视频」）。
- **重复文件视图**——roadmap 明确最后做。

**Outside this product's identity（永不做或明确排除）:**
- 大文件清单**驱动自动预选或自动删除**——违反 [安全分级] 的预选解耦；大文件绝大多数是用户数据。
- 让用户叠加规则影响清单里的归因显示——违反 R8 信任边界。
- 重复文件默认预选（roadmap 尾注：永不预选）。

---

## Open Questions

- **Q1（非阻塞，实现后可独立决策）— `mc analyze --json` 是否应该携带大文件清单？** 携带就必须把顶层从 `DirNode` 包装成 `{ tree, large_files }`，破坏所有现有 `--json` 解析方。本 PR 取零破坏路径（JSON 不变，清单只进文本输出）。若判定 JSON 用户确实需要清单，两条备选：① 接受破坏并升一次输出版本；② 加独立子命令/开关（如 `analyze --large-files --json`）只输出清单，保持 `analyze --json` 原义。**实现时不要自行选择 ① 或 ②** —— 按本计划保持 JSON 不变即可。

---

## System-Wide Impact

- **core → 三面的新契约**：`large_files` 模块是纯增量的只读入口，不改任何既有签名，故清理/删除/归因路径零回归风险。唯一的既有代码改动是 TUI/GUI 两处阈值常量改为引用 core（KTD2），由 U3/U4 的渲染测试覆盖。
- **CLI 输出契约**：只有**文本**输出变化——「大文件」段内容变多（深层文件现在可见）、标题在截断时追加计数。`--json` 输出**逐字节语义不变**（顶层仍是 `DirNode`），故任何解析 `--json` 的脚本零影响；代价是 JSON 用户暂时拿不到大文件清单，见 Open Questions Q1。
- **安全模型**：本 PR 不新增任何删除入口，只读边界（R6）是最重要的不变量——评审重点核对「清单是否被误接进 `marked`/预选/删除授权任一路径」。守卫覆盖**每个入口**而非每个组件：TUI 两条（按键层 + 鼠标层，后者因 `mouse.rs` 的覆盖层白名单必须显式加入面板）、GUI 一条（点击行不改 `marked` 且不调 `classify_marked`）。
- **性能**：CLI 零额外 I/O（挂在既有遍历上）；TUI 快照为 O(n) 但只在开面板时一次（KTD5）；GUI 一次 IPC + 一次批量归因。注意本机 EDR 会放大 syscall 测量（[[dev-mac-has-edr-distorts-perf]]），不要据本机数据对收集路径过早优化。

---

## Risks & Dependencies

- **风险：清单被当成「可删清单」。** 大文件绝大多数是用户数据（视频、镜像、模型权重），若 UI 暗示可删会诱导误删。缓解：零删除入口（R6）；未命中规则显示中性「未识别」而非留白；文案不出现「可清理/可安全删除」；三面各一条只读测试 + 评审核对。
- **风险：CLI 与 TUI/GUI 结果不完全一致。** CLI 建树跳过前两层的 `.` 开头项，故隐藏目录（`~/.docker`、`~/.ollama`）内的大文件 CLI 发现不了，TUI/GUI 能（KTD9 的代价）。缓解：写入 Deferred 与本节；CLI 输出文案不宣称「全盘所有大文件」。**不要**在实现时顺手改 CLI 的隐藏项策略——那会改 `--json` 树形状。
- **风险：TUI 面板快照被误认为实时。** 缓解：`AnalyzingLive` 下标题标注快照时点；关闭再打开即刷新。
- **已知 UX 局限（只读定位的代价，非缺陷）：** 用户在清单里看到一个 12 GB 的文件后，要删它得**自己回树里逐层导航过去**——清单不提供跳转也不提供删除（A1/R6）。GUI 侧有 `CopyButton` 可把路径交出去（贴到终端或 Finder），**TUI 侧没有复制能力**，只能照着屏幕上的路径手动走。这是「只读首版」的直接代价，不打算在本 PR 消除；真正的解法是已列入 Deferred 的「从清单跳转到树中所在层」。缓解：清单显示**完整**路径（而非仅文件名），让手动导航至少不需要猜。
- **风险：`limit` 截断被静默吞掉。** 缓解：R7 的披露在三面各有测试；`total_matched` 由 core 保证是未截断的真实计数（U1 有专门用例）。
- **风险：GUI 前端 `>` 与 core `>=` 的 1 字节口径差。** 缓解：U4 显式把前端行内高亮改为消费后端回传阈值 + `>=`，与 core 单一真源对齐。
- **依赖**：无外部依赖。仅新增 `tempfile` 到 CLI 的 dev-dependencies（core/tui 已用同版本）。

---

## Definition of Done

- U1–U4 全部实现，各单元 test scenarios 覆盖并通过。
- `cargo test`（workspace）、`cargo clippy --all-targets`（pedantic 全开）零警告。
- GUI `npm test`（含 `contract.test.ts` 与新增的阈值漂移守卫）与 `analyze.spec.ts` 新增用例通过。
- 手动验证：
  - `mc analyze ~ --threshold 500` 列出深层大文件，与 `find ~ -type f -size +500M` 抽查一致；`mc analyze ~ --json` 的顶层仍是树、无新增键（契约未破，Q1）。
  - TUI 扫描中与就绪后按 `F` 均能看到清单，滚动正常，关闭后标记与导航状态未变；面板内 `x`/`Space` 无效，**面板内鼠标点击也不产生标记**；扫描完成进入 `Sorting` 时面板自动关闭且 `Esc` 仍能取消。
  - GUI 展开区块看到清单与归因标签，点击行不产生标记。
- 三处阈值常量已收敛到 core 单一真源（grep 确认 TUI/GUI 不再各自硬编码 `100 * 1024 * 1024`）。

---

## Verification Contract

- **契约测试**：`cargo test -p mc-core large_files::` 覆盖 R1/R2/R7 的收集语义（阈值边界、目录排除、稳定降序、截断与真实总数、两入口同结果、深链不爆栈）。
- **只读守卫（两个入口，不止按键）**：TUI 面板打开时 ① 按键 `x`/`Space` 无效、② **鼠标左键点击列表行不改 `marked`**，且前后 `marked` 不变；GUI e2e 点击行不改 `marked` 且不调 `classify_marked`。三条合起来是 R6 的机器可验证形式；漏掉鼠标那条等于只锁住一半入口。
- **信任边界继承（R8）**：本 PR **不**新增归因查询，两面都复用既有 `attributions_for_paths` / `attribute_nodes`（KTD7），故「用户叠加规则不参与归因」由归因 PR 已有的单测继续守卫，不在本 PR 重复实现或重复测试。评审只需核对没有出现第二条归因查询路径。
- **回归守卫（先红）**：CLI 深度-3 大文件用例在接线前必须失败——它是本 PR 修复的缺陷的证据，不得跳过这一步直接写绿。
- **跨面一致**：三面均经 core 的 `large_files` 入口，无本地 fallback 实现；阈值来自 core 单一常量（评审核对 + grep）。
