---
title: TUI 清理历史与撤销 - Plan
type: feat
date: 2026-08-10
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
product_contract_source: ce-plan-bootstrap
execution: code
depth: standard
origin: docs/plans/2026-08-05-001-feat-gui-cleaning-history-plan.md；docs/plans/2026-08-07-001-feat-tui-write-cleaning-ledger-plan.md
---

# TUI 清理历史与撤销 - Plan

## Goal Capsule

**目标**：在 TUI 增加独立的清理历史入口，让用户查看账本摘要、探测任意历史 run 此刻的恢复状态，并按明确 `run_id` 从废纸篓放回可恢复项。

**权威层级**：`mc_core::history` 与 `mc_core::restore` 是账本读取、run 选择、物理探测和放回语义的唯一真源。TUI 只持有展示投影与异步状态，不改账本 schema，不自行推断路径状态。

**停止条件**：若实现需要改 `HistoryEntry`、`RestoreStatus` 或恢复护栏，或需要用“最近一次”替代明确 `run_id`，停止并重议。若 TUI 无法在不阻塞主事件循环的前提下读取与恢复，也停止并调整异步边界。

**执行画像**：Standard。改动集中在 `mc-tui`，但新增顶层状态、后台 I/O、逐行物理状态与撤销后全局失效，测试面跨状态机、渲染和时序。

**尾巴归属**：由调用方 LFG 负责精简、评审、提交、PR 与 CI 守护。

---

## Product Contract

### Summary

TUI 在主菜单增加「History」入口。用户先看到按时间倒序的账本摘要；展开当前行后，后台按该行 `run_id` 只读探测物理状态；存在可自动放回项时可执行撤销，并看到逐类结果与探测—执行落差。

### Problem Frame

GUI 与 CLI 已能查看并撤销历史 run，TUI 的 clean/purge 也已写账本，但 TUI 用户仍需退出当前界面再运行 CLI 才能找回一次清理。上游计划明确规定正确顺序是「先让 TUI 写账本，再加 TUI 历史面」；PR #72 已合并前置工作。

这不是把 GUI 页面逐像素搬进终端。TUI 需要遵守同一物理语义，同时沿用现有状态机、单线程渲染和 channel 回传模式。历史光标只是显示坐标；恢复授权必须绑定稳定 `run_id`。探测只是时点快照，不能被呈现为恢复承诺。

### Requirements

**历史浏览**

- R1. 主菜单提供独立 History 入口，与 Clean、Uninstall、Analyze、Purge 并列。
- R2. 历史页按时间倒序显示有上限的账本摘要，包括时间、命令类型、成功项数、释放量与分类构成。
- R3. 账本不存在或为空时显示正常空态；坏行被跳过或结果被截断时显式披露。
- R4. 历史页是快照而非轮询视图，用户可手动刷新；刷新期间主事件循环保持响应。

**物理探测与撤销**

- R5. 展开行时按该行 `run_id` 调用核心 dry-run restore 探测，不以 `restorable` 非空或本地文件存在检查代替。
- R6. 撤销必须按当前显示行的明确 `run_id` 精确命中，不提供“撤销最近一次”的 TUI 捷径。
- R7. TUI 分别呈现可放回、已在原处、原址占用、废纸篓落点缺失、探测失败五种物理状态；未知状态只能表述为无法判断。
- R8. 撤销不覆盖原址，单项失败继续处理；完成后按真实 `RestoreReport` 展示放回、各类跳过与失败计数。
- R9. 探测后到撤销前物理状态变化时，界面披露探测—执行落差，不把旧探测写成承诺。

**身份、并发与生命周期**

- R10. 排序、刷新或列表收缩后，所有展开、探测和撤销动作都通过显示坐标解析到稳定 `run_id`；失效坐标降级为 no-op。
- R11. 较晚发出的列表加载或强制重探必须压过较早响应；旧成功、旧错误与旧收尾均不得污染新状态。
- R12. 任一 run 撤销后，整份历史快照的探测缓存失效并重载，因为多个 run 可引用相同原始路径。
- R13. 退出历史页或退出程序后，后台结果不得写回后续界面；长任务必须有明确的 join、取消或丢弃规则。
- R16. 撤销进行中（`Undoing`）时，按 q/Esc 不静默丢弃正在移动文件的任务：界面提示恢复进行中，退出路径按 KTD4 的 join 规则等待其完成。

**安全与覆盖诚实**

- R14. History 不读写 `App.marked`，不进入删除确认链，也不改变 SafetyLevel、预选或 type-to-confirm 语义。
- R15. 页面声明账本覆盖缺口：clean/purge 三面写账本；uninstall、Analyze 删除和部分 orphans 路径不在完整覆盖内。

### Acceptance Examples

- AE1. 账本含三条不同命令记录，进入 History 后最新一条位于首行，每行摘要数字与自身分类合计自洽。Covers R1–R4.
- AE2. 账本不存在或全为空时进入 History，显示空态而非错误；存在坏行时仍显示合法记录并披露跳过数。Covers R3.
- AE3. 光标位于中间行并展开，后台探测只收到该行 `run_id`；列表刷新或倒序展示不改变目标。Covers R5、R10.
- AE4. 探测返回可放回项，用户执行撤销后核心只处理该 run；更晚和更早 run 的其他落点不被直接处理。Covers R6、R8.
- AE5. 原址已有同 inode 项、原址被其他项占用、废纸篓落点缺失与探测失败分别显示「已在原处」「仍在废纸篓但原址占用」「已无法自动放回」「无法判断」。Covers R7.
- AE6. 探测显示可放回 N 项，但执行时部分落点已消失，结果显示真实恢复数和落差，并触发新快照。Covers R9、R12.
- AE7. 旧探测 A 悬停时执行撤销并发出新探测 B；先后释放 A/B 后，只有 B 可更新界面，A 的错误与收尾也不能清掉 B 的 loading 状态。Covers R11.
- AE8. History 页存在后台加载时返回菜单并启动其他命令，旧响应不改变新状态；程序退出不挂死。Covers R13.
- AE9. 在 History 页浏览与撤销全程，`App.marked` 不被读写，Results/Analyzer 的既有标记与删除授权行为不变。Covers R14.
- AE10. 历史页显示账本覆盖声明，明确 uninstall 与分析器删除不会出现在此；不出现「所有清理都会记录」这类会被证伪的笼统承诺。Covers R15.
- AE11. 撤销执行中按 q，界面提示恢复进行中而非立即退出；进程不在文件移动中途终止。Covers R16.

### Scope Boundaries

**本轮包含**

- TUI 主菜单 History 入口、历史状态、渲染、键盘与鼠标导航。
- 有上限的账本摘要、单行按需探测、按 run 撤销与撤销后全局刷新。
- TUI 单元/渲染/状态机测试与真机终端闭环。

#### Deferred to Follow-Up Work

- 为 uninstall、Analyze 删除和 CLI orphans 补账本。这是跨三面的覆盖工作线，不在历史读者里顺手修。
- 删除、清空或编辑账本。账本保持 append-only 旁路观测。
- 搜索、过滤、导出、趋势图、分页和无限滚动。
- 从 Done 屏直接跳到某个 run，或在 Done 屏显示 run-id。

**不属于本产品身份**

- 云端历史、跨机同步与遥测。

### Dependencies / Assumptions

- A1. “继续下一步”解释为上游计划已明确排队的 TUI 历史与撤销入口；若产品意图只是 TUI 历史只读列表，撤销部分应拆出新计划。
- A2. 首版列表上限取 100 条，与 GUI 历史面前端的 `LIMIT`（`crates/gui/frontend/src/routes/History.svelte:36`）同值，不引入分页协议。注意该常量今天住在前端而非后端（后端 `list_from_ledger` 只接收 `limit` 参数），故 TUI 是第二处独立声明；本轮不为此上提共享常量，但两处若将来分歧，以 GUI 为准。
- A3. 撤销是恢复动作，沿用 GUI 的决策：无需 type-to-confirm；防误触由先展开查看物理状态、再明确触发提供。
- A4. TUI 现有 `AppState` 为 8 个变体（`Menu`/`Scanning`/`Results`/`Cleaning`/`Done`/`Analyzing`/`AnalyzingLive`/`Sorting`），`AppState::` 匹配点约 132 处，分布在 11 个文件：`lib.rs` 50、`progress.rs` 19、`keymap.rs` 14、`ui/mod.rs` 9、`analyzer_ops.rs` 9、`delete.rs` 9、`mouse.rs` 8、`ui/analyzer.rs` 5、`command.rs` 4、`ui/scan.rs` 3、`app.rs` 2。这是本轮规划时的实测值（上游计划引用的同一组数字因此得到确认，不再是继承的时点数据）；实施时以当时实测为准。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **在 `mc-tui` 建展示投影，不让 TUI 依赖 `mc-gui`。** GUI 的 `HistorySummary`/`ProbeSummary` 证明了边界，但类型属于 Tauri 命令层。TUI 直接消费 `mc_core::history` 与 `mc_core::restore`，在自身模块投影所需字段。若两端投影出现重复的纯领域算法，再评估上提 core；本轮不为去重扩大公共 API。

- KTD2. **History 是独立 `AppState`，不是覆盖层或 `marked` 的变体。** 它是跨命令、跨会话能力；挂在 Results/Done 会让 purge 与其他界面的记录无处安放。新增状态后逐一审计渲染、键盘、鼠标、footer、返回与退出分发，不能依赖 `_ => {}` 或编译器穷尽性兜底。

- KTD3. **历史快照按加载顺序存储，显示顺序用索引置换表达。** 光标是显示坐标，动作经 `display_order.get(cursor)` 再取 `run_id`。即使首版只做倒序，也不把“当前已排序”提升为状态不变量；刷新、收缩与未来过滤不会静默改目标。

- KTD4. **读取、探测和撤销都在后台线程执行，经专用 channel 回主循环。** 文件系统 I/O 不阻塞 ratatui 事件循环。每次任务携带页面代次；行级探测额外携带 `run_id` 与探测代次。退出页面递增页面代次并丢弃旧结果；程序退出 join 撤销线程，避免进程终止在恢复中途。

- KTD5. **探测与执行共用 core 判定，界面状态保留五类物理事实。** `restore(entries, true)` 负责探测，`restore(entries, false)` 负责执行。TUI 不写 `exists()` 判定，不把 `RestoreStatus` 压成一个会说具体物理断言的 catch-all。

- KTD6. **撤销后重载整份快照，而非只改当前行。** per-run 状态只描述 UI 容器；相同原址可出现在多个 run，放回一个 run 会改变其他行的占用事实。成功执行后递增列表代次、清空所有 probe 缓存、重载账本并按可视范围重探。

- KTD7. **副作用后的强制重探采用 last-issued-wins 代次，不用纯 in-flight 互斥。** 普通重复探测可以合并；撤销后的重探必须发出并作废旧响应。成功、错误、channel 断开和收尾路径都检查代次。

### High-Level Technical Design

```mermaid
stateDiagram-v2
  [*] --> Menu
  Menu --> HistoryLoading: 选择 History
  HistoryLoading --> History: 账本摘要返回
  HistoryLoading --> Menu: 返回 / 作废页面代次
  History --> History: 导航 / 展开 / 探测返回
  History --> Undoing: 对当前 run 撤销
  Undoing --> HistoryLoading: 报告返回并全局失效重载
  History --> HistoryLoading: 手动刷新
  History --> Menu: 返回 / 作废页面代次
```

```mermaid
sequenceDiagram
  participant UI as TUI 主循环
  participant L as 历史后台任务
  participant C as mc-core history/restore

  UI->>L: 加载快照(page_gen)
  L->>C: load_with_skipped
  L-->>UI: 摘要 + 截断/坏行(page_gen)
  UI->>L: 探测(run_id, probe_gen)
  L->>C: select_entry(Some(run_id)) + restore(dry_run)
  L-->>UI: 五类计数(run_id, probe_gen)
  UI->>L: 撤销(run_id, action_gen)
  L->>C: select_entry(Some(run_id)) + restore(real)
  L-->>UI: RestoreReport(run_id, action_gen)
  UI->>UI: 清空全部 probe 缓存并递增 page_gen
  UI->>L: 重载新快照
```

### Sequencing

U1 建立纯投影与 core 适配；U2 在其上建立状态机和异步事件；U3 增加渲染与输入；U4 接通撤销及全局失效；U5 完成变异和真机验证。只读列表在 U3 后可独立验收，U4 前不得出现可点击的撤销入口。

---

## Implementation Units

### U1. 建立 TUI 历史投影与纯核心适配

**Goal**：在 `mc-tui` 内提供可注入账本路径的加载、按 run 探测与撤销纯函数，并只暴露界面需要的摘要。

**Requirements**：R2、R3、R5–R9、R15；KTD1、KTD5。

**Dependencies**：无。

**Files**：

- `crates/tui/src/history.rs`（新建：摘要/探测投影、加载、按 run 探测与撤销纯函数、测试）
- `crates/tui/src/lib.rs`（修改：注册模块）

**Approach**：

1. 用 `history::load_with_skipped` 读取默认或注入路径，倒序取有上限的 `HistorySummary`，返回 `skipped_lines`、总条数与截断标志。
2. `probe_run_at` 用 `select_entry(entries, Some(run_id))` 精确命中并调用 `restore(..., true)`；没有条目或没有 restorable 映射时返回明确空摘要。
3. `undo_run_at` 重载账本、按同一 `run_id` 选择并调用 `restore(..., false)`；单项失败由 core 优雅降级。
4. 投影保留五类状态计数与失败样例上限，不复制完整 `deleted_paths`/`restorable` 到 `App`。

**Patterns to follow**：`crates/gui/src/commands/history.rs` 的 `list_from_ledger`/`probe_one` 投影边界；`crates/gui/src/commands/undo.rs` 的可注入账本路径；`crates/cli/src/commands/history.rs` 的相对时间分档。

**Test scenarios**：

- 账本不存在、为空、含坏行、超过上限时分别返回正常空态、合法摘要、正确坏行计数与截断披露。
- 三条不同时间记录倒序输出；每条总数、释放量与分类合计自洽。
- probe/undo 在账本含更晚条目时仍只命中指定 `run_id`；把实现变异成 `select_entry(None)` 后测试转红。
- dry-run 对可恢复、已在原处、原址占用、落点缺失、失败五类状态给出独立计数且不移动文件。
- 真实 undo 不覆盖原址；一项失败时其他项继续，报告保留各类结果。
- 投影不携带完整路径集合，失败样例达到上限时明确截断。

**Verification**：纯函数只对 tempdir 操作；核心历史与恢复测试保持通过；投影序列化/内存结构不包含整本路径清单。

---

### U2. 扩展 TUI 状态机与异步历史任务

**Goal**：让历史加载、探测与撤销在后台运行，并以代次化事件安全回写单线程 `App`。

**Requirements**：R1、R4、R10–R13；KTD2–KTD4、KTD7。

**Dependencies**：U1。

**Files**：

- `crates/tui/src/app.rs`（修改：History 状态、光标/展开/逐行状态、页面与请求代次）
- `crates/tui/src/event.rs`（修改：历史事件 channel 或专用 receiver）
- `crates/tui/src/history.rs`（修改：后台任务启动与事件类型）
- `crates/tui/src/lib.rs`（修改：主循环 select、事件归并、退出生命周期）
- `crates/tui/src/progress.rs`（修改：若通用返回菜单/取消辅助需要识别新状态）

**Approach**：

1. 新增 `HistoryLoading`、`History`、`Undoing` 状态或等价携带结构；状态持有摘要快照、`display_order`、显示光标和按 `run_id` 索引的 probe/undo 状态。
2. 主循环把 history receiver 纳入与键盘/进度/analyze/sort 同级的 select，不将阻塞读取塞进按键处理。
3. 列表刷新递增 `page_generation`；单行探测用 `(run_id, probe_generation)`；所有成功、失败与收尾事件在写回前校验。
4. 返回菜单使页面代次失效并清空专用状态。程序退出时 join 正在修改文件系统的撤销线程；只读加载/探测允许结果被代次丢弃。
5. 逐一处理新状态在全部 11 个 `AppState::` 消费文件里的分支（清单见 A4），不依赖旧计划的数量，也不依赖编译器——多数匹配点带兜底分支，漏改不报错。

**Patterns to follow**：`crates/tui/src/lib.rs` 的四路 channel select；`command.rs`/`progress.rs` 的后台线程与 panic 收敛；`docs/solutions/logic-errors/in-flight-guard-blocks-the-reprobe-that-must-win.md` 的代次规则。

**Test scenarios**：

- 进入 History 立即转 loading，后台未返回时键盘退出仍有效且旧结果不写回 Menu。
- 连续刷新 A/B，先返回 B 后返回 A，最终只保留 B；A 的错误与收尾也不覆盖 B。
- 同一行普通重复探测合并；强制重探在旧请求在途时仍发出并使旧响应失效。
- 列表收缩后旧光标经 `.get()` 解析失败时 no-op，不 panic、不作用其他 run。
- 退出程序时撤销线程得到 join；只读任务延迟返回不挂死且不污染退出后的状态。

**Verification**：状态机测试覆盖所有新状态的进入、退出和错误收敛；`rg "AppState::" crates/tui/src` 的每个消费面经人工复核。

---

### U3. 增加 History 菜单、渲染与导航

**Goal**：交付可独立使用的只读历史页，支持终端尺寸变化、键盘和鼠标导航，并诚实显示覆盖与快照边界。

**Requirements**：R1–R4、R7、R10、R15；KTD2、KTD3。

**Dependencies**：U2。

**Files**：

- `crates/tui/src/ui/history.rs`（新建：列表、详情、状态与结果渲染、渲染测试）
- `crates/tui/src/ui/mod.rs`（修改：新状态分派）
- `crates/tui/src/ui/menu.rs`（修改：History 菜单项）
- `crates/tui/src/command.rs`（修改：菜单索引到 History 动作）
- `crates/tui/src/keymap.rs`（修改：History footer/help）
- `crates/tui/src/lib.rs`（修改：History 键盘分发）
- `crates/tui/src/mouse.rs`（修改：若现有命中系统按状态分派，加入滚轮/点击）

**Approach**：

1. 主菜单增加 History；选择后启动异步加载而非同步读盘。
2. 列表显示相对时间、类型、项数与体积；详情区显示分类、账本覆盖声明、快照时间和 probe 五态。
3. Enter 只展开/收起或触发探测，永不直接撤销；撤销使用独立键位并只在展开且探测确认存在可恢复项时可用。
4. 上下/翻页/Home/End/滚轮/点击都只改显示光标；所有动作通过 `display_order` 解析稳定 `run_id`。
5. 小终端降级为单栏或裁剪详情；所有文本保持可读，不产生横向滚动假设。

**Patterns to follow**：`ui/results.rs` 的列表+详情布局；`ui/rows.rs` 与 `ui/analyzer.rs` 的滚动条和防御性 clamp；`keymap.rs` 的统一 footer；`ui/large_files.rs` 的 `TestBackend` 渲染测试。

**Test scenarios**：

- 菜单 History 文案与菜单索引、Enter 分发一致；其后菜单项没有错位。
- 空态、loading、合法列表、坏行披露、截断披露、五类探测状态均有渲染断言。
- 排序置换为 `[2, 0, 1]` 时在首行展开/撤销，解析到第三个存储项的 `run_id`；移除置换解析后测试转红。
- 键盘上下、翻页、首尾与鼠标滚轮/点击在列表边界不越界；resize 后光标 clamp。
- 60×16 等小尺寸渲染不 panic；100×24 下列表、详情与 footer 无覆盖。
- Enter 永不触发 undo；没有可恢复项时撤销键不产生后台动作。

**Verification**：只读 History 页可从主菜单进入、刷新和返回；ratatui 后端测试覆盖关键尺寸与文案极性。

---

### U4. 接通按 run 撤销与撤销后全局失效

**Goal**：在 History 页安全执行当前 run 的恢复，并让所有受物理事实影响的行重新探测。

**Requirements**：R6–R13、R16；KTD4–KTD7。

**Dependencies**：U3。

**Files**：

- `crates/tui/src/history.rs`（修改：撤销后台任务、报告投影与事件）
- `crates/tui/src/app.rs`（修改：逐 run 撤销状态、全局失效和结果）
- `crates/tui/src/lib.rs`（修改：撤销键、事件处理、退出 join）
- `crates/tui/src/ui/history.rs`（修改：撤销进度、结果、落差与重试渲染）

**Approach**：

1. 从当前显示行解析 `run_id`，在后台按 `Some(run_id)` 重载账本并执行真实 restore。
2. 同一 run 在撤销线程在途时合并重复触发，其他导航保持响应；不允许第二个写文件系统的撤销并发启动。
3. 报告返回后显示五类计数与 probe—undo 落差；空报告不冒充成功或失败，并允许刷新后重试。
4. 撤销完成后递增页面/探测代次，清空全部逐行缓存，重新加载账本摘要，再按当前可视行补探。
5. 若用户在任务完成前离开 History，恢复仍完成并被 join 管理，但结果只按代次决定是否进入当前界面。

**Patterns to follow**：`crates/tui/src/delete.rs` 的后台写操作 handle 与退出 join；GUI History 的 per-run 状态与后续 generation 修复；core restore 的逐项优雅降级。

**Test scenarios**：

- 当前显示行对应较早 run 时，真实调用收到该 `run_id`，较新 run 未被选择。
- 同一行快速连按撤销只启动一次写任务；任务完成后按真实报告显示。
- probe 显示 3 项可放回、undo 实际恢复 1 项且两项落点缺失时，界面显示 1/2 落差并重载。
- 两个 run 含同一 `original`；撤销 A 后 B 的旧 probe 缓存被清空并重新判为原址占用或其他新事实。
- 旧 probe A 在途时撤销后发出 B，依次释放 A/B；旧成功、旧失败、旧 finally 都不能获胜。
- 用户离开页面后撤销完成，Menu 不被改写；程序退出等待恢复任务完成。
- 恢复进行中按 q/Esc：界面提示进行中，进程不在 rename 中途终止（R16）。

**Verification**：tempdir 端到端覆盖账本→探测→恢复→重探；真机使用 TUI 创建的 clean run 完成一次恢复。

---

### U5. 完成回归、变异与真机终端验证

**Goal**：证明新状态没有破坏 TUI 现有命令、安全模型或终端交互，并验证关键护栏不是假绿。

**Requirements**：R1–R16。

**Dependencies**：U4。

**Files**：

- `crates/tui/src/history.rs`（修改：补齐时序与变异锚点测试）
- `crates/tui/src/lib.rs`（修改：补齐状态分发回归测试）
- `crates/tui/src/ui/history.rs`（修改：补齐渲染回归测试）
- `README.md`（仅当 TUI 命令/能力表需要声明 History 入口时修改；不重复完整覆盖矩阵）

**Approach**：

1. 跑全仓测试与 clippy，确认 core/CLI/GUI 历史行为未变。
2. 用 tmux 真 PTY 走主菜单→History→展开→撤销→刷新→返回，核实键位、颜色/高亮、窄窗口与退出。
3. 对 run 选择、显示置换、代次、五态文案和退出 join 逐项做手工变异；每个变异必须让对应测试变红。
4. 复核 `CONCEPTS.md` 覆盖矩阵仍准确；除非实现改变领域定义，否则不改术语表。

**Patterns to follow**：`docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md` 的攻击验证；`docs/solutions/design-patterns/driver-round-trips-skip-the-window-under-test.md` 的窗口施压；项目记忆中的 tmux 真机验证流程。

**Test scenarios**：

- 把 `Some(run_id)` 变异为 `None`，精确命中测试变红。
- 绕过 `display_order` 直接用 cursor 访问存储列表，置换测试变红。
- 删除 page/probe generation 的成功、错误或 finally 任一检查，悬停请求测试变红。
- 把 `SkippedTargetOccupied` 落入「已无法放回」兜底，文案测试变红。
- 去掉撤销后全局缓存清空，只刷新当前行，跨 run 同路径测试变红。
- 去掉退出 join，在可控 gate 中退出，生命周期测试变红而非偶然通过。
- 现有 Clean/Purge/Uninstall/Analyze 菜单分发与 Results/Analyzer 删除授权测试保持全绿。

**Verification**：Verification Contract 全部通过；每项手工变异均记录“预期红→恢复后绿”；工作树无试验残留。

---

## Verification Contract

| Gate | Scope | Passing signal |
| --- | --- | --- |
| `cargo test -p mc-tui` | U1–U5 | 历史纯函数、状态机、时序、渲染与既有 TUI 回归全绿 |
| `cargo test -p mc-core history:: restore::` | U1、U4 | 账本与恢复权威语义未回归 |
| `cargo test` | 全局 | CLI、TUI、GUI 共享核心消费面全绿 |
| `cargo clippy --all-targets` | 全局 | pedantic 无新增告警，不加规避性 allow |
| tmux 真 PTY | U3–U5 | 菜单、导航、展开、撤销、刷新、窄窗口与退出闭环可用 |
| 手工变异 | U5 | run-id、置换、generation、五态、全局失效、join 六类护栏各自可单独打红 |

**运行时闭环**：用临时 `HOME` 或隔离账本完成一次 TUI clean，确认 History 出现该 run；展开探测后撤销，文件回原址；刷新后该行显示已在原处，其他共享原址行同步更新。不得污染开发者真实账本。

---

## Definition of Done

**全局**

- R1–R16 均由自动化或真机验证覆盖。
- TUI 主循环在历史加载、探测和撤销期间保持响应。
- 所有恢复动作按明确 `run_id` 精确命中；没有“最近一次”隐式路径。
- 五类物理状态与未知兜底文案准确，不把时点探测写成承诺。
- 撤销后整份快照缓存失效；陈旧响应无法回写新状态。
- History 与 `App.marked`、删除确认、安全等级和预选逻辑完全隔离。
- core 账本 schema、恢复判据与现有 CLI/GUI 行为未改。
- 所有后台写任务有退出生命周期；无文件已移动但进程提前终止的窗口。
- 试验性代码、废弃分支和调试输出全部清理。

**逐单元**

| Unit | Done signal |
| --- | --- |
| U1 | 可注入账本的列表/探测/撤销纯函数按 run 精确工作，投影不携带完整路径集合 |
| U2 | 新状态和专用事件接入主循环，页面/探测代次及退出规则有回归测试 |
| U3 | 只读 History 页在键盘、鼠标和窄终端下可用，显示坐标经置换解析 run-id |
| U4 | 撤销报告诚实呈现，探测—执行落差披露，跨 run 缓存全局失效 |
| U5 | 全仓验证、tmux 真机闭环和六类手工变异全部通过 |

---

## System-Wide Impact

- **账本读者增加**：CLI、GUI 与 TUI 都读取同一 append-only 文件。TUI 不引入第二份账本，也不缓存跨会话权威状态。
- **恢复动作增加入口**：所有入口仍经过 `mc_core::restore` 的不覆盖、inode 身份与逐项降级规则。
- **TUI 顶层状态增加**：键盘、鼠标、渲染、footer、返回和退出均受影响，是本轮最主要的回归面。
- **跨 run 物理关联**：界面行按 run 独立，但同一路径可能被反复清理；撤销后的刷新域必须是整个历史快照。

---

## Risks & Dependencies

- **状态分发漏接**：TUI 许多匹配带兜底，新增状态不一定触发编译错误；实测 132 个 `AppState::` 匹配点散在 11 个文件（A4 有清单）。通过逐文件核对和逐入口测试控制。
- **陈旧异步回写**：加载、探测和撤销形成三层生命周期。通过页面代次、run-id 与请求代次联合校验控制。
- **大账本成本**：core load 仍需解析整本文件。首版通过单次后台加载、摘要上限和按需探测控制，不宣称解决长期分页问题。
- **恢复期间退出**：真实 rename 不能被粗暴取消。写任务必须 join；只读任务可丢结果。
- **范围推断**：用户只说“继续下一步”。A1 明示当前选择来自上游计划链，若这个推断不符合产品意图，应在 PR 审阅时收窄，而不是把其他账本缺口顺手纳入。

---

## Sources / Research

- `docs/plans/2026-08-05-001-feat-gui-cleaning-history-plan.md` — GUI 历史/撤销的完整产品与物理语义先例；其 TUI 排除理由中的写账本前置已被下一份计划解决。
- `docs/plans/2026-08-07-001-feat-tui-write-cleaning-ledger-plan.md` — 本轮直接上游，明确 TUI 历史面是写账本之后的 follow-up。
- `CONCEPTS.md`「清理账本」「确定性放回」「inode 身份证明」「跳过的四种物理情形」— 本轮不可改写的领域契约。
- `crates/core/src/history.rs` — `default_path`、`load_with_skipped` 与 `select_entry(Some(run_id))` 权威入口。
- `crates/core/src/restore.rs` — dry-run 探测与真实恢复共用判定、`RestoreStatus` 五态和逐项降级。
- `crates/gui/src/commands/history.rs`、`crates/gui/src/commands/undo.rs` — 摘要投影、失败样例上限、可注入账本路径与精确 run-id 的现有模式；TUI 复用边界而不依赖 GUI crate。
- `crates/tui/src/app.rs`、`crates/tui/src/lib.rs`、`crates/tui/src/event.rs`、`crates/tui/src/ui/` — 现有状态机、channel select、输入分发和 ratatui 渲染模式。
- `docs/solutions/logic-errors/in-flight-guard-blocks-the-reprobe-that-must-win.md` — 撤销后强制重探必须 last-issued-wins，成功/错误/finally 均判代次。
- `docs/solutions/logic-errors/fallback-branch-asserts-what-it-cannot-know.md` — 物理状态不能压进带具体断言的兜底档。
- `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md` 与 `sorted-is-a-point-in-time-property.md` — 显示坐标、存储坐标和稳定身份分离。
- `docs/solutions/design-patterns/state-transition-silently-swaps-coordinate-system.md` — 新顶层状态和快捷入口必须重新审视位置恢复与可达竞态。
- `docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md` 与 `driver-round-trips-skip-the-window-under-test.md` — 手工变异与并发窗口施压要求。
