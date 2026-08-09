---
title: TUI 删除写清理账本 - Plan
type: feat
date: 2026-08-07
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
product_contract_source: ce-plan-bootstrap
execution: code
depth: standard
origin: docs/plans/2026-08-05-001-feat-gui-cleaning-history-plan.md（KTD6 明列的前置工作线：「TUI 删除写账本」）
---

# TUI 删除写清理账本 - Plan

## Goal Capsule

**目标**：让 TUI 的 clean/purge 删除也写清理账本，使这些清理能被 `maccleaner history` 看见、被 `maccleaner undo <run-id>` 与 GUI 历史面确定性撤销。

**权威层级**：`mc_core::history` 是账本语义的唯一真源，本轮一行不改。TUI 只是新增一个调用方。计划正文与 `CONCEPTS.md` 冲突时以 `CONCEPTS.md` 为准——但注意 `CONCEPTS.md` 现有的覆盖范围表述会被本轮证伪，R8 要求同步修正。

**停止条件**：R1–R9 各有测试或人工验证覆盖（R8 的 `CONCEPTS.md` 一致性为人工核对，见 Verification Contract「不加自动化漂移门禁」），Verification Contract 全绿。遇到需要改 `mc_core::history` 账本 schema、或需要放宽 `deletion_evidence_for_paths` 的 fail-closed 授权判据的需求，停下上报——那会动到已出货的删除授权链。新增 `HistoryCommand` 变体本轮不需要（见 KTD1），若实现中发现必须加，那说明范围判断错了，停下重议。

**执行画像**：小到中等改动，集中在 `crates/tui/src/delete.rs` 一个文件加几处文案。U2 是唯一有行为变化的单元。真正的风险不在代码量，而在 R8/R9——本轮会让既有的 GUI 文案与钉住它的 e2e 断言同时变成谎言，而那些断言会保持绿色。

**尾巴归属**：由调用方（LFG）负责提交与 PR。

---

## Product Contract

### Summary

TUI 的删除线程今天把 `Engine::clean` 返回的 `CleanReport` 直接丢弃（`crates/tui/src/delete.rs:169` 的 `Ok(Ok(_report)) => {}`），而这个 report 是 `trashed_to`/`trashed_ino` 的唯一来源，也就是账本 `restorable` 映射的唯一来源。结果：TUI 用户的清理在 `maccleaner history` 里一条都看不到，也永远撤销不了。本轮让 TUI 的 Results 页删除在 clean/purge 两种扫描下写出与 CLI/GUI **同质**的账本条目。

两处配套改动让这件事诚实。其一，`spawn_trash_thread` 今天接的是拍平的 `(PathBuf, u64)`，并在线程内**合成假的 `ScanItem`**（`SafetyLevel::Safe` + 空 category，`delete.rs:157`）；照现状写账本会产出一条空名分类，比不写更糟。真实分类其实一直都在——`App::results_delete_list()`（`crates/tui/src/app.rs:522`）从 `scan_result` 复制了真实的 `category`/`safety`/`impact`/`recovery` 进 `ConfirmItem`，只是在交给线程时被拍平丢掉了。所以修法是**停止丢弃**，不是重新推导。其二，本轮之后「TUI 的删除不写账本」这句话会在 `CONCEPTS.md` 与 GUI 历史面的两处覆盖范围文案（列表头与空状态）里变成谎言，钉住它们的 e2e 断言也随之失真，必须同步修正。

**Product Contract preservation:** 无独立需求文档（solo 直接规划）。产品意图取自计划 `docs/plans/2026-08-05-001-feat-gui-cleaning-history-plan.md` 的 KTD6 与其 Deferred 清单，未改动任何既有产品范围。

### Problem Frame

**痛点**：TUI 是无子命令时的默认入口（`crates/cli/src/main.rs` 委托 `mc_tui::run()`）。用户在默认界面里删掉的东西，事后在 `maccleaner history` 里看不见，`maccleaner undo` 也够不着——而同样的删除换成 CLI 或 GUI 就都能撤销。这不是"少个功能"，是同一个引擎在三面上给出不同的可反悔性。

**为什么现在做**：计划 2026-08-05-001 的 KTD6 明确把它记为「TUI 历史面的前置，独立工作线，本轮不做但记录在案」。GUI 历史面已随 PR #71 出货，撤销链路（`undo(run_id)`、inode 身份证明、只读探测）全部就绪且有测试——缺的只是 TUI 侧那一次 `record_run` 调用，以及让它有真分类可写。

**约束来源**：`CONCEPTS.md` 的账本旁路观测语义与移废纸篓语义；`crates/core/src/history.rs:201-208` 的旁路写入契约（无成功项不写、写失败只 warn）；`crates/core/src/rules.rs:329-332` 的归因/授权正交约束。

### Requirements

**账本写入**

- R1. TUI 在 clean 扫描的 Results 页执行删除后，成功项写一条 `HistoryCommand::Clean` 账本条目。
- R2. TUI 在 purge 扫描的 Results 页执行删除后，成功项写一条 `HistoryCommand::Purge` 账本条目。
- R3. 账本条目的分类聚合取自扫描时的真实规则分类，不得含空名分类。
- R4. 账本条目携带非空 `restorable` 映射（Trash 删除且捕获到落点与 inode 时），使该次清理可被 `undo <run-id>` 与 GUI 历史面确定性撤销。

**不写入的路径必须是显式决定**

- R5. TUI 的卸载残留删除与磁盘分析器发起的删除本轮不写账本，且该决定由一处穷尽匹配的映射表达——新增 `ActiveCommand` 变体时编译期强制重新作出决定，不得靠兜底分支静默继承。

**旁路观测**

- R6. 写账本失败不改变删除结果、不向界面发出错误、不阻塞状态机。
- R7. 无成功项时不写账本。

**覆盖范围的诚实**

- R8. `CONCEPTS.md` 与 GUI 历史面的覆盖范围声明，与本轮之后的真实覆盖一致。
- R9. 钉住该覆盖范围声明的 e2e 断言随文案一并重写，且保留反义表述锚点（不得只断言"含某词"）。

### Acceptance Examples

- AE1. 在 TUI 里跑 clean 扫描、标记若干项、删除 → `maccleaner history` 新增一行，类型列显示 `clean`，释放量与项数与 Done 屏一致。**Covers R1**
- AE2. 该行的分类小结显示真实规则分类名（如「系统缓存」），无空名分类。**Covers R3**
- AE3. 对该 run 执行 `maccleaner undo <run-id>` → 文件从废纸篓放回原址。**Covers R4**
- AE4. 在 TUI 里经磁盘分析器删除若干文件 → 账本不新增任何条目。**Covers R5**
- AE5. 账本目录不可写时执行 TUI 删除 → 删除照常完成、Done 屏正常显示，无错误提示，账本无新增。**Covers R6**
- AE6. TUI 删除全部失败（无成功项）→ 账本不新增条目。**Covers R7**

### Scope Boundaries

**做**

- TUI Results 页在 clean/purge 两种扫描下的删除写账本。
- 消除 `spawn_trash_thread` 内的假 `ScanItem` 合成，把真实元数据送进删除线程。
- 同步修正 `CONCEPTS.md` 与 GUI 历史面两处覆盖范围表述，及钉住它们的 e2e 断言。

**不做（Deferred to Follow-Up Work）**

- **TUI 历史面 / TUI 内的撤销界面**：本轮只补"写"，不补"读"。KTD6 已论证 TUI 新增 `AppState` 的代价（8 个变体、约 132 处匹配点，多数漏改不报错）。本轮不碰 `AppState`。
- **TUI Done 屏显示 run-id 或一键撤销**：`run_id` 在删除线程内于 `CleaningDone` 之后产生，要送回主线程需要新事件或回传通道，属界面工作（见 KTD4 的时序论证）。
- **卸载残留与磁盘分析器删除写账本**：这是**跨三面**的命题，不是 TUI 的缺口，理由见 KTD1。今天 CLI 与 GUI 的 uninstall 都不写账本，GUI 分析器删除也不写。单独给 TUI 补会造出一个新的、方向相反的不对等。
- **CLI orphans 写账本**：核实发现 `crates/cli/src/commands/orphans.rs` 删除后无 `record` 调用，只有 GUI orphans 写。这是既有缺口，本轮只在 R8 的文案里如实反映，不修行为。
- **用归因（`attributions_for_paths`）为分析器路径补分类**：见 KTD2，本轮无此需要，且会让归因轴向删除轴渗透。
- **账本 schema 变更 / 新增 `HistoryCommand` 变体**：本轮不需要（KTD1）。

**不属于本产品身份**

- 云端同步、跨机历史。零遥测是硬承诺。

### Dependencies / Assumptions

- 账本 schema 不变，`mc_core::history` 一行不改。
- TUI 只走 `DeleteMode::Trash`，无永久删除路径——故每次 TUI 记录原则上都应产出非空 `restorable`（落点捕获失败除外）。
- 开发机上账本可能不存在；测试一律用 `record_run_at` 注入 tempdir 落点，绝不污染真实账本。

---

## Planning Contract

### Key Technical Decisions

#### KTD1 — 本轮只记 clean/purge；卸载与分析器删除显式不记

*(session-settled: user-approved — 用户要求正面回答"分析器路径的分类怎么办"，并明确不接受"悄悄落进空分类"。此处选择的是第三条路：不给它发明分类，也不让它写一条注定含糊的条目，而是本轮不记录，并把这个决定显式化、可测化。)*

用户提的三个选项（给明确分类 / 如实标注「来源为分析器手动选择」/ 空分类）都预设了"分析器删除要写一条账本"。核实之后我认为这个前提本身该被挑战：

**证据一：这不是 TUI 的缺口，是跨三面的缺口。** `crates/gui/src/commands/analyze.rs` 的 `delete_marked` 不写账本；CLI 与 GUI 的 `uninstall` 都不写账本（`crates/cli/src/commands/uninstall.rs`、`crates/gui/src/commands/uninstall.rs` 均只调 `Engine::clean` 后结束）。计划 025 的 KTD5 把「uninstall/analyze 写账本」记为既有决策并明确不改。若本轮单给 TUI 分析器补上，结果是 TUI 分析器删除可撤销、而 GUI 分析器删除不可撤销——把一个"按命令类型划分"的统一缺口，换成一个"按界面划分"的新不对等，正是本轮要消灭的那种病。

**证据二：这样一来就没有分类需要发明。** 本轮唯一写账本的路径是 Results 页，而 `results_delete_list()`（`app.rs:522`）复制的是 `scan_result` 里的真实规则分类。没有一处需要编造标签，R3 的"不含空名分类"因此不是靠兜底文案实现，而是靠**只记录本来就有分类的东西**实现。

**证据三：账本的类型列必须诚实。** commit `2459dc8` 把孤儿清理误记为 `Clean` 当作真 bug 修掉，先例清楚。TUI 的 clean/purge 扫描确实来自 `Engine::scan_clean`/`scan_purge`，记为 `Clean`/`Purge` 是可证的；分析器删除没有诚实的既有变体可用，而为它新增变体就等于默认了"它该被记录"这个尚未成立的前提。

**因此**：映射为 `Clean → HistoryCommand::Clean`、`Purge → Purge`、`Uninstall → None`、`Analyze → None`。跨三面的 uninstall/analyze 记录命题留作独立工作线，届时应三面一起决定。

#### KTD2 — 分类来自 Results 已有的真实数据，不用归因补，不重新推导

`ConfirmItem`（`app.rs:717`）字段为 path/size/safety/category/impact/recovery，与 `ScanItem` 近乎全等映射；Results 路径上这些值全是真的。所以修法是在交给线程时**停止拍平**，而不是在线程里按路径回查规则重建。

不用 `rules::attributions_for_paths` 补分析器分类，两条理由：本轮分析器不写账本（KTD1），没有需求；且 `rules.rs:329-332` 明确归因是只读认知、不参与预选/勾选/删除授权，而 `Attribution` 自带的 `safety` **不是** fail-closed 的那个（未命中返回 `None` 而非 `Risky`）。让账本管线成为归因向删除路径渗透的载体，是不划算的风险。

#### KTD3 — 放宽 KTD8「线程签名不变」，改传 `Vec<ScanItem>` + `Option<HistoryCommand>`

`delete.rs:73` 现有注释写着「KTD8：线程签名不变」，那是当初的刻意约束，本轮正是要放宽它——提交信息里要说明这是有意为之，不是漂移。

签名改为 `spawn_trash_thread(items: Vec<ScanItem>, ledger: Option<HistoryCommand>, events: &EventHandler)`。`ledger` 是 `Option` 而非在线程内推断：让"不记录"成为调用点上看得见的显式决定，而不是"数据恰好为空"的副产品。配套一个穷尽匹配的纯函数表达映射（R5），新增 `ActiveCommand` 变体时编译期报错强制决策。

#### KTD4 — 写账本在 `Ok(Ok(report))` 分支内，失败只 warn，绝不发 `Error` 事件

时序核实：`CleaningDone` 由 `Cleaner::execute` 在 `Engine::clean` **内部**发出（`crates/core/src/cleaner.rs:68-72`），因此线程拿到 report 时主线程可能已经转到 Done、甚至已经剪完树。这意味着两件事：

- 账本写入不可能影响 `CleaningDone.deleted_paths` 那条剪树数据流——它只读线程内的 owned `report` 与 items，不碰 `App`、不发事件。
- 写账本失败**不得**发 `ProgressEvent::Error`。清理本身已经成功并已如实上报，此时再报错就是把旁路观测的失败呈现成清理失败，直接违反 R6。`record_run_at` 本身即 warn-only 返回 `None`，符合要求。

不额外加第二层 `catch_unwind`：核实 `record`（`history.rs:187`）返回 `Result` 不 panic，`now_unix_secs`/`gen_run_id` 均用 `map_or` 无 unwrap。既有 `catch_unwind` 仍只包 `Engine::clean`，保持解卡保证不变。

#### KTD5 — 用 `record_run_at` + 注入落点，照 GUI orphans 先例保证可测

`crates/gui/src/commands/orphans.rs:88` 在**生产代码**里就用 `record_run_at(..., &history::default_path())`，正是为了让测试能对着 tempdir 账本跑真实写入路径。TUI 照抄这个形状：把账本写入抽成一个同步可调用的函数（参数含落点路径），线程里传 `history::default_path()`，测试里传 tempdir。这样测试不必 spawn 线程、也不会污染 `~/.local/state`。

`orphans.rs:165-169` 的注释记录了一个真实教训：早先的测试测的是"转发正确值的包装层"，把调用点改回错的值测试依然绿。故本轮测试必须逐字打到真实调用点用的那个映射函数上（见 U2 测试场景）。

### High-Level Technical Design

两条删除路径汇入同一个线程，账本分叉点在进入线程之前就已决定：

```mermaid
flowchart TB
  RES["Results 页 x 键<br/>results_delete_list()<br/>真实 category/safety"]
  ANA["分析器 x 键<br/>collect_marked()<br/>DirNode 无规则元数据"]
  CONF["confirm_accept<br/>（type-to-confirm 闸门）"]
  MAP["ledger_command_for(active_command)<br/>Clean→Clean · Purge→Purge<br/>Uninstall→None · Analyze→None"]
  SPAWN["spawn_trash_thread(items: Vec ScanItem, ledger: Option HistoryCommand)"]
  CLEAN["Engine::clean(Trash)<br/>内部发 CleaningDone"]
  LEDGER{"ledger 是 Some？"}
  WRITE["record_run_at → 账本<br/>失败只 warn"]
  END["线程结束"]

  RES --> CONF
  ANA --> CONF
  CONF --> MAP
  MAP --> SPAWN
  SPAWN --> CLEAN
  CLEAN --> LEDGER
  LEDGER -->|Some| WRITE
  LEDGER -->|None| END
  WRITE --> END
```

关键点：分析器路径传 `None` 是显式的，不是"它的 category 恰好为空"。`CleaningDone` 在 `Engine::clean` 内部就已发出，故账本写入永远发生在界面已完成状态转换之后——这既是它不能干扰剪树的原因，也是它不能报错的原因（KTD4）。

---

## Implementation Units

### U1. 把真实 `ScanItem` 送进删除线程，消除假合成

**Goal**：`spawn_trash_thread` 不再合成 `SafetyLevel::Safe` + 空 category 的假 `ScanItem`，改由调用方传入真实项。本单元不写账本，行为不变。

**Requirements**：R3 的前置（无真实分类就无从谈"不含空名分类"）。

**Dependencies**：无。

**Files**：
- `crates/tui/src/delete.rs`（修改：`spawn_trash_thread` 签名与线程体、`confirm_accept`、`start_cleaning`、`start_cleaning_from_analyzer`）

**Approach**：
1. `spawn_trash_thread` 签名改为接收 `Vec<ScanItem>`（owned，线程内取 `&` 切片交给 `Engine::clean`），删除线程体内的 `ScanItem::new(...)` 合成段。
2. Results 路径：在 `confirm_accept` 里 `app.clean_request = list` 之前，由同一份 `list: Vec<ConfirmItem>` 构造 `Vec<ScanItem>`（`ScanItem::new(path, size, safety, category)` 再 `.with_evidence(impact, recovery)`）。注意 `list` 随后被 move 进 `clean_request`，构造要在 move 之前完成。
3. 分析器路径：`PendingAnalyzerDelete.items` 与 `AnalyzerReturn.deleted` 保持 `(PathBuf, u64)` 不变——`analyzer_delete_authorized` 的复核以元组为输入，`AnalyzerReturn.deleted` 是剪树数据源，都不该被本单元触动。在 `start_cleaning_from_analyzer` 通过授权复核之后、spawn 之前，调一次 `analyzer_confirm_items` 得到真 safety/impact/recovery 并转成 `ScanItem`（category 留空——空在这里是**准确**的，因为分析器项确实无规则分类，且本单元后它不会流进任何账本）。注意不能直接复用授权复核内部算出的那份：`analyzer_delete_authorized` 把 `refreshed` 传值交给 `enforce_analyzer_confirmation`（可能存进 `app.confirm_delete`），调用方拿不到。要么如上再算一次（`deletion_evidence_for_paths` 走 `builtin_rules_cached`，成本可接受），要么改 `analyzer_delete_authorized` 的返回类型把它带出来——实现者择一，别默认前者是浪费。
4. 保持 `catch_unwind` 只包 `Engine::clean` 的现状不变。

**Patterns to follow**：`ConfirmItem` → `ScanItem` 的字段映射参照 `app.rs:522` `results_delete_list()` 的反向构造；`ScanItem` 构造器链见 `crates/core/src/models.rs:18-73`。

**Test scenarios**：
- Results 路径构造出的 `ScanItem` 携带与 `ConfirmItem` 一致的 category 与 safety（对着一个含真实分类的 `ConfirmItem` 断言转换结果，不接受空 category）。
- 分析器路径构造出的 `ScanItem` 携带 `deletion_evidence_for_paths` 给出的真实 safety（未知路径为 `Risky`），不是被硬写的 `Safe`。
- 既有四个删除授权测试（`delete.rs:232-313`）保持通过——本单元不得改变 type-to-confirm 行为。

**Verification**：`cargo test -p mc-tui` 全绿；`cargo clippy -p mc-tui --all-targets` 无告警；TUI 手动跑一次 clean 删除，Done 屏分类小结与改动前一致。

---

### U2. 写账本：clean/purge 记录，卸载与分析器显式不记

**Goal**：TUI 的 clean/purge 删除产出与 CLI/GUI 同质的账本条目；不记录的路径由穷尽匹配显式表达。

**Requirements**：R1、R2、R3、R4、R5、R6、R7。

**Dependencies**：U1。

**Files**：
- `crates/tui/src/delete.rs`（修改：新增映射函数与账本写入函数、`spawn_trash_thread` 增 `ledger` 参数、两处调用点传值；新增测试）

**Approach**：
1. 新增纯函数 `ledger_command_for(cmd: Option<ActiveCommand>) -> Option<HistoryCommand>`，对 `ActiveCommand` 四个变体**穷尽匹配**（不写 `_ =>` 兜底）：`Clean → Some(Clean)`、`Purge → Some(Purge)`、`Uninstall → None`、`Analyze → None`；`None → None`。注释写明 Uninstall/Analyze 返回 `None` 的理由（KTD1），避免后人当作遗漏补上。
2. 新增账本写入函数，参数为 `(command, items: &[&ScanItem], report: &CleanReport, ledger_path: &Path)`，内部只调 `mc_core::history::record_run_at`，返回其 `Option<String>`（本轮不消费 run_id，但不吞掉返回值以便日后接 Done 屏）。
3. `spawn_trash_thread` 增 `ledger: Option<HistoryCommand>` 参数；在 `Ok(Ok(report))` 分支内，`ledger` 为 `Some` 时调用写入函数并传 `history::default_path()`。**不发任何事件**（KTD4）。原先的 `Ok(Ok(_report)) => {}` 消失。
4. **两条调用点都走同一个映射**：`start_cleaning`（Results）与 `start_cleaning_from_analyzer` 都传 `ledger_command_for(app.active_command)`。分析器删除运行在 `ActiveCommand::Analyze` 下，映射自然返回 `None`——不要在分析器调用点写死字面 `None`，那会让 `Analyze` 分支永不被真实路径命中，R5 的"一处表达"也就落了空。走映射还有一个附带好处：R5 可以直接对着 `ledger_command_for` 断言，不需要为"分析器传了什么"另造可观测接缝。

**Execution note**：R6/R7 是旁路观测的核心保证，值得先写失败测试再实现——尤其"账本不可写时删除仍成功且无错误事件"这条，写完实现后要手动把落点指向不可写路径亲手攻击一次，确认测试真会红。

**Patterns to follow**：`crates/gui/src/commands/orphans.rs:88`（生产代码用 `record_run_at` + `default_path()` 换取可测性）与 `orphans.rs:194-217`（两个测试：一个跑真实写入路径断言写进去的类型，一个钉住调用点用的常量/映射本身）。`crates/core/src/history.rs:568-613` 的 tempdir 测试形状可直接照搬。

**Test scenarios**：
- `ledger_command_for` 穷尽映射：`Clean → Some(Clean)`、`Purge → Some(Purge)`、`Uninstall → None`、`Analyze → None`、`None → None`。这是防漂移的锚点，必须直接测真实调用点用的那个函数。
- clean 写入：构造带真实分类（如「系统缓存」「浏览器缓存」两类）的 `ScanItem` 与含成功项的 `CleanReport`，写入 tempdir 账本后读回，断言 `command.label() == "clean"`、分类名与聚合体积正确。
- 空名分类的负向断言：同上条读回的条目，断言**不存在** `name` 为空串的 `CategoryStat`（只断言"含某分类名"挡不住空名分类同时存在）。
- purge 写入：同上，断言 `command.label() == "purge"`。
- `restorable` 非空：`CleanReport` 中成功项带成对的 `trashed_to` + `trashed_ino` 时，读回条目的 `restorable` 长度与成功项数一致——这是"TUI 清理可撤销"的直接证据。
- 落点与 inode 缺一时不产生映射（照 `history.rs:131` 的成对要求），避免写出撤销时才发现无效的条目。
- 无成功项（`success_count == 0`，所有项 `success: false`）→ 账本文件不被创建（R7）。
- 账本落点不可写（指向一个已存在的普通文件下的子路径，使 `create_dir_all` 失败）→ 写入函数返回 `None`，不 panic、不返回 Err（R6）。
- 分析器路径不记录：断言 `ledger_command_for(Some(ActiveCommand::Analyze))` 为 `None`，且分析器分支不产生账本条目。保证 R5 不靠"数据恰好为空"实现。

**Verification**：`cargo test -p mc-tui` 全绿。真机端到端：TUI 跑一次 clean 删除 → `maccleaner history` 出现新行且类型为 clean、分类名非空 → `maccleaner undo <run-id>` 能把文件放回原址（AE1–AE3）。分析器删除一次 → 账本行数不变（AE4）。

---

### U3. 修正覆盖范围声明与钉住它的断言

**Goal**：`CONCEPTS.md` 与 GUI 历史面两处（列表头 + 空状态）的覆盖范围表述与本轮之后的真实覆盖一致；钉住它们的 e2e 断言随之重写。

**Requirements**：R8、R9。

**Dependencies**：U2（行为先落地，文案才能如实描述）。

**Files**：
- `CONCEPTS.md`（修改：「清理账本」词条的覆盖范围段，约 :59-61）
- `crates/gui/frontend/src/routes/History.svelte`（修改：:168 列表头覆盖范围声明、:196-199 空状态的「命令行与桌面端的清理都会记录」、:166 与 :9-11 的注释）
- `crates/gui/frontend/e2e/history.spec.ts`（修改：AE13/R2 用例的断言，约 :139-149）

**Approach**：
1. 核实后的真实覆盖矩阵为：写账本的是 CLI clean/purge、GUI clean/purge/orphans、TUI clean/purge（本轮新增）；不写的是 CLI orphans、三面的 uninstall、GUI 与 TUI 的分析器删除。新文案按此陈述，**按命令类型划分而非按界面划分**——这正是本轮把缺口从"界面不对等"收敛成"命令类型统一缺口"的成果。
2. `CONCEPTS.md` 同步修正两处：删去「TUI 的删除一条都不写」，并纠正现有表述里"CLI 与 GUI 的 clean/purge/orphans 写账本"这句——核实发现 CLI orphans 实际不写（`crates/cli/src/commands/orphans.rs` 无 `record` 调用），只有 GUI orphans 写。
3. GUI 文案改为按命令类型声明覆盖范围，仍要保留一句可证伪的边界（哪些删除不会出现在这里），不得退化成"所有清理都会记录"。**列表头与空状态两处必须给出同一份覆盖矩阵**：空状态今天写的是「命令行与桌面端的清理都会记录」（`History.svelte:198`），本轮之后这句同样为假，且现有 e2e 的反义锚点打不到它——只改列表头会让同一页自相矛盾。

**Execution note**：这是本轮最容易"绿着骗人"的地方。`history.spec.ts:141-143` 现在断言 `.scope` 含「终端界面」与「不写入账本」——改完文案后「终端界面」仍会出现（在**包含**列表里），这条断言**照旧通过而语义已反转**。必须重新推导断言，而不是看它还绿就放过。

**Patterns to follow**：`history.spec.ts:145-149` 已有的反义锚点写法（`not.toContainText("所有清理")`、`not.toContainText("每次清理都会")`）——保留这种正负成对的形状，并按新文案重新选取锚点。

**Test scenarios**：
- e2e：`.scope` 如实包含本轮之后确实会被记录的来源，且**不**出现"所有清理都会记录"这类会被 uninstall/分析器删除证伪的笼统承诺（正负成对断言）。
- e2e：账本为空时的空状态文案同样不作会被证伪的承诺——现有断言只覆盖 `.scope`，空状态（`History.svelte:198`）是第二个说谎点，需各自有断言。
- e2e 攻击验证：手动把 `History.svelte` 的文案改回旧的「TUI 的删除不写入账本」，重跑该用例，确认它**变红**。列表头与空状态各攻击一次。若仍绿说明断言没真正钉住语义，需重写。
- `CONCEPTS.md` 的覆盖描述与 `rg -n "record_run" crates/` 的实际调用点集合一致（人工核对，非自动化门禁——见下方说明）。

**Verification**：`cd crates/gui/frontend && npx playwright test e2e/history.spec.ts`（若沙箱 webServer 超时，按既有做法手动起 dev server 并置 `PW_NO_WEBSERVER=1` 复用）；攻击验证一次确认断言会红。

---

## Verification Contract

| 命令 | 适用范围 | 通过判据 |
| --- | --- | --- |
| `cargo test -p mc-tui` | U1、U2 | 全绿，含新增账本测试 |
| `cargo test -p mc-core` | 回归 | 全绿（本轮不改 core，用于确认无意外触动） |
| `cargo clippy --all-targets` | 全部 | 无告警（pedantic 全开，不得为绕过加 `#[allow]`） |
| `npx playwright test e2e/history.spec.ts` | U3 | 覆盖范围用例按新文案通过 |
| 真机 TUI + CLI 端到端 | U2 | AE1–AE4 全部人工走通 |

**手工攻击（不可省略）**：
1. 把 `ledger_command_for` 的 `Uninstall` 分支改成 `Some(Clean)` → U2 的映射测试必须变红。
2. 把账本写入函数的 command 参数硬写成 `Clean` → purge 写入测试必须变红。
3. 把 `History.svelte` 覆盖范围文案改回旧表述 → U3 的 e2e 用例必须变红。
4. 令账本落点不可写 → TUI 删除仍成功、Done 屏无错误（R6 的正面确认）。

前三条来自 `docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md`：护栏写完必须亲手攻击，"攻击后仍绿"即护栏没接上。

**不加自动化漂移门禁**：曾考虑加一道"账本调用点集合 vs 文案"的自动校验，但 `docs/solutions/design-patterns/drift-gate-checks-consistency-not-correctness.md` 的结论适用——那种门禁验的是两处同步，验不了文案本身是否说了真话。本轮靠 U3 的正负成对 e2e 断言加一次人工攻击，不加第三道同构门禁。

---

## Definition of Done

**全局**

- R1–R9 各有测试或人工验证覆盖，Verification Contract 全绿。
- 四条手工攻击全部执行且结果符合预期。
- 无残留的试验性代码或被放弃的实现路径。
- 注释、提交信息全中文；改动不在 `main` 分支直接进行。
- `mc_core::history` 一行未改；`HistoryCommand` 未新增变体；账本 schema 未变。
- 安全模型不变量未动：`SafetyLevel` 两判据、`selected = safety != Risky && preselect`、移废纸篓、无静默删除、type-to-confirm 闸门行为不变。

**逐单元**

| 单元 | 完成信号 |
| --- | --- |
| U1 | `spawn_trash_thread` 内无 `ScanItem` 合成；两条路径送入的 category/safety 经测试断言为真实值；既有删除授权测试未变红 |
| U2 | clean/purge 写出可被 `undo` 的账本条目；`ledger_command_for` 穷尽匹配且有测试；R6/R7 旁路语义经攻击验证 |
| U3 | `CONCEPTS.md` 与 GUI 两处文案与真实覆盖一致；e2e 断言经攻击验证会红 |

---

## Sources / Research

- `docs/plans/2026-08-05-001-feat-gui-cleaning-history-plan.md` KTD6 — 本轮的直接上游，逐条论证了为何当时排除 TUI 以及补法的正确顺序（先写账本，再谈历史面）。
- `crates/core/src/history.rs:97-152` `HistoryEntry::from_report` — **本轮最关键的一段**。它只用 `items` 做分类聚合（按 `item.category` 累加 `item.size`），**从不读 `safety`**；`restorable` 完全来自 `report`。这解释了两件事：为什么空 category 会产出空名 `CategoryStat`（不是被丢弃），以及为什么即使分类元数据不完美，`undo` 依然能工作。
- `crates/core/src/history.rs:201-208` — 旁路观测契约（无成功项不写、写失败只 warn 返回 `None`、绝不 panic）。R6/R7 的来源。
- `crates/core/src/cleaner.rs:68-72` — `CleaningDone` 在 `Engine::clean` **内部**发出，`deleted_paths` 与 `from_report` 用同一个 `filter(success)`。KTD4 的时序论证与"不干扰剪树"的依据都在这里。
- `crates/tui/src/app.rs:522` `results_delete_list()` — 真实 category/safety/impact/recovery 一直都在 `ConfirmItem` 里，KTD2 的直接证据。
- `crates/tui/src/delete.rs:149-178` — 假 `ScanItem` 合成与 `Ok(Ok(_report)) => {}` 的现场；`:73` 的「KTD8：线程签名不变」是 KTD3 要放宽的那条旧约束。
- `crates/core/src/rules.rs:307-344` — 归因与删除证据共用 `best_matching_rule` 内核，但归因**只信内置规则**且明确不参与删除授权；`Attribution.safety` 未命中返回 `None` 而非 `Risky`。KTD2 不用归因的依据。
- `crates/gui/src/commands/orphans.rs:88` 与 `:165-217` — 生产代码用 `record_run_at` 换可测性的先例，以及"测包装层导致改回调用点仍绿"的教训注释。KTD5 与 U2 测试形状的来源。
- `crates/gui/frontend/src/routes/History.svelte:168` + `crates/gui/frontend/e2e/history.spec.ts:139-149` — 本轮会证伪的文案与钉住它的断言。断言含「终端界面」，改完文案后仍会通过而语义已反转，是 U3 execution note 的直接依据。
- `crates/gui/src/commands/history.rs:36` — `HistorySummary.command` 刻意用 `String` 而非联合类型，「新增变体时前端不会因联合类型不认识而炸」。核实结论：即便日后新增 `HistoryCommand` 变体，前端也不会崩——但本轮不需要新增。
- `CONCEPTS.md:59-61` — 「清理账本」词条现有的覆盖范围表述，本轮会被证伪的两处（TUI 不写；以及"CLI orphans 写"这一既有不准确处）。
- `docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md` — 护栏写完必须亲手攻击、夹具算术关系自洽。手工攻击清单的来源。
- `docs/solutions/design-patterns/drift-gate-checks-consistency-not-correctness.md` — 不加第三道同构门禁的依据。
- `docs/solutions/design-patterns/engine-cancellation-contract-masked-by-old-consumer.md` — TUI 首次**读取** `Engine::clean` 返回值，与该学习"新消费方读旧被忽略的返回值"同构。核实：`spawn_trash_thread` 的 `cancel` 是 `AtomicBool::new(false)` 且从不被置位，故当前无删除取消路径；但若将来接上，`Cleaner::execute` 恒返回 `Ok` 意味着取消后的 report 仍会被写账本。本轮不引入该路径，记录在案。
- `docs/solutions/logic-errors/fallback-branch-asserts-what-it-cannot-know.md` — 「若兜底档要说一句有内容的话，那它就不是兜底档」。KTD1 拒绝为分析器发明分类标签的判据来源。
