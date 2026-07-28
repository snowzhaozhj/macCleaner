---
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
product_contract_source: ce-brainstorm
execution: code
type: feat
title: "Analyze 大文件清单跳转到树中所在层 - Plan"
date: 2026-07-27
topic: analyze-large-file-jump-to-tree
depth: standard
origin: docs/plans/2026-07-25-001-feat-analyze-large-files-plan.md#scope-boundaries（Deferred 第一项）
---

# Analyze 大文件清单跳转到树中所在层 - Plan

## Goal Capsule

- **目标**：用户在 Analyze 的大文件清单里选中一项后，直接跳到该文件在目录树中所在的那一层并把光标/高亮落在它身上；清单不因跳转而作废，可反复取回继续处理下一项。
- **产品权威**：本文件的 Product Contract。上一版计划 `docs/plans/2026-07-25-001-feat-analyze-large-files-plan.md` 的其余 Deferred 项不是本计划的活动范围。
- **权威顺序**：Product Contract（做什么）> Planning Contract（怎么做）> Implementation Units（落点）。三者冲突时以更靠前者为准，并把冲突写回本文件而不是就地改语义。
- **Product Contract 保全**：R1–R17 与 KD1–KD8 未改动。原 `Outstanding Questions` 的 4 项已在 Planning Contract 中决定（高亮退出条件与滚动见 KTD5，TUI 按键见 KTD6，钉住清理时机见 KTD2），该节点已移除以免留下假的不确定性。
- **执行画像**：跨 TUI + GUI 两面的只读导航增强。TUI 侧（U1–U4）先行且可独立验证，GUI 侧（U5–U7）不依赖 TUI 改动。无新增 IPC 命令、无新增依赖、无新增删除授权面。
- **停止条件**：出现以下任一情况停下并回报，不要自行扩大范围——需要改动 `AppState::Sorting` 的导航归零契约（KD8 明确排除）；需要在后端剪 `last_analyze` 槽（KTD7 明确排除）；需要给清单加标记/删除入口（KD4 明确排除）。
- **收尾归属**：分支/worktree 开发（`main` 上禁止编辑源码），实现与本计划文档同一 PR 落地，与 `a4a4e1c`、`cc121fa` 的既有惯例一致。
- **开放阻塞项**：无。

---

## Product Contract

### Summary

给大文件清单加一条只读的「跳过去」通道：选中清单里的一项，导航直接切到该文件所在目录层，光标/高亮落在它身上，用户随即可用既有的标记与删除流程处理它。

清单是可反复取用的待办队列，不是一次性传送门——跳转后一键取回清单并停在原项，处理完继续下一项。TUI 在扫描进行中同样可跳，目标行随实时重排保持钉住。

### Problem Frame

上一版清单已经能回答「哪个单文件吃掉了 12 GB」，但答完就断在那里。用户看到一个 12 GB 的 `Docker.raw`，要动它必须自己从根开始逐层导航过去——路径深达 8 层。GUI 至少有复制路径按钮把路径交出去，TUI 连这个出口都没有，只能照着屏幕上的路径手动走。

这是上一版计划在 Risks 里自己写下的已知局限（"只读定位的代价"），并把跳转列为其真正解法。发现与可操作之间的这道缝，是清单当下唯一的 UX 缺口。

底座已经就位：清单持有权威绝对路径，两面的导航状态都能按路径定位。这块也不触碰安全模型或删除授权链。

### Key Decisions

- KD1. **清单是待办队列，不是一次性传送门。** 跳转后清单仍可一键取回并停在原项，GUI 的清单区块跳转后保持展开。真实用法是连着处理清单里最大的前几项；一次性传送会让每一项都付一次"重新打开清单"的成本。（session-settled: user-directed — chosen over 一次性传送 / 清单内就地展开位置 / 只补 TUI 复制路径：连续处理是主要场景）

- KD2. **TUI 扫描期允许跳转，并把目标行钉住。** 增量建树期间列表按体积实时重排，跳转后仅定位一次会让光标被后来长大的兄弟挤开，用户接着按 `Space` 标记的就不是目标——这正是当年一刀切封锁"按位置标记"的那个缺陷形态。钉住按路径重定位光标，用户手动移动光标即解除。（session-settled: user-directed — chosen over 扫描期禁止跳转 / 允许但不钉住：宁可多一个小状态，也不把已修掉的误标形态放回来）

- KD3. **回清单一律重算最新快照，不复用旧快照。** 清单既然是队列，就必须反映当前分析树：已删除项消失、体积与排序更新。旧快照唯一的好处是位置不跳，代价是用户反复点到已经不存在的项。（session-settled: user-approved — chosen over 复用打开时的旧快照：数据可信优先于位置稳定）

- KD4. **清单保持纯只读，跳转不顺带引入标记/删除入口。** 跳转是只读导航动作；标记与删除仍只在树里发生。（session-settled: user-approved — chosen over 从清单直接标记/删除：多入口共享同一删除动作时护栏位置尚未复核，见 `docs/solutions/` 的跨面护栏学习）

- KD5. **TUI 与 GUI 都做，CLI 不适用。** 同一能力不允许只有一面有；CLI 无导航态，跳转在那里没有落点。（session-settled: user-approved — chosen over 只做 TUI：跨面一致是既有约定）

- KD6. **GUI 用行内独立控件发起跳转，清单行本身仍不可点选。** 「行不可点选、无复选框」是清单只读边界的控件层护栏；整行可点会削弱它，也让"点一下"在只读区块里含义不明。

- KD7. **不做部分跳转。** 目标路径的中间层缺失时整次跳转失败并说明原因，不落到"最深能到的那一层"——落在一个不是目标的地方比不动更危险，用户会以为自己看的就是那个 12 GB 文件所在处。

- KD8. **live 态删除后导航被弹回根层，不在本次修。** 这是 `AnalyzingLive → Sorting → Analyzing` 丢失导航状态的既有行为（手动导航到深层再删同样如此），不是跳转引入的。修它要改 Sorting 的既有契约与删除前的状态携带，会让一个只读导航增强顺手改掉删除路径。本次显式披露并留 Deferred。（session-settled: user-directed — chosen over finalize 后按路径恢复层 / 删除后直接回清单：保持本增量单一职责）

<!-- ce-section: work-relationships -->
### How This Work Fits Together

本计划拥有一块：从大文件清单跳转到树中所在层。以下关系是当前理解，不是已承诺的 roadmap。

- Depends on `docs/plans/2026-07-25-001-feat-analyze-large-files-plan.md` —— 消费它交付的清单（权威绝对路径 + 大小）。
- Shares 分析器的导航状态与显示序/存储序置换底座，以及 `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md` 的既有教训。
- Can proceed independently of CLI 遍历统一、`--json` 结构变更、阈值调节 UI。
- Still to decide：从清单标记/删除（需先复核多入口删除护栏的位置）、live 态删除后的导航恢复。

### Requirements

**跳转与落点**

- R1. 用户可从大文件清单对选中项发起一次跳转：导航切到该文件所在的目录层，光标/高亮落在该文件所在行。
- R2. 跳转从任意当前导航层出发都按目标的绝对位置定位，不依赖当前所处层级。
- R3. 目标已在当前层时只移动光标/高亮，不改变导航层级。
- R4. 跳转后逐层回退的落点与手动导航到同一位置一致：每回退一层，光标停在下降时经过的那一项上。
- R5. 跳转不写标记集、不改变任何删除授权状态。

**回程与清单刷新**

- R6. 跳转后清单可一键取回：TUI 复用打开清单的同一按键，GUI 的清单区块保持展开。
- R7. 每次取回清单都重算最新快照，反映当前分析树（已删除项不再出现，体积与排序更新）。
- R8. 取回清单时光标按路径恢复到上次跳转的那一项；该项已不在新快照中时落到其原位置的相邻项。
- R9. GUI 在清单中标出上次跳转的来源项，使连续处理时能看出进度。

**扫描进行中（仅 TUI）**

- R10. 增量建树进行中同样可从清单跳转。
- R11. 扫描期跳转后目标行保持钉住：列表重排时光标随目标路径重新定位，用户手动移动光标即解除钉住。
- R12. 钉住不改变清单的快照语义：扫描期清单仍是快照并标注时点。

**目标失效兜底**

- R13. 目标路径已不在当前分析树中时不跳转，保留清单并说明原因（可能已删除）。
- R14. 目标路径的中间层缺失时按 R13 同样处理，不做部分跳转。

**只读边界与跨面**

- R15. GUI 通过行内独立控件发起跳转，清单行本身仍不可点选、无复选框。
- R16. 跳转能力在 TUI 与 GUI 上语义一致；差异只允许出现在扫描期（GUI 扫描期无清单可用）。

**已知局限的显式披露**

- R17. 扫描期删除完成后导航回到根层时，界面明确告知已回到根层，不静默跳走（KD8 的补偿，不含恢复层级本身）。

### Key Flows

```mermaid
flowchart TB
  L[大文件清单] -->|选中一项发起跳转| C{目标在当前树中?}
  C -->|否| E[不跳转 · 保留清单 · 说明原因]
  E --> L
  C -->|是| N[导航切到所在层 · 定位目标行]
  N --> S{扫描进行中?}
  S -->|是| P[钉住目标行 · 手动移光标即解除]
  S -->|否| A[按既有流程标记 / 删除]
  P --> A
  A -->|一键取回| R[重算清单 · 光标回到原项]
  R --> L
```

- F1. 稳定态：从清单处理到下一项
  - **触发**：分析完成，用户打开大文件清单并选中某一项发起跳转。
  - **步骤**：导航切到该文件所在层，光标落在它上面；用户查看同层内容后按既有流程标记；取回清单，光标停在刚处理的那一项；继续下一项。
  - **结果**：整条链路不需要用户记住或手动重走路径。
  - **覆盖**：R1、R2、R4、R6、R7、R8、R9。

- F2. 扫描期：跳转后目标不被重排挤走
  - **触发**：增量建树进行中，用户在清单里选中一项发起跳转。
  - **步骤**：导航切到所在层并定位目标；树继续生长、该层按体积重排时，光标随目标路径重新定位；用户手动移动光标后钉住解除，光标不再自动跟随。
  - **结果**：扫描期的标记落在用户看到的那一项上。
  - **覆盖**：R10、R11、R12。

- F3. 目标已不在树中
  - **触发**：清单里的路径在当前树中已不存在（已删除，或前后端树不一致）。
  - **步骤**：不改变导航状态，保留清单，告知该路径已不在当前分析树中。
  - **结果**：用户不会被送到一个错误的位置。
  - **覆盖**：R13、R14。

### Acceptance Examples

- AE1. 回程后原项已消失
  - **覆盖 R7、R8。**
  - **Given** 用户从清单跳到某文件并删除了它。
  - **When** 取回清单。
  - **Then** 清单是新快照且不含该文件，光标落在它原位置的相邻项上。

- AE2. 扫描期目标被兄弟挤到下方
  - **覆盖 R11。**
  - **Given** 扫描进行中，用户已跳到目标文件所在层，目标当前显示在第一行。
  - **When** 同层另一目录体积增长并排到目标之前。
  - **Then** 光标随目标下移，仍指向该目标文件。

- AE3. 手动移动光标解除钉住
  - **覆盖 R11。**
  - **Given** 扫描期跳转后目标行处于钉住状态。
  - **When** 用户手动向下移动一行。
  - **Then** 钉住解除，后续重排不再把光标拉回目标。

- AE4. 目标不在树中
  - **覆盖 R13。**
  - **Given** 清单里某项的路径在当前分析树中已不存在。
  - **When** 用户对它发起跳转。
  - **Then** 导航状态不变，清单保留，界面说明该路径已不在当前分析树中。

- AE5. 目标已在当前层
  - **覆盖 R3。**
  - **Given** 用户当前所在层正是目标文件所在层。
  - **When** 用户从清单对它发起跳转。
  - **Then** 只移动光标到该行，层级与面包屑不变。

- AE6. live 态删除后回到根层（已知局限的可见行为）
  - **覆盖 R17。**
  - **Given** 扫描期用户跳到深层并标记目标，随后提交删除。
  - **When** 删除完成。
  - **Then** 导航回到根层，界面明确告知已回到根层，用户可一键取回清单继续下一项——而不是静默跳走。

### Success Criteria

- 从清单里看到一个大文件，到它处于可标记位置，用户零次手动逐层导航。
- 本增量新增的删除授权面为零：跳转路径上没有任何写标记集或提交删除的入口，评审可逐条核对。

### Scope Boundaries

**Deferred for later**

- live 态删除后按路径恢复到删除前所在层（KD8 的问题本体）。
- 从清单标记/删除——与只读定位冲突，需先复核多入口共享删除动作的护栏位置。
- TUI 侧复制路径 / Reveal in Finder——需引入剪贴板依赖并定义无图形会话下的降级，独立决策。
- CLI 遍历统一到全量建树、`--json` 携带清单——上一版计划的 Open Question。
- 阈值调节 UI、重复文件视图。

**本次不动的既有边界**

- 鼠标侧不新增跳转入口：清单覆盖层的鼠标白名单（仅滚动/关闭）保持原样。
- 阈值、上限与归因语义不变；跳转不新增规则数据的消费面。
- CLI 无导航态，本能力不适用。

### Dependencies / Assumptions

- 依赖上一版清单交付物（权威绝对路径 + 大小）与两面既有的导航状态；无外部依赖。
- **未经使用证据验证的假设**：用户在清单里看到大文件后的下一步是回到 mc 里标记删除，而不是复制路径去 Finder / 终端处理。本计划的价值主张建立在这条上。若实际以后者为主，则被 Deferred 的 TUI 复制路径比跳转更值钱，本计划应重新排序。
- GUI 侧「清单里有、树里没了」不是理论风险：清单读后端权威树，而前端删除只剪自己那一份、清单数据首次加载后不再刷新。R13 与 R7 是对这条现实的正面处理。

### Sources / Research

- 上一版计划：`docs/plans/2026-07-25-001-feat-analyze-large-files-plan.md`（Scope Boundaries 已把本区域列为 Deferred 第一项；Risks 写明只读定位的代价）。
- `crates/core/src/tree_builder.rs:123` —— `finalize` 递归按体积降序排 children，故**稳定态显示序等于存储序**，层内定位无需置换翻译；置换只是扫描期的问题。
- `crates/tui/src/ui/analyzer.rs:24` —— `size_desc_order` / `path_at_display_index`，扫描期按路径取值的既有姿势。
- `crates/tui/src/analyzer_ops.rs` —— 两态键盘处理与 `open_large_files_panel` 的值快照契约。
- `crates/tui/src/lib.rs:103` —— `finish_sorting` 把导航重置为根（KD8 的问题所在）；`crates/tui/src/lib.rs:506` —— 清单面板按键表，`Enter` 目前未绑定。
- `crates/gui/frontend/src/routes/Analyze.svelte:172` —— `gotoTrail` 已按绝对路径设置导航；`:401` —— 扫描期渲染骨架屏，故 GUI 清单只在分析完成后可见。
- `crates/gui/src/commands/analyze.rs:170` —— 清单读后端权威树；删除不回写该槽。
- `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md` —— 显示序/存储序置换的既有学习。

---

## Planning Contract

### Key Technical Decisions

- KTD1. **两态共用同一条坐标翻译路径。** `finalize` 递归按体积降序排 children（`crates/core/src/tree_builder.rs:123`），使稳定态下 `size_desc_order` 退化为恒等置换。解析函数一律按显示序计算，不需要 `sorted` 分支，也不需要为 `Analyzing` 与 `AnalyzingLive` 各写一份。

- KTD2. **钉住实现为「按路径求有效光标」，不在流式事件里改写 cursor。** 渲染与按键各调用一次 `effective_cursor(children, pinned_path, cursor)`：钉住路径命中当前层则返回其显示序，否则返回原 cursor。解除时机是手动移动光标、进出层、进入 `Sorting`。（session-settled: user-approved — chosen over 在 `handle_analyze_entry` 里按路径重定位 cursor：那条路径每个目录项事件都跑一次，会为高频路径加一次排序开销；按路径求值也延续「按路径而非位置动作」的既有教训）

- KTD3. **跳转置 `user_navigated = true`，不改 follow-largest 分支。** `handle_analyze_entry` 在未手动导航时把 cursor 钉在 0（`crates/tui/src/progress.rs`）。跳转即视为手动导航，两条机制因此互斥，无需在事件处理里判断钉住。

- KTD4. **回程锚点存「路径 + 当时的清单索引」。** 重开面板一律重算快照（KD3），锚点先按路径定位；路径已不在新快照中时 clamp 到记录的索引。纯路径锚点无法表达「原位置的相邻项」，纯索引锚点会在快照变化后指向别的文件。

- KTD5. **GUI 的定位 = 持久高亮 + 滚动入视野，下一次导航清除。** GUI 没有光标概念，定位靠给目标行加高亮态并把它滚进视野；`enter` / `gotoTrail` 触发时清除高亮（与它们已有的清 `expanded` / `initializedReviews` 同处一个动作）。

- KTD6. **TUI 触发键 = 清单面板内的 `Enter`，回程沿用 `F`。** 面板按键表（`crates/tui/src/lib.rs:506`）当前未绑定 `Enter`，其余键一律被吞掉；`F` 既是打开也是关闭键，用它回程语义自洽，不引入第二个键位。

- KTD7. **GUI 的「清单不列已删项」靠前端树过滤，不剪后端 `last_analyze` 槽。** 清单命令读后端权威树（`crates/gui/src/commands/analyze.rs:170`），而删除只剪前端那份树。前端在展示前按自己的树过滤，删除路径与权威槽都不动。（session-settled: user-approved — chosen over 在 `delete_marked` 后回写剪枝过的树：那会让一个只读导航增强改到删除命令的状态写入；代价是截断披露的总数在重新分析前可能偏高，见 Risks）

- KTD8. **解析失败一律整次失败。** 继承 KD7：中间层缺失或目标不在树中都不跳转，TUI 走 `status_message`、GUI 走行内提示，导航状态一字不改。

- KTD9. **零新增面：不加 IPC 命令、不加依赖、鼠标白名单不动。** 跳转在 GUI 侧是纯前端导航（前端已持有整树），在 TUI 侧是纯内存状态变更；清单覆盖层的鼠标忽略守卫（`crates/tui/src/mouse.rs:49`）保持原样。

### High-Level Technical Design

坐标翻译：一条绝对路径进去，两面各自的导航坐标出来。

```mermaid
flowchart TB
  P["清单项的绝对路径"] --> R{"逐层在 children 里匹配路径"}
  R -->|"某一层缺不到"| F["整次失败 · 保留清单 · 说明原因"]
  R -->|"全部命中 · TUI"| T["nav_path 存储索引链 + cursor_stack 各层显示序 + 末层显示序 cursor"]
  R -->|"全部命中 · GUI"| G["navPaths 绝对路径链 + jumpedPath 高亮锚"]
```

钉住的生命周期（仅 TUI `AnalyzingLive`）：

```mermaid
stateDiagram-v2
  state "未钉住" as Unpinned
  state "钉住中" as Pinned
  [*] --> Unpinned
  Unpinned --> Pinned: 从清单跳转，记录目标路径
  Pinned --> Pinned: 流式重排，按路径重算有效光标
  Pinned --> Unpinned: 手动移动光标 / 进出层 / 进入 Sorting
```

### 序列与依赖

TUI 侧 U1 → U2 → U3 → U4，GUI 侧 U5 → U6 → U7。两侧互不依赖，可并行推进；U1 与 U5 是各自那侧的纯函数底座，先落地能让后续单元的测试直接建立在它们之上。

### System-Wide Impact

- **只读边界有两个入口**：键盘（`handle_large_files_key`）与鼠标（`mouse.rs` 的覆盖层忽略守卫）。跳转只加键盘入口，鼠标侧保持忽略；两侧缺一不可这条既有教训在本增量里不得被削弱。
- **跨面一致**：TUI 与 GUI 的能力语义相同，差异只在扫描期（GUI 扫描期无清单）。CLI 无导航态，不受影响。
- **删除授权链零变化**：跳转不写 `marked`、不参与预选、不新增确认路径，故安全模型与 type-to-confirm 流程完全不动。

### Risks

- **GUI 截断总数会漂。** KTD7 的前端过滤能让已删项不再列出，但「共 M 项」来自后端 `total_matched`，在重新分析前可能偏高。缓解：不宣称该计数实时；重新 analyze 即归零漂移。这是不动删除命令换来的代价，已在 KTD7 记录。
- **钉住与手动移动的交界是唯一易错点。** 若某个移动光标的入口漏了「先同步有效光标再位移」，会出现按一次键跳两格的观感。缓解：U2 逐入口列测试（含滚轮），评审时按入口清单核对。
- **前后端树不一致会让跳转失败率在删除后升高。** 这是既有现实（后端槽不回剪），R13 的提示承担它；U7 的过滤把大部分情形提前消掉。
- **依赖**：无外部依赖，无新增 crate 或 npm 包。上游依赖是上一版清单交付物（`LargeFileReport`）与两面既有导航底座。

---

## Implementation Units

### U1. TUI 路径到导航坐标的解析

- **Goal**：给定树根与目标绝对路径，算出 `nav_path`、`cursor_stack` 与末层显示序 cursor；任一层缺失则返回 `None`。
- **Requirements**：R1、R2、R14；KTD1、KTD8。
- **Dependencies**：无。
- **Files**：`crates/tui/src/analyzer_ops.rs`（新增 `resolve_nav_to_path` 与其单测）。
- **Approach**：从根逐层在 `children` 里按 `path` 匹配下一段；命中则把存储索引推入 `nav_path`，并用 `crate::ui::analyzer::size_desc_order` 求该 child 在本层的显示序推入 `cursor_stack`；末层返回目标的显示序作为 cursor。遍历用显式循环/工作栈，不用语言递归（沿用上一版 KTD10 的姿势）。稳定态下置换是恒等的（KTD1），故不分两条路径。
- **Patterns to follow**：`nav_path_target_paths` / `clamp_nav_after_prune`（同文件，按路径重定位索引的既有姿势）；`path_at_display_index`（`crates/tui/src/ui/analyzer.rs:32`，跨系翻译一律 `.get()`）。
- **Test scenarios**：
  - 深层文件命中：返回的 `nav_path` 长度等于层数，`cursor_stack` 每层是该层的显示序，cursor 指向目标。
  - 目标是根的直接子项：`nav_path` 为空，cursor 是目标在根层的显示序。
  - 中间层缺失（父目录已被剪除）→ `None`，不返回部分链。Covers AE4。
  - 目标路径完全不在树中 → `None`。
  - 未排序的 live 树（存储序 ≠ 显示序）：cursor 是显示序而非存储索引。
  - 500 层深链不爆栈（与 `IncrementalTreeBuilder` 的既有深链测试同形状）。
- **Verification**：`cargo test -p mc-tui analyzer_ops::` 通过；函数无副作用、不 mutate 树。

### U2. TUI 钉住：按路径求有效光标

- **Goal**：`AnalyzingLive` 下把「当前高亮行」从裸 cursor 改为按钉住路径求值，使目标不被流式重排挤走；任一手动移动光标的入口解除钉住。
- **Requirements**：R11、R12；KTD2、KTD3。
- **Dependencies**：U1。
- **Files**：`crates/tui/src/app.rs`（`AppState::AnalyzingLive` 增 `pinned_path: Option<PathBuf>`）、`crates/tui/src/ui/analyzer.rs`（`effective_cursor` + `draw_live` 消费）、`crates/tui/src/analyzer_ops.rs`（`handle_analyzer_live_key` 各移动分支先同步再解除）、`crates/tui/src/mouse.rs`（滚轮同款处理）。
- **Approach**：`effective_cursor(children, pinned, cursor)` 命中钉住路径返回其显示序，否则返回 cursor——陈旧路径退化为 no-op，与既有 `.get()` 姿势一致。`draw_live` 用它算高亮行与窗口起点；`j`/`k`/翻页/`g`/`G`/滚轮先把 cursor 置为有效光标再应用位移、然后清 `pinned_path`；`Space`/`d` 标记与 `Enter` 下钻改为消费有效光标（仍经 `path_at_display_index` 取路径）。进出层时清钉住。`handle_analyze_entry` 的 follow-largest 分支不动（KTD3）。
- **Patterns to follow**：`crates/tui/src/ui/analyzer.rs` 的置换取值；`crates/tui/src/mouse.rs:63` 的 `scroll_cursor`（返回是否变化以置 `user_navigated`）。
- **Test scenarios**：
  - Covers AE2. 钉住后同层另一目录体积增长并排到目标之前：有效光标随目标下移，仍指向目标路径。
  - Covers AE3. 钉住后手动按 `j`：钉住解除，后续重排不再把高亮拉回目标。
  - 钉住路径不在当前层（已切层或已剪除）：退化为原 cursor，不 panic。
  - 钉住存在时 follow-largest 不抢光标（连续灌入更大的兄弟项，高亮仍在目标）。
  - 滚轮滚动同样解除钉住。
  - 钉住状态下按 `Space` 标记的是目标路径，而非当下显示序同位置的其他项。
- **Verification**：`cargo test -p mc-tui` 通过；`AnalyzingLive` 的既有导航测试无回归。

### U3. TUI 从清单跳转与回程锚点

- **Goal**：清单面板内 `Enter` 跳到目标所在层并定位；跳转写下回程锚点，`F` 回清单时光标停回原项。
- **Requirements**：R1、R2、R3、R4、R5、R6、R7、R8、R10、R13、R14；KTD4、KTD6、KTD8、KTD9。
- **Dependencies**：U1、U2。
- **Files**：`crates/tui/src/lib.rs`（`handle_large_files_key` 绑定 `Enter`）、`crates/tui/src/app.rs`（`App.large_files_anchor: Option<(PathBuf, usize)>`）、`crates/tui/src/analyzer_ops.rs`（跳转落地两态、`open_large_files_panel` 按锚点恢复光标）。
- **Approach**：`Enter` 取当前清单行的路径交给 U1 解析。成功则关闭面板、写锚点（路径 + 当时的面板光标）、置 `user_navigated = true`、写 `nav_path`/`cursor_stack`/`cursor`，`AnalyzingLive` 额外设 `pinned_path`；目标已在当前层则只改 cursor（R3）。失败保留面板并写 `status_message`（KTD8）。`open_large_files_panel` 重算快照后按锚点路径定位光标，路径缺失则 clamp 到锚点索引（KTD4）。鼠标白名单不动（KTD9）。
- **Test scenarios**：
  - `Analyzing` 态 `Enter`：`nav_path` 指向目标父层，cursor 指向目标，面板关闭。
  - `AnalyzingLive` 态 `Enter`：同上，且 `pinned_path` 为目标路径。
  - Covers AE5. 目标已在当前层：只移光标，`nav_path` 与层级不变。
  - Covers AE4. 目标不在树中：面板保留、导航状态一字不改、`status_message` 说明路径已不在分析树中。
  - `F` 回清单：快照重算，光标停在上次跳转那一项。
  - Covers AE1. 原项已从新快照消失：光标 clamp 到锚点索引对应的相邻项，不越界。
  - 面板内 `x` / `Space` 仍被吞掉，`marked` 前后不变（只读边界回归，勿改既有断言）。
- **Verification**：`cargo test -p mc-tui` 通过；`f_opens_read_only_large_file_panel` 等既有面板测试无回归。

### U4. TUI 删除后回根层的显式提示

- **Goal**：扫描期删除完成、导航被 finalize 归零后，界面明确告知已回到根层，而不是静默跳走。
- **Requirements**：R17；KD8。
- **Dependencies**：U3。
- **Files**：`crates/tui/src/app.rs`（`PendingAnalyzerDelete` 记录本轮来自 live）、`crates/tui/src/analyzer_ops.rs`（`restore_analyzer_after_delete` 的完成文案）。
- **Approach**：live 态删除经 `pending_analyzer_delete` → finalize → `finish_sorting` 归零导航（`crates/tui/src/lib.rs:103`）→ `start_cleaning_from_analyzer`。在消费 pending 时带上「本轮来自 live」的标记，删除完成的 `status_message` 追加已回到根层与 `F` 可回清单的提示。稳定态删除不追加。不改 `finish_sorting` 的归零行为（Goal Capsule 的停止条件）。
- **Test scenarios**：
  - Covers AE6. live 路径删除完成：`status_message` 含回到根层的说明。
  - 稳定态删除完成：文案不含回根层说明。
  - 有失败项时既有的「N 项失败，仍保留」文案形状不被破坏。
- **Verification**：`cargo test -p mc-tui` 通过。

### U5. GUI 路径到祖先链的纯函数

- **Goal**：给定前端树与目标绝对路径，算出 `navPaths` 需要的祖先路径链；任一层缺失返回 `null`。
- **Requirements**：R1、R2、R14；KTD8。
- **Dependencies**：无。
- **Files**：`crates/gui/frontend/src/lib/navpath.ts`（新增）、`crates/gui/frontend/src/lib/navpath.test.ts`（新增）。
- **Approach**：逐层在 `children` 里按 `path` 匹配下一段，累积祖先路径（不含根、不含目标本身——与 `navPaths` 既有语义一致，见 `crates/gui/frontend/src/routes/Analyze.svelte:69-79`）。任一层匹配不到即 `null`。
- **Patterns to follow**：`Analyze.svelte` 的 `currentNode` / `trail` 推导循环；`crates/gui/frontend/src/lib/large-file-threshold.test.ts` 的纯函数单测形状。
- **Test scenarios**：
  - 深层文件：返回自根向下的祖先链，不含根与目标本身。
  - 目标是根的直接子项：返回空数组（表示留在根层）。
  - 中间层缺失 → `null`。
  - 目标不在树中 → `null`。
  - 目标是目录：同样能解析（清单只含文件，但函数不应对目录报错）。
- **Verification**：在 `crates/gui/frontend/` 下 `pnpm test` 通过。

### U6. GUI 清单跳转、目标高亮与来源标记

- **Goal**：清单行提供独立跳转控件；跳转后树导航切到目标层、目标行持久高亮并滚入视野、清单区块保持展开且标出来源行。
- **Requirements**：R1、R2、R3、R4、R5、R6、R9、R13、R14、R15、R16；KTD5、KTD8、KTD9。
- **Dependencies**：U5。
- **Files**：`crates/gui/frontend/src/lib/LargeFiles.svelte`、`crates/gui/frontend/src/routes/Analyze.svelte`、`crates/gui/frontend/e2e/analyze.spec.ts`。
- **Approach**：`LargeFiles` 增 `onJump: (path: string) => boolean` 与 `currentPath: string | null` 两个 prop，每行加独立「跳转」按钮并保留 `CopyButton`；行本身不绑任何点击处理、不加复选框（R15 的控件层守卫）；`onJump` 返回 `false` 时在该行下渲染路径已不在分析树中的提示。`Analyze.svelte` 的 `jumpToPath` 用 U5 求链后设 `navPaths`、清 `expanded` / `initializedReviews`（与 `enter` / `gotoTrail` 一致）、置 `jumpedPath` 并把目标行滚入视野；`enter` / `gotoTrail` 触发时清 `jumpedPath`（KTD5）。区块不折叠。
- **Patterns to follow**：`crates/gui/frontend/src/lib/UndoToast.svelte`、`ConfirmDelete.svelte` 的 `on*` 回调 prop 约定；`crates/gui/frontend/e2e/analyze.spec.ts` 既有归因用例的 mock 姿势。
- **Test scenarios**（e2e）：
  - 点某行跳转：面包屑走到目标所在层，目标行带高亮标记。
  - 清单区块跳转后仍展开，来源行有「当前」标记。
  - 清单行本身不可点选、无复选框，点击行不改 `marked`（只读回归）。
  - Covers AE4. 目标路径不在前端树中：行内出现提示，面包屑与列表一字不变。
  - Covers AE5. 目标已在当前层：面包屑不变，目标行获得高亮。
  - 再次导航（进入子目录或点面包屑）后高亮消失。
- **Verification**：`pnpm check` 无新增告警；`pnpm e2e` 的 analyze 用例全绿。

### U7. GUI 删除后清单不再列出已删项

- **Goal**：删除完成后清单重取并按前端树过滤，已删除的文件不再出现在清单里。
- **Requirements**：R7；KTD7。
- **Dependencies**：U6。
- **Files**：`crates/gui/frontend/src/lib/LargeFiles.svelte`、`crates/gui/frontend/src/routes/Analyze.svelte`、`crates/gui/frontend/e2e/analyze.spec.ts`。
- **Approach**：`LargeFiles` 增 `reloadToken: number` 与 `existsInTree: (path: string) => boolean`；`Analyze.svelte` 在删除完成剪树后 bump token。区块处于展开态且 token 变化即重取，并在展示前按 `existsInTree` 过滤（后端权威槽删除后不回剪，见 Sources）。展示条目数用过滤后的长度；截断披露仍来自后端 `total_matched`，其漂移见 Risks。
- **Patterns to follow**：`LargeFiles.svelte` 现有的惰性加载 + 归因 fail-soft 分支（失败降级不顶掉已拿到的清单）。
- **Test scenarios**（e2e）：
  - 删除清单中某个大文件后，清单里不再出现该路径。
  - 过滤掉条目时展示的条目数随之减少。
  - 重取失败时沿用既有错误分支，不把已展示的清单顶掉。
- **Verification**：`pnpm e2e` 的 analyze 用例全绿。

---

## Verification Contract

| 门 | 命令 | 覆盖 |
| --- | --- | --- |
| TUI 单测 | `cargo test -p mc-tui` | U1–U4 |
| Lint | `cargo clippy --all-targets` | 全部 Rust 改动；pedantic 全开，不得用 `#[allow]` 绕过新 lint |
| GUI 类型检查 | `pnpm check`（在 `crates/gui/frontend/`） | U5–U7 |
| GUI 单测 | `pnpm test` | U5 |
| GUI e2e | `pnpm e2e` | U6、U7 |

另外三条不是命令而是评审必须核对的契约：

- **只读边界仍是两个入口**：面板打开时键盘 `x`/`Space` 无效**且**鼠标点击不改 `marked`（`crates/tui/src/mouse.rs:49` 的守卫未被跳转改动）；GUI 清单行无复选框、点击行不改 `marked`。沿用上一版的同一条契约。
- **零新增数据来源**：`crates/gui/frontend/e2e/contract.test.ts` 不需要改动；评审核对没有出现第二条清单数据来源或第二条归因查询路径。
- **跳转不写授权状态**：全仓 grep 确认跳转路径上没有对 `marked` / `selected` / 删除授权的写入。

---

## Definition of Done

全局：

- R1–R17 各有实现单元或显式测试覆盖；AE1–AE6 各有对应测试场景。
- 五道验证门全绿，且上表三条评审契约逐条核对通过。
- 计划与实现同一 PR；分支/worktree 开发，不在 `main` 上改源码。
- 无遗留的探索性代码：钉住若中途试过在流式事件里重定位光标的写法，该分支必须从 diff 中移除，不留死代码。

按单元：

- U1 / U5：纯函数落地且单测覆盖「命中 / 中间层缺失 / 不在树中 / 深链」四类。
- U2：`AnalyzingLive` 的高亮与窗口起点全部走有效光标，无任何入口仍直接消费裸 cursor 做位置动作。
- U3：两态跳转、失败兜底、`F` 回程与锚点 clamp 均有测试；面板只读回归测试未被削弱。
- U4：live 与稳定态的删除完成文案各有一条断言。
- U6：跳转、高亮清除、只读回归、失败提示四类 e2e 场景全绿。
- U7：删除后清单不再列出已删项有 e2e 证据。

