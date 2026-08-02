---
title: GUI Analyze 增量流式导航 - Plan
type: feat
date: 2026-08-02
topic: gui-analyze-live-streaming
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
product_contract_source: ce-plan-bootstrap
execution: code
---

# GUI Analyze 增量流式导航 - Plan

## Goal Capsule

- **目标**：GUI 的磁盘分析在建树期间即可逐层导航，不再让用户对着骨架屏等 `analyze ~` 跑完。`CONCEPTS.md` 的「Analyze」词条已写明「扫描是流式的，边扫边可导航」——本轮是让 GUI 追平这条既成的产品定义，TUI 侧的 `AnalyzingLive` 已实现它。
- **产品权威**：`PRODUCT.md`（定位与反例）、`CONCEPTS.md`（Analyze / 统一标记集 / 协作式取消 / 判据—产物解耦词条）、`docs/solutions/` 下列出的既有学习。
- **停止条件**：任何改动若需要放宽 `SafetyLevel` 判据、预选语义、type-to-confirm 约束，或让删除授权绕开 `deletion_evidence_for_path`，立即停下。
- **执行画像**：单人本地执行，串行推进。U1（后端批量流）与 U2（前端建树）有真实依赖，不并行。
- **尾部归属**：标准 `ce-work` 尾部（simplify → code review → commit → PR）。

---

## Product Contract

### Summary

GUI 的 Analyze 在 analyzing 期开放逐层导航、标记与只读审查，删除仍留在扫描完成之后。后端把 `AnalyzeEvent::Entry` 批量推给前端，前端增量建树并只渲染当前层。扫描结束时用后端权威树替换前端增量树，导航位置按绝对路径保留、不回根。

### Problem Frame

`crates/gui/frontend/src/routes/Analyze.svelte:465` 在 `phase === "analyzing"` 期把整个列表区换成 6 行骨架屏，面包屑（`:453`）、地理分区（`:108`）、大文件清单与权限跳过区（`:552`、`:558`）全在 `!analyzing` 分支内。用户点「分析主目录」后能看到的只有一个文件计数在跳。`analyze ~` 可达百万节点，这段等待以分钟计。

后端已经具备流式的一切条件却没用上。`AnalyzeEvent::Entry` 在 `crates/core/src/progress.rs:53` 已定义，前端 TS 类型 `crates/gui/frontend/src/lib/ipc.ts:34` 也已有该变体，TUI 自 `crates/tui/src/command.rs:162` 起一直在生产它——只有 GUI 后端 `crates/gui/src/commands/analyze.rs:245` 的 `on_entry` 闭包不发，整棵树在 `finalize` 后作为返回值一次性交付。`Analyze.svelte:152` 的自注「增量树流式为后续版本」记录了这笔挂账。

TUI 为 live 态付过一整套坐标系的代价：`cursor` 是显示序、`nav_path` 是存储序，跨系必经索引置换（`docs/solutions/design-patterns/render-layer-sort-permutation-indices.md`），且 finalize 重排后导航必须归零，真机曾因此误标 `~/Library` 整个 206.56 GB（`docs/solutions/design-patterns/state-transition-silently-swaps-coordinate-system.md`）。GUI 全程用绝对路径做坐标（`navPaths: string[]`、`marked: Map<string, number>`），这笔代价它不必付。

### Requirements

**流式交付**

- R1. 后端在建树期间把已发现的节点批量推给前端，批的边界由条数与时间双阈值决定。
- R2. 事件批量不得让扫描变慢：emit 不阻塞遍历线程。
- R3. 扫描结束前必须把未满的尾批推出，前端增量树不得缺尾。

**analyzing 期的导航**

- R4. 用户在 analyzing 期可下钻、可经面包屑回溯，当前层显示该层已发现的直接子项，按体积降序。
- R5. 进入一个尚未收到子项的目录显示「正在填充」，不显示为空目录。
- R6. 同屏不得出现两个互相矛盾的「占用」数字：层级大小与全局总量各有其位置。
- R7. analyzing 期的行重排不得让用户点击落错目标。

**analyzing 期的标记与删除**

- R8. 用户在 analyzing 期可标记路径；标记项的大小取动作发生时的当前树值，不取标记时刻的快照值。
- R9. analyzing 与 partial 相位禁用删除。守卫落在删除入口的函数体内，不依赖按钮或命令的渲染条件。
- R10. 收到 `SkippedNoPermission` 时，该路径及其后代从增量树移除并从标记集撤销，行上给出权限不足的说明。

**结束语义**

- R11. 进入 ready 的唯一凭据是 `analyze()` 返回的权威树。`Finished` 事件只用于本地收尾，不改相位。
- R12. 取消后进入 partial 相位：半截树可浏览，删除禁用。
- R13. 除取消外的任何失败（根不可读、线程异常）回 idle 并显示错误。
- R14. 扫描结束时 `navPaths` 保留，不重置到根。
- R15. 前端增量树与后端权威树持续对账：前端根 size 与文件数须与 `Progress` 事件携带的值恒等，不设容差。

**取消可达**

- R16. analyzing 期的取消按钮必须真的取消本轮分析，不受其它命令启动的影响。

### Acceptance Examples

- AE1. **Covers R4, R5.** Given 事件流在推送若干批后暂停，When 用户点击一个已出现的目录行，Then 进入该层并看到它此刻已发现的子项；若该层尚无子项，显示「正在填充」而非空目录。
- AE2. **Covers R8.** Given 用户标记了一个目录，When 事件流继续推送使该目录体积增长，Then 汇总与确认框显示增长后的大小。
- AE3. **Covers R9, R12.** Given 用户在 analyzing 期标记了至少一项后取消分析，When 进入 partial 相位，Then 删除按钮仍禁用、命令面板中无「删除标记」、且未发出 `classify_marked` 调用。
- AE4. **Covers R10.** Given 用户标记了一个目录，When 该目录随后被上报为权限不足，Then 标记数回到 0 且该行出现权限说明。
- AE5. **Covers R11, R14.** Given 权威树与事件流构造的树有意不同，When 分析自然完成，Then 屏上显示的是权威树那一版，且用户所在层级未回到根。
- AE6. **Covers R13.** Given 分析根目录不可读，When 命令 reject，Then 回到 idle 并显示错误，不显示为「分析完成 0 B」。
- AE7. **Covers R16.** Given analyze 正在进行，When 另一条命令调用 `begin_operation()` 之后用户点取消，Then 本轮 analyze 被取消。

### Success Criteria

- 用户点「分析主目录」后一秒内看到真实的顶层目录并可开始下钻。
- 扫描结束时用户的视线不需要重新定位——所在层级与展开状态延续。
- 三面（CLI/TUI/GUI）对同一 `AnalyzeEvent` 流的顺序与重复假设保持一致。

### Scope Boundaries

**本轮推迟**

- analyzing 期删除。需照 TUI `crates/tui/src/delete.rs:116` 的编排先停遍历、finalize 半截树、写槽再删；理由见 KTD7，单独成计划。
- `AppState.cancel` 升级为按操作种类的 flag 表。本轮只让 analyze 的取消可寻址（KTD8），全面重构触及 8 个 `begin_operation()` 调用点。
- analyzing 期的归因标注与大文件清单。理由见 KTD9。
- 组件卸载（切 tab）时自动取消后台 walk。已知代价，记入 Risks。

**不属于本轮**

- 视口内按需排序（TUI 侧 GitHub Issue #4 的同类优化）。当前层子项数在正常量级下无需它。

### Dependencies / Assumptions

- 目录 size 为 `u64`，经 IPC 走 JSON 的精度边界是 2^53 字节 ≈ 8192 TiB。单目录不可能触及，本轮不做 BigInt 处理。
- park 遍历引擎保证父目录先于其任何子目录的批到达消费端（`crates/core/src/park_walk.rs:124-131` 的注释与实现）。前端路径键控插入依赖这条。
- 两个遍历引擎都跳过根 entry 自身（`crates/core/src/scanner.rs:162`、`crates/core/src/park_walk.rs:108` 交付的根为 size 0 的占位）。前端须自行合成根节点。
- `SkippedNoPermission` 在 worker 线程发送（`crates/gui/src/commands/analyze.rs:257`），与 `on_entry` 无顺序保证。前端两个方向都要幂等。
- Svelte 5 的 `$state` 深代理是懒惰的（按访问逐层创建），但成本随被触碰节点数永久累积；`$state.raw` 不代理、只能整体重新赋值。故树用 `$state.raw` + 单一 version 信号。
- Tauri `Channel::send` 每次是一次 `webview.eval`，JSON 序列化；8192 字节以下走直接 eval 快路径，以上转 fetch 通道。成本主要在消息条数。
- 本机跑企业 EDR，墙钟方差大于要测的效应（`docs/solutions/tooling-decisions/edr-syscall-tax-distorts-cpu-measurement.md`）。本轮性能判据取可稳定计数的量（emit 次数、对账探针），不取墙钟。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **后端按条数与时间双阈值聚合 `Entry`，一批一次 `send`。** 逐 entry 发送会让消息条数达百万级，而 Tauri `Channel::send` 每次是一次跨进程 `webview.eval`；更要紧的是 park 的结果 channel 是 `bounded(threads)`（`crates/core/src/park_walk.rs:103`），慢消费方的背压会直接传回 worker 拖慢扫描（R2）。既有先例是同文件的 `PROGRESS_EVERY = 500`。时间阈值靠每条 entry 查 `Instant::elapsed()` 实现——`on_entry` 是同步回调，没有定时器载体；`Instant::now()` 在 macOS 是 `mach_absolute_time`，相对每 entry 的 `lstat` 可忽略。

- KTD1b. **批载荷需要 `name` 与 `path` 的副本，聚合缓冲与 `integrate_entry` 不能共享所有权。** 现有 `on_entry` 闭包（`crates/gui/src/commands/analyze.rs:245`）把 `name` 与 `path` 直接 move 进 `builder.integrate_entry`，闭包同时可变借用 `builder`、`tree`、`file_count`。要同时喂后端权威树和批缓冲，就得先克隆一份 `path`（`name` 可从 `path` 派生或一并克隆）。这是本轮唯一新增的每 entry 分配，不要在实现时临时发明绕法——按批载荷的形状显式克隆。

- KTD2. **前端树用 `$state.raw` 持有，配一个 version 计数器在 rAF 里提交。** 百万节点进 `$state` 会随访问持续代理化且成本不回收；`$state.raw` 不代理，但只在整体重新赋值时触发更新。`$derived` 是惰性重算（无人读时不算），所以节流必须做在信号侧——rAF 里才 `version++`，不能指望读侧惰性。批处理的形状照 `crates/gui/frontend/src/routes/Clean.svelte:68-86` 的 `buffer` + `scheduleFlush` + `flush`，含它那条「相位不符则清空缓冲」的守卫。

- KTD3. **前端建树按 `Map<path, nodeRef>` 索引，不照抄 core 的索引链。** core 的 `IncrementalTreeBuilder.locator` 是 `路径 → children 索引链`（`crates/core/src/tree_builder.rs:31`），一旦某层删除元素，后续兄弟索引整体前移、所有以该索引开头的链失效。前端会剪树（`SkippedNoPermission` 撤销、将来的删除后剪枝），对象引用对同层增删免疫。**这两份实现不是逐字等价的**，剪枝安全性也不同——不要用「等价于 core」这句话掩盖差异。

- KTD4. **`Progress` 事件充当持续在线的对账探针，判据是恒等而非容差。** `Progress.total_size` 取的就是后端树的当前根 size（`crates/gui/src/commands/analyze.rs:251` 传 `tree.size`），`file_count` 是同一批 entry 的计数。前端增量树能算出同样两个数，两边都是同一批整数的和，不该有误差。设容差就等于承认批聚合丢了东西。这比等 finalize 后深比整树便宜得多——百万节点在 JS 里深比是秒级。

- KTD5. **finalize 时的对账范围限于三处，任一不等即 fail-closed。** 根 size 与文件数（延续 KTD4）、当前 `navPaths` 每层的子项路径集合、顶层子项路径集合。不等时用权威树替换（本来就要替换）+ 清掉不在权威树中的标记 + 记一条可见告警。不可静默保留增量树。

- KTD6. **相位模型取三相位 `analyzing | partial | ready`，不用 `ready + complete: boolean`。** 后者更省改动，但删除守卫就要读两个字段而非一个相位——`docs/solutions/design-patterns/` 下「多入口共享动作的护栏要上提到共享状态的最近公共祖先」那条学习警告的正是这种护栏分散的开端。

- KTD7. **analyzing 与 partial 相位禁用删除，守卫落在 `openConfirm` 函数体内。** 两条独立理由：其一，取消时后端不写槽（`crates/gui/src/commands/analyze.rs:268` 返回 `Ok(None)`），而 `delete_marked` 从槽读树（`:314`）——第二轮以上分析被取消时槽里还留着**上一轮的树**，`collect_marked` 会在陈旧树上真的删掉东西，删除范围与用户屏上所见不是一回事。其二，前端剪树会让 core 式索引链失效（KTD3 同因）。守卫必须在函数体内，因为 `crates/gui/frontend/src/lib/palette-registry.svelte.ts` 注册的 Cmd+K 命令是第二个入口——`docs/solutions/` 的「组件内守卫防不住跨入口竞态」正是这个场景。

- KTD8. **给 analyze 一个可寻址的取消入口。** `AppState.cancel` 是单一「当前操作」flag（`crates/gui/src/lib.rs:24`），任何命令调 `begin_operation()` 都会整体换掉它，而 `request_cancel()` 只对当前 flag 置位。analyzing 期切到清理 tab 点扫描，就让 analyze 的取消按钮变成哑按钮，且用户那一下取消实际取消了另一个操作。本轮只修 analyze 这一路（最小面），不重构全部 8 个 `begin_operation()` 调用点。形状：`AppState` 增设一个 analyze 专用的 flag 持有位，`analyze` 命令同时装入它与既有的 `cancel`（保持 `cancel_scan` 的现有行为不回退），新增的取消入口只对 analyze 那个 flag 置位。不改 `begin_operation` 的语义——它「安装新 flag、旧操作仍持有自己那份」的既有契约是别的四条命令依赖的。

- KTD11. **取消与错误的区分靠结构化信号，不靠中文字符串匹配。** 当前三条失败路径全是裸 `String`：取消是 `"分析已取消"`（`crates/gui/src/commands/analyze.rs:283`）、根不可读是 `"分析根目录无访问权限"`（`:274`）、线程异常是 `"分析线程异常: {e}"`（`:282`）。R12 与 R13 要求前端按原因分流到 partial 与 idle 两个不同相位，若靠匹配这些中文文案，任何文案改动会静默把取消误判为错误、把半截树扔掉。改法取其一：给取消一个可判别的返回形状（如取消时 `Ok` 一个标注不完整的结果，而非 `Err`），或让错误载荷带一个稳定的判别字段。前端不得对错误文案做子串匹配。

- KTD9. **analyzing 期不发起归因与大文件查询。** 归因的 `$effect` 依赖 `sortedChildren`（`crates/gui/frontend/src/routes/Analyze.svelte:403-420`），live 态每批都变，等于每 rAF 一次 IPC——把 Channel 的条数问题从事件侧搬到命令侧。`large_files` 读 `last_analyze` 槽（`crates/gui/src/commands/analyze.rs:171`），analyzing 期该槽是空或上一轮的树，再被本轮半截树的 `existsInTree` 过滤，得到一个语义上不存在的集合。行上不显示归因标签，而不是显示「未识别」——后者是错误的确定性表述。

- KTD10. **analyzing 期 flip 动画时长置 0。** 「GUI 用绝对路径做坐标所以免疫重排」只对代码成立，对人手不成立：`Analyze.svelte:499` 的 `animate:flip={{ duration: 200 }}` 无相位条件，live 重排时行在飞，用户瞄准 A 松手命中 B——这是 TUI「位置动作误标最大项」在 GUI 的同构形态。`crates/gui/frontend/src/lib/StreamingList.svelte:101` 已有正确范式：`duration: scanning ? 0 : 250`。

### High-Level Technical Design

四个信号在结束时并不等价，这是本计划最容易出错的地方：`Finished` 事件、promise resolve、`last_analyze` 槽是否有树、前端增量树是否完整。相位只认 promise 的结局。

```mermaid
stateDiagram-v2
  [*] --> idle
  idle --> analyzing: 点击分析
  analyzing --> ready: resolve 权威树
  analyzing --> partial: reject「分析已取消」
  analyzing --> idle: reject 其它原因
  partial --> analyzing: 重新分析
  ready --> analyzing: 重新分析
  ready --> deleting: 删除标记
  deleting --> ready: 完成
  note right of partial
    半截树可浏览
    删除禁用（槽内无本轮树）
  end note
  note right of ready
    唯一凭据是 resolve 的树
    Finished 不改相位
  end note
```

数据流上，后端持权威树、前端持增量树，两棵树靠 `Progress` 事件持续对账：

```mermaid
flowchart TB
  W[park worker<br/>bounded_threads 背压] --> OE[on_entry 同步回调]
  OE --> AGG[批聚合<br/>条数+时间双阈值]
  AGG -->|Entry 批| CH[Channel send<br/>一批一次 eval]
  OE --> BT[后端权威树<br/>IncrementalTreeBuilder]
  BT -->|每 500 文件| PG[Progress<br/>total_size = tree.size]
  CH --> BUF[前端 buffer]
  PG --> REC[对账探针<br/>恒等判据]
  BUF -->|rAF flush| FT[前端增量树<br/>state.raw + version]
  FT --> REC
  BT -->|finalize 后 resolve| AUTH[权威树替换前端树]
  REC -->|不等| WARN[fail-closed 告警]
```

### Assumptions

三个待拍板点在本轮按证据自行判定，记录于此：相位模型取三相位（KTD6）；取消寻址只修 analyze 一路（KTD8）；analyzing 期删除推迟（KTD7）。

---

## Implementation Units

### U1. 后端批量推送 Entry 并让取消可寻址

- **Goal**：`analyze` 命令在建树期间批量推 `Entry`，尾批不丢，取消不受其它命令影响。
- **Requirements**：R1, R2, R3, R16；KTD1, KTD1b, KTD8, KTD11
- **Dependencies**：无
- **Files**：
  - `crates/gui/src/commands/analyze.rs`（`analyze` 命令的 `on_entry` 闭包、批聚合、尾批 flush、取消/错误的返回形状）
  - `crates/gui/src/lib.rs`（analyze 专用取消 flag 的持有位）
  - `crates/gui/src/commands/clean.rs`（`cancel_scan` 命令保持现状，新增 analyze 专用取消入口）
  - `crates/gui/frontend/src/lib/ipc.ts`（新增取消命令的 invoke 封装）
  - `crates/gui/frontend/e2e/contract.test.ts`（新增命令须同步 `EXPECTED_COMMANDS` 清单）
- **Approach**：
  1. 在 `on_entry` 里累积批载荷，达条数阈值或时间阈值即 `send` 并清空。载荷需克隆 `path`——闭包已把原值 move 进 `integrate_entry`（KTD1b）。时间靠每条 entry 查 `Instant::elapsed()`（KTD1）。
  2. 在 `analyze_walk_with_skips` 返回后、`send(Finished)` 之前 flush 尾批（R3）。取消路径同样 flush，让 partial 相位的半截树尽量完整。
  3. 在 `on_entry` 与 skip 回调里加 `cancelled.load()` 检查，与 `crates/gui/src/reporter.rs` 的 `TauriReporter` 保持同构——当前这条路径没有「取消后丢弃事件」的护栏，取消后已入队的批仍会 send，污染下一轮。
  4. analyze 的取消 flag 按 KTD8 的形状存放，`begin_operation` 语义不动。
  5. 按 KTD11 让取消与错误在返回形状上可判别，前端不需要匹配文案。
- **Patterns to follow**：`crates/gui/src/reporter.rs` 的取消后丢弃事件；同文件既有的 `PROGRESS_EVERY` 阈值风格；`crates/gui/src/slot.rs` 的「护栏上提到共享祖先」姿势。
- **Test scenarios**：
  - 给定一批 entry 数量不足条数阈值且未达时间阈值，遍历结束后前端仍收到它们（尾批 flush）。
  - 给定 N 条 entry，emit 次数远小于 N（批量生效），断言具体的批数上界而非「变少了」。
  - 给定 analyze 进行中，另一条命令调用 `begin_operation()` 后请求取消 analyze，analyze 的 flag 被置位（AE7 的 Rust 侧判据）。
  - 给定 analyze 被取消，取消后不再有 `Entry` 或 `SkippedNoPermission` 事件发出。
  - 给定同一路径的 skip 被上报两次，只发出一次事件（既有 `is_new` 去重不回退）。
  - 取消与「根不可读」两条失败路径在返回形状上可判别，不需要读文案即可区分（KTD11）。
- **Verification**：`cargo test -p mc-gui`、`cargo clippy -p mc-gui --all-targets` 全绿；取消寻址那条测试在移除新护栏后变红（变异验证）。

### U2. 前端增量建树与 analyzing 期渲染

- **Goal**：前端从 `Entry` 批增量建树，analyzing 期渲染当前层真实子项而非骨架屏。
- **Requirements**：R4, R5, R6, R7, R15
- **Dependencies**：U1
- **Files**：
  - `crates/gui/frontend/src/lib/livetree.ts`（新增：路径键控增量建树，`Map<path, nodeRef>` 索引）
  - `crates/gui/frontend/src/lib/livetree.test.ts`（新增）
  - `crates/gui/frontend/src/routes/Analyze.svelte`（`$state.raw` 持树 + version 信号 + rAF 提交；analyzing 分支渲染真实层；flip 时长；header 与面包屑口径）
- **Approach**：
  1. `livetree.ts` 提供合成根节点、批量插入、按路径移除子树、自底向上重算 size 四个能力。插入按 `path.parent()` 查 `Map` 定位父（KTD3 的索引形状）。**父未到达时暂存并在父到达后级联回填**：park 引擎保证父先于子（见 Assumptions），但 `MC_WALK_ENGINE=jwalk` 时无此保证，且批边界会与目录边界交错——暂存是这两种情形的兜底，不是死代码。为它写独立用例，不要因为默认引擎恰好有序就省掉。
  2. `Analyze.svelte` 用 `$state.raw` 持树、`$state` 持 version 计数器；`Entry` 批进 buffer，rAF 里插入并 `version++`。`$derived` 消费端须同步读 version 才建立依赖。
  3. 移除 analyzing 分支的骨架屏，让列表、面包屑（`:453`）、地理分区（`:108`）、权限跳过区（`:558`）在 analyzing 期也渲染。
  4. `canEnter` 判据从「非文件且有子项」改为「非文件」——live 态下「子项未到达」与「空目录」不可区分，沿用旧判据会让下钻箭头随批次闪烁。进入无子项的层显示「正在填充」（R5）。
  5. header 主数字恒为 `currentNode.size`，全局总量与文件数移到底部进度行（R6）。
  6. flip 时长在 analyzing 期置 0（KTD10）。排序节流到 rAF 粒度，不每批重排。
  7. 对账探针：消费 `Progress` 事件时比对前端根 size 与文件数，不等即告警（KTD4）。
- **Patterns to follow**：`crates/gui/frontend/src/routes/Clean.svelte:68-86` 的 rAF 批处理（含相位守卫）；`crates/gui/frontend/src/lib/StreamingList.svelte:101` 的 flip 相位条件；`crates/gui/frontend/src/lib/navpath.ts` 的纯函数与失效契约风格。
- **Test scenarios**：
  - 插入顺序打乱（子先于父）时树形正确，父到达后级联回填。这条覆盖 jwalk 引擎与批边界交错，不因默认 park 有序而省略。
  - 同一路径重复插入是 upsert 而非累加，体积不翻倍。
  - 按路径移除子树后，祖先链 size 自底向上重算正确。
  - 合成根节点：遍历引擎不交付根自身，根仍出现且名称正确。
  - 压缩路径（一段不等于一层）下的父定位正确，与 `navpath.test.ts` 的同类用例对齐。
  - 深链（数百层）不栈溢出。
  - 对账探针在人为让前端漏掉一批时报警（变异验证）。
- **Verification**：`pnpm check`、`pnpm test` 全绿；`tsc --noEmit --listFiles | rg livetree` 确认新文件进了类型门禁（不信 `svelte-check` 的文件计数）。

### U3. 标记语义与跳过项撤销

- **Goal**：标记项大小取当下值，权限不足的路径从树与标记集一并移除。
- **Requirements**：R8, R10
- **Dependencies**：U2
- **Files**：
  - `crates/gui/frontend/src/routes/Analyze.svelte`（`toggleMark`、`markedItems`、`markedSize`、`openConfirm`、`SkippedNoPermission` 处理）
  - `crates/gui/frontend/src/lib/livetree.ts`（按路径查当前 size）
- **Approach**：
  1. `marked` 从 `Map<string, number>` 改为只存路径（`Set<string>`），大小在汇总与 `openConfirm` 时从当前树重取。当前 `toggleMark`（`:247`）存的是标记时刻的 `node.size`，live 态目录仍在增长，会系统性低报——标记时 200 MiB、实删 40 GB。TUI 侧是在按 `x` 时才 `collect_marked` 取当下 size。
  2. 收到 `SkippedNoPermission` 时从增量树移除该路径子树、从标记集撤销该路径及其后代、行上给出权限不足说明（R10）。
  3. 前端维护 skipped 路径集合，`Entry` 插入时若路径已在集合中则不插入——skip 事件与 entry 无顺序保证（Dependencies 已记），两个方向都要幂等。
  4. 标记后复核该路径在当前树中仍存在。
- **Patterns to follow**：`crates/gui/src/commands/analyze.rs:38-52` 的 `prune_skipped`（移除后从保留子项重算 size）；`CONCEPTS.md` 的「统一标记集」词条。
- **Test scenarios**：
  - Covers AE2. 标记一个目录后事件流使其增长，汇总与确认框显示增长后的大小。
  - Covers AE4. 标记一个目录后该目录被上报权限不足，标记数回到 0 且行上出现权限说明。两条独立用例：先断言标记成功（已标记 1 项），再断言撤销（回到 0 项）——合成一条就分不清「守住了」和「压根没开放」。
  - skip 事件早于该路径的 entry 到达时，该路径不进入树。
  - 标记一个目录后它的祖先也被标记，确认框不重复计算体积。
- **Verification**：`pnpm test` 全绿；AE2 的用例在把 size 来源改回标记时刻快照后变红。

### U4. 结束语义与相位模型

- **Goal**：三相位落地，结束的每条到达路径都有确定行为。
- **Requirements**：R9, R11, R12, R13, R14
- **Dependencies**：U2, U3
- **Files**：
  - `crates/gui/frontend/src/routes/Analyze.svelte`（`Phase` 类型、`startAnalyze` 的 catch 分流、resolve 时的树替换与对账、`openConfirm` 守卫、run 令牌）
  - `crates/gui/frontend/src/lib/palette-registry.svelte.ts`（若命令相位条件需随新相位调整）
- **Approach**：
  1. `Phase` 加 `partial`。相位只由 promise 结局决定：resolve → ready，取消 → partial，其余失败 → idle + 错误（R11/R12/R13）。取消与错误的区分读 KTD11 的结构化信号，**不匹配错误文案**。`Finished` 事件只用于停 builder、取消挂起的 rAF。
  2. 改掉 `startAnalyze` 的 catch 分流。当前 `if (tree) setPhase("ready")`（`:165`）在流式后恒真——前端必须自行合成根节点，`tree` 不再为 null——等于分流失效，根不可读会显示成「分析完成 0 B」。按 reject 原因分流。
  3. resolve 时用权威树替换增量树，先 `cancelAnimationFrame` 挂起的提交并置 builder 为 null，避免下一帧的 rAF 回调把增量树写回（这条缺陷的症状是「finalize 后排序回到发现序」，肉眼极难与「刚好这层就是这个顺序」区分）。
  4. run 令牌：`analyzeRunId` 自增，事件 handler 与 resolve handler 首行校验令牌，上一轮的迟到批次成为 no-op。
  5. `openConfirm` 函数体内加相位守卫（R9/KTD7），不依赖按钮或 Cmd+K 命令的渲染条件。
  6. finalize 对账按 KTD5 的三处，不等即 fail-closed。
  7. `navPaths` 在替换树后保留（R14）。`currentNode` 当前的 `if (!next) break`（`:82`）会静默回落到能到的最深层——这与 `navpath.ts` 刻意选择的「宁可失败不落错层」判据相反，live 态下是真风险源，改为解析失败即回根并提示。
- **Patterns to follow**：`crates/gui/frontend/src/lib/navpath.ts` 的「任一层 miss 即返回 null，绝不返回最深能到的那一层」；`crates/gui/src/slot.rs` 的代次守卫思路（前端 run 令牌是它的对应物）。
- **Test scenarios**：
  - Covers AE5. 权威树与事件流构造的树有意不同（权威树多一个只在 result 里出现的兄弟节点），finalize 后屏上是权威树那一版。不这样构造，rAF 覆写权威树的缺陷测不出来。
  - Covers AE5. finalize 后用户所在层级未回到根。
  - Covers AE6. 根不可读时回 idle 并显示错误，不显示为「分析完成 0 B」。
  - Covers AE3. 取消后标记过的项仍无法删除：删除按钮 disabled + 命令面板无「删除标记」+ 未发出 `classify_marked`。三道一起断言，缺一道都可能是巧合（`marked` 为空时按钮本来就 disabled）。
  - `Finished` 已发但 promise reject（槽提交失败）时不进 ready。
  - 上一轮的迟到 `Entry` 批不进入本轮的树。
  - `navPaths` 中间层在权威树中不存在时回根并提示，不落到中间层。
- **Verification**：`pnpm test`、`pnpm e2e` 全绿；AE5 的用例在移除 rAF 取消后变红。

### U5. e2e mock 的中间态能力与场景覆盖

- **Goal**：e2e 能暂停在事件流中间并断言 live 态行为。
- **Requirements**：R4, R8, R9, R10, R12
- **Dependencies**：U4
- **Files**：
  - `crates/gui/frontend/e2e/support/tauri-mock.ts`（事件门与 channel 句柄留存）
  - `crates/gui/frontend/e2e/support/fixtures.ts`（`Entry` 事件工厂）
  - `crates/gui/frontend/e2e/analyze.spec.ts`（live 态用例）
- **Approach**：
  1. 现有 mock 在 `:103-108` 同步一次性回放全部事件，中间态不存在；`deferred` 只挂 result 不挂 events，能造出的唯一中间态是「全部事件已投递 + promise 悬挂」。加事件门：`events` 序列中可含门标记，投递到门即停，测试用 `releaseGate` 放行下一段。门不存在或未到达时必须显式抛错——照 `releaseDeferred`（`:148`）的姿势，否则测试靠时序侥幸通过。
  2. 留存 channel 句柄，使测试能在 invoke 返回后向该 channel 发事件。这是测「上一轮迟到批次污染本轮」的唯一途径，也顺手解决 skip 与 entry 的顺序注入。
  3. `fixtures.ts` 加 `Entry` 事件工厂；现有 `analyzeStream` 只产 `Progress` 与 `Finished`。
  4. e2e 的 analyzing 态正向判据必须只在该相位存在：借事件门停在确定的文件计数上，断言底部进度行含该计数，再断言目标行可见。不能用「某行可见」或「取消按钮存在」——两者与 analyzing 都不互斥。
  5. `beforeEach` 用 `page.emulateMedia({ reducedMotion: "reduce" })`，不用 `test.use`（本仓 Playwright 下静默失效）。
  6. 「analyzing 期不调 `large_files` / `attribute_nodes`」必须断言调用次数为 0，不能只断言「区块不出现」——`defaultHandlers()` 给这两个命令的默认结果都是空，命令被调了但返回空时「区块不出现」同样成立。照 `analyze.spec.ts:156` 已有的正确姿势。
- **Patterns to follow**：`crates/gui/frontend/e2e/support/tauri-mock.ts` 的 `releaseDeferred` 显式抛错；`docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md` 的「它能不能绿着骗我」判据与「护栏写完必须亲手攻击」。
- **Test scenarios**：
  - Covers AE1. 事件流停在中间，点击一个已出现的目录行进入该层并看到此刻的子项。
  - Covers AE1. 进入一个尚无子项的目录显示「正在填充」而非空目录。
  - analyzing 期 `large_files` 与 `attribute_nodes` 调用次数为 0。
  - 事件门在门名不存在时抛错（护栏自身的测试）。
  - analyzing 期切到另一 tab 再切回，不出现上一轮的大文件清单。
- **Verification**：`pnpm e2e` 全绿；每条新护栏都亲手施加攻击确认会红（改坏被守护行为，不只是删断言）。

---

## Verification Contract

| 门禁 | 命令 | 适用单元 |
| --- | --- | --- |
| Rust 单测 | `cargo test -p mc-gui` | U1 |
| 全仓单测 | `cargo test` | U1 |
| Clippy（pedantic 全开） | `cargo clippy --all-targets` | U1 |
| 前端类型检查 | `pnpm check`（在 `crates/gui/frontend`） | U2–U5 |
| 前端单测 | `pnpm test` | U2–U4 |
| IPC 契约门禁 | `pnpm test`（含 `e2e/contract.test.ts`） | U1 |
| e2e | `pnpm e2e` | U4, U5 |
| 类型门禁覆盖核实 | `tsc --noEmit --listFiles \| rg livetree` | U2 |

性能判据取可稳定计数的量，不取墙钟（本机 EDR 噪声大于效应）：给定 N 条 entry，`Channel::send` 次数有明确上界；前端每帧最多一次树提交。

## Definition of Done

- R1–R16 各有至少一条测试场景覆盖，AE1–AE7 各有对应的 e2e 或单测用例。
- 每条新护栏都经过变异验证——改坏被守护的行为确认测试变红，不是只删掉断言。
- analyzing 期的每个用户动作都有明确定性（可用 / 禁用），禁用项的守卫在函数体内而非仅在渲染条件里。
- 「analyzing 结束」的每条到达路径（自然完成、根不可读、取消、线程异常、`Finished` 已发但提交失败、上一轮迟到、切 tab）都有确定的前端行为。
- `Analyze.svelte:152` 的「增量树流式为后续版本」自注已移除或改写为当前事实。
- 探索期的试验代码已清除，diff 中无废弃路径。
- 若 Analyze 界面外观有变，README 截图属人工重跑范围（`*.shots.ts` 不进 CI），在 PR 里点明。

## Sources / Research

- `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md` — 显示序与存储序用索引置换表达；本轮的正当收益是 GUI 用路径坐标不必付这笔代价。
- `docs/solutions/design-patterns/state-transition-silently-swaps-coordinate-system.md` — 状态转换会静默换掉坐标系而用户注意力不跟着跳；判据是「这个转换有几条到达路径，每一条用户都能察觉吗」。
- `docs/solutions/design-patterns/sorted-is-a-point-in-time-property.md` — 「排序过」是时点性质；反向约束是不要为省事把「权威树已排好」当优化前提。
- `docs/solutions/design-patterns/streaming-aggregation-key-is-action-granularity.md` — 流式聚合的键须是下游动作作用的维度；Analyze 的身份键是节点自身绝对路径。
- `docs/solutions/design-patterns/engine-cancellation-contract-masked-by-old-consumer.md` — 取消不改变返回类型；新增消费方是审视旧契约的触发点。
- `docs/solutions/security-issues/analyze-unknown-path-deletion-fail-closed.md` — 无证据不等于 Safe；强确认不能退化成批次布尔值。
- `docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md` — 「它能不能绿着骗我」；以缺席为条件的等待分不清已结束与未开始。
- `docs/solutions/tooling-decisions/edr-syscall-tax-distorts-cpu-measurement.md` — 本机墙钟方差大于效应，性能判据须取可稳定计数的量。
- `docs/solutions/design-patterns/nested-rayon-pool-churn.md` — park 引擎的结果 channel 有界且背压传回 worker。
- `crates/tui/src/app.rs:43`、`crates/tui/src/progress.rs:271`、`crates/tui/src/delete.rs:116` — TUI 的 `AnalyzingLive` 三态编排与 live 删除的先 finalize 再删。
- Svelte 5 `$state` 深代理是懒惰的（Rich Harris 在 sveltejs/svelte#9739：lazily creating signals as necessary）；`$state.raw` 不代理、只能整体重新赋值（svelte.dev/docs/svelte/$state）；`$derived` 是 push-pull 惰性重算（svelte.dev/docs/svelte/$derived）。
- `animate:flip` 的 layout thrashing 至今未修：sveltejs/svelte#6733、#7902（均 open），PR #18267 已 approve 未合并，维护者明确不把超大 each block 当优先项。
- Tauri 事件系统不为高吞吐设计、Channel 为流式数据优化（v2.tauri.app/develop/calling-frontend/）；`Channel::send` 的 8192 字节直接 eval 阈值见 tauri 2.11.5 的 `src/ipc/channel.rs`。
