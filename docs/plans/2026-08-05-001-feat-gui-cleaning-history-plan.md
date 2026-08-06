---
title: "feat: GUI 清理历史面 — 账本回看 + 任意历史 run 确定性撤销"
date: 2026-08-05
type: feat
artifact_contract: ce-unified-plan/v1
artifact_readiness: implementation-ready
execution: code
product_contract_source: ce-plan-bootstrap
depth: standard
origin: docs/plans/2026-07-17-025-feat-gui-one-click-undo-plan.md（其 Scope Boundaries 明列的两条 Deferred：「GUI history 视图」与「按历史 run 选择 undo」）；roadmap issue #27 方向 #4（history 追平 / undo 打赢）
---

# feat: GUI 清理历史面 — 账本回看 + 任意历史 run 确定性撤销

## Goal Capsule

**目标**：GUI 新增「历史」路由，读清理账本回看历次 clean/purge/orphans，并对任意一条历史 run 提供确定性撤销——不再限于「刚刚那次」。

**权威层级**：`mc_core::history` + `mc_core::restore` 是恢复语义的唯一真源。本轮**只增加观测**（KTD2 的 `AlreadyAtOriginal`），不改变任何放回行为、不放宽任何护栏。既有 `undo(run_id)` 命令形状已正确，直接复用。计划正文与 `CONCEPTS.md` 冲突时以 `CONCEPTS.md` 为准。

**停止条件**：R1–R12（含 R8b、R8c）各有测试覆盖、护栏经手工攻击验证、Verification Contract 全绿。遇到需要**放宽** restore 护栏（覆盖原址、跳过 inode 校验、跨卷复制回退）的需求，停下上报——那会动到已出货的删除授权链。KTD2 的改动不属此列：它在既有分支内补一次只读观测，不改任何一条「什么情况下可以移动文件」的判据。

**执行画像**：前后端各半的中等改动。U2 触及 `mc_core::restore` 与三个消费面，是本轮回归风险最高的单元，须先于历史面落地。

**尾巴归属**：由调用方（LFG）负责提交与 PR。

---

## Product Contract

### Summary

GUI 增加第六个顶层路由「历史」。它从 `~/.local/state/maccleaner/history.jsonl` 读回历次清理，按时间倒序列出「多久以前 · 类型 · 释放量 · 项数 · 分类构成」，展开某条时探测它此刻是否仍可放回，可放回则提供「撤销这次清理」。撤销复用既有 `undo(run_id)` 命令，一字不改其语义。

三个前置改动让这个入口诚实：`HistoryCommand` 加 `Orphans` 变体，止住孤儿清理今天在 CLI 里被错标为 clean（KTD5）；`mc_core::restore` 补一个 `AlreadyAtOriginal` 状态，把「已被放回」与「废纸篓已清空」这两个今天同值、但物理上相反的情形分开（顺带修 CLI 今天同一处的误导文案）；新增 `list_history` 返回**投影后的摘要**而非整本账本——原始条目含完整路径清单，一次 clean 可达上万条，整本回传会撑爆 IPC。

**Product Contract preservation:** 无独立需求文档（solo 直接规划）。产品意图取自计划 025 明列的两条 Deferred，未改动任何既有产品范围。

### Problem Frame

**痛点**：GUI 只能撤销「刚刚那次」。`crates/gui/frontend/src/routes/Clean.svelte:189` 的 `lastRunId` 是组件内 `$state`——切到别的 tab 或关窗，它就没了。此时账本里的条目还在、废纸篓里的文件也还在，但 GUI 再也没有入口能碰到它们。CLI 用户敲 `maccleaner history` 就能看见、`maccleaner undo <run-id>` 就能放回。

**为什么现在做**：计划 025 在 Scope Boundaries 里把这两件事明确记为「留待 GUI history 视图落地时做」。CLI 侧 `history`（PR #53 前）与 `undo`（PR #53）都已出货并有测试；GUI 复用的边际成本主要在前端，核心引擎一行不用改。这是 STRATEGY.md「多界面适配」track 上一个可证的不对等。

**约束来源**：`CONCEPTS.md` 的移废纸篓语义与零遥测承诺；账本的旁路观测语义（`crates/core/src/history.rs:193-219`）。

### Requirements

**账本回看**

- **R1** 历史面按时间倒序列出账本中的历次清理，每条呈现相对时间、命令类型、释放量、成功项数与分类构成。
- **R2** 账本不存在或为空时呈现空状态，不呈现为错误。空状态与列表头须**声明覆盖范围**：此处只记录命令行与桌面端的清理，TUI 的删除不写账本（KTD6 的既有缺口）——否则对以 TUI 为主的用户，「清理后会在此累计」是一句会被证伪的承诺。
- **R3** 账本读取只发生在明确时机（进入路由、用户主动刷新、本行撤销后），不做轮询；界面须让用户能看出数据是某一时刻的快照。
- **R4** 账本中存在无法解析的行时，如实告知跳过了几行，不静默吞掉。

**撤销**

- **R5** 每条记录若其账本条目含非空 `restorable` 映射**且展开后的只读探测报告含 `Restored`**，才提供「撤销这次清理」，按该条自身 `run_id` 精确命中。仅账本映射非空不足以呈现可撤销（见 R9）。
- **R6** `restorable` 为空的记录不提供撤销，只陈述可证实的事实「本次清理无确定性落点记录，无法自动放回」。**不得**承诺「到废纸篓即可放回」——`--permanent` 删除同样写账本且 `restorable` 同为空（`crates/cli/src/commands/clean.rs:139` 在 mode 分支之后无条件 record），与「Trash 但落点未捕获」在账本上不可区分，承诺放回就是 R11 禁止的暗示。废纸篓入口可留，但措辞不作承诺（如「可到废纸篓查看是否还在」）。
- **R7** 撤销结果如实呈现：放回 N 项、跳过 M 项、失败 K 项，跳过与失败视觉分列，逐项失败原因可见。**若实际放回数少于该行探测时承诺的可放回数**，须显式说明二者不一致（探测之后废纸篓发生了变化）并重新探测该行——探测是对探测时刻的判断，不是对撤销时刻的承诺。
- **R8** 同一 `run_id` 在同屏的多个入口至多真正执行一次 restore；已有实际放回的结果被重放，不重复发 IPC。
- **R8b** 历史面对每条记录独立持有撤销状态；一行的撤销**在界面状态上**不影响其余行。
- **R8c** 同一原址被多次清理时（缓存目录的常态），撤销较早的 run 会占住原址、使更晚那次再也无法自动放回（`restore.rs:116` 的绝不覆盖）。界面须在展开时显式提示这一后果，不得让用户以为各行互不相干。

**诚实**

- **R9** 一条记录「是否仍可放回」的呈现必须来自对当前文件系统的只读探测，不得由「账本里有 `restorable`」直接断言——落点可能已被清空废纸篓、已被上次撤销移走、或名字被复用。
- **R10** 界面只作它能**证明**的表述。「已放回原处」须由 inode 身份比对证实（rename 保持 inode），不得由「原址有同名文件」推断——缓存重建会让后者恒真；证明不了时不编造成因。
- **R11** 界面不得暗示永久删除可撤销。
- **R12** 历史面的每一条数字（单条释放量、分类小计、列表合计）与账本条目自身的算术关系自洽；条数被截断时显式告知。

### Acceptance Examples

- **AE1** 账本有 3 条记录（2 clean、1 purge），进入历史面 → 倒序列出 3 行，最新在最上；每行显示相对时间、类型、释放量、项数。
- **AE2** 展开某行 → 探测显示可放回 N 项 → 点击撤销后文件回到原路径，行转为已撤销态。
- **AE3** 某条记录已被上一次撤销放回（原址文件 inode 与账本记录一致）→ 展开后显示「已放回原处」，**不**显示为可撤销。
- **AE4** 某条记录 `restorable` 为空 → 无需探测即显示「无确定性落点记录，无法自动放回」，不提供撤销；废纸篓入口的措辞不承诺文件一定在那里（该记录可能来自 `--permanent`）。
- **AE5** 在 Clean 回执撤销后切到历史面并展开该行 → 显示「已放回原处」而非「可撤销」（跨 tab 陈旧读取的回归护栏）。
- **AE6** 账本文件不存在 → 空状态文案，无错误横幅。
- **AE7** 账本中间有一行坏 JSON → 列表正常显示其余记录，并提示跳过 1 行。
- **AE8** 撤销一条较早的 run，账本中存在更晚的其他 run → 只放回该条的项，更晚条目的落点原样保留。
- **AE9** 账本条数超过展示上限 → 显示最新 N 条并显式告知总数，不静默截断。
- **AE10** 清理后用户清空了废纸篓、App 又重建了同名缓存文件 → 展开该行**不得**显示「已放回原处」（inode 不符），而显示为已无法自动放回。
- **AE11** 同一缓存目录被 run A 与更晚的 run B 先后清理 → 展开 A 时提示「这些项在更晚的清理中被再次删除，撤销本次会拿回较旧的版本，并使更晚那次无法自动放回」，并标出 B 的时间。
- **AE12** 展开时探测报可放回 5 项，用户读明细期间在 Finder 清空了废纸篓，随后点撤销得到放回 0 项 → 界面显式说明与探测时的落差，并重新探测该行，而不是只显示「放回 0 项」。
- **AE13** 以 TUI 为主的用户打开历史面 → 空状态明确声明覆盖范围（只记录命令行与桌面端清理），而不是笼统承诺「清理后会在此累计」。

### Success Criteria

- 关窗重开后，历史面仍能撤销上一次会话的清理（今天做不到）。
- GUI 与 CLI 对**同一 `run_id`** 的可放回判断一致（两侧同走 `select_entry(Some(id))` + 同一套 `restore` 判定）。
- 无任何一条界面表述在物理上不可证实。

### Scope Boundaries

**本计划做**

- `mc_core::restore` 补 `AlreadyAtOriginal` 状态（KTD2），同步修 CLI 误导文案与前端 `countRestore` 的静默兜底。
- 新 Tauri 命令 `list_history`（投影摘要 + 截断披露）与 `probe_run`（按需只读探测），注册与前端类型包装。
- 新 GUI 路由「历史」+ 导航项 + 命令面板注册。
- 修 `crates/gui/src/commands/orphans.rs:85` 把孤儿清理误记为 `HistoryCommand::Clean` 的既有缺陷（详见 KTD5）。

**不做（Deferred to Follow-Up Work）**

- **TUI 历史态**：本轮排除，理由见 KTD6，不是含糊带过。
- **TUI 删除写账本**：KTD6 挖出的既有缺口——TUI 的删除一条账本都不写（`crates/tui/src/delete.rs:169` 丢弃 `CleanReport`），故 TUI 用户的清理在 CLI/GUI 的历史里也看不到、撤销不了。这是 TUI 历史面的**前置**，独立工作线。本轮不做但记录在案。
- **撤销状态的跨 tab 前端同步**：不引入应用级 store，理由见 KTD4——物理事实可观测，比缓存同步更可靠。
- **删除/清空账本**：账本是 `O_APPEND` 的旁路观测（`crates/core/src/history.rs:179-192`）。给它加改写路径会让它从观测变成第二权威，且「删掉记录」与「文件仍在废纸篓」会产生新的不一致面。明确不做，但界面会显示账本路径，用户可自行处理（CLI 已有此先例）。
- **账本裁剪/轮转**：与上同源，独立命题。本轮只用 KTD3 的条数上限把规模问题挡在 IPC 边界之外。
- **uninstall/analyze 写账本**：计划 025 KTD5 的既有决策，本轮不改。
- **CLI 无参 `undo` 的选取口径**：`select_entry(entries, None)` 只看账本字段、不探测（`crates/core/src/history.rs:171`），故它可能选中一条 GUI 探测判为 `AlreadyAtOriginal` 的记录并再跑一次 restore（安全但多余）。这是既有行为，本轮不收敛——成功判据已按 `run_id` 收窄。
- **账本记录 `delete_mode`**：让界面能区分 `--permanent` 与「Trash 但落点未捕获」的唯一彻底解法，但要扩账本 schema，与「schema 不变」的假设冲突。本轮用 R6 的措辞回避（不承诺放回），彻底解法留待独立评估。

**不属于本产品身份**

- 云端同步、跨机历史。零遥测是硬承诺。

### Dependencies / Assumptions

- 账本 schema 不变。`HistoryEntry`/`RestoreEntry` 不加字段（KTD5 的 `HistoryCommand` 变体除外，向后兼容）。
- 开发机上账本不存在（已核实）——空状态是首屏默认，须优先做对。

---

## Planning Contract

### Key Technical Decisions

#### KTD0 — 恢复语义沿用 CLI 已出货的那套，不为 GUI 另起一套

*(session-settled: user-approved — chosen over「为 GUI 重新设计恢复语义或放宽到撤销最近一次」：这些语义是已实现并有测试的既有契约，重新发明会引入不一致与安全退化。)*

四条不可动摇：**Trash-only**（`--permanent` 不可撤销，绝不承诺）；**按 `run_id` 精确命中**（不用「最近一次」——账本是 CLI/GUI 共享文件，会被并发的终端清理劫持）；**无 `restorable` 映射时降级到「打开废纸篓用 Finder 放回」**（不静默失败）；**写账本是旁路观测**（失败只 warn，不中断清理主流程）。

本轮的所有决策都在这个信封内。KTD2 增加的是**观测**（把已能看到的事实报出来），不触碰这四条中的任何一条。

_本轮选题本身亦为已定_：做 GUI 清理历史面（*session-settled: user-directed* — chosen over「修 PR #70 遗留的两处纵深防御 / `.mc.toml` 本机策略 / 规则签名数据集 + 社区 CI 契约」：前者作者自评需非常规时序才可达且不影响删除授权链，后两者在 ideation 里排序靠后且需新增整套基础设施）。

#### KTD1 — 可放回状态由 `restore(dry_run=true)` 只读探测得出，不由账本字段推断

`restorable` 非空只说明**清理当时**捕获到了落点，不说明**此刻**还能放回。三种情形会让它失效：上次撤销已把文件移走、用户清空了废纸篓、macOS 复用名字导致 inode 不符。仅凭「账本里有映射」就渲染「可撤销」，是判据与产物解耦的教科书案例——账本里的映射对已清空的废纸篓恒为真。

`restore::restore(entries, true)` 是只读探测：它跑与真实放回**完全相同**的判定（`crates/core/src/restore.rs:107-122`），报告每项将会发生什么，不移动任何文件（`restore_dry_run_moves_nothing` 已钉死）。CLI 已把它暴露为 `maccleaner undo --dry-run`。用它而不是在 GUI 侧重写一遍存在性检查——重写就是第二套判定，必然漂移。

探测的调用时机与成本约束见 KTD3（按需单条，不在列表期批量做）。

#### KTD2 — 用 inode 身份**证明**「已放回」，而不是靠「原址有文件」猜

**（这是本计划最重要的诚实约束。）** 逐行推演 `restore_one` 的判定顺序（`crates/core/src/restore.rs:107-122`）：

| 物理情形 | 命中的分支 | 现状返回 |
| --- | --- | --- |
| 已被上次撤销放回 | 落点 `symlink_metadata` 失败 | `SkippedTrashMissing` |
| 用户清空了废纸篓 | 落点 `symlink_metadata` 失败 | `SkippedTrashMissing` |
| 名字复用、inode 不符 | ino 比对失败 | `SkippedTrashMissing` |

三者现状同值。判别信号在原址侧，但落点缺失分支直接 return，从未观测原址。

**先说一个被否掉的做法**：只判「原址存不存在」。它在 clean 这个最常见的清理类型上会**主动骗人**——clean 逐文件归类（`scanner.rs:319` 的 `push_file`，一次 `Library/Caches` 清理可产生上万条），删的正是缓存文件，App 下次启动几秒内就重建同名文件。于是「用户清空了废纸篓（数据永久没了）+ App 重建了缓存」会被报成「原址已有文件，可能此前已放回」，把用户往「你的东西还在」推。这比现状更危险：现状最多让用户以为没了（保守），这个错法让用户以为还在（安抚），而真相是不可恢复。

**决策：比对 inode，不只比对存在性。** 放回走 `fs::rename`（`restore.rs:130`），**rename 保持 inode 不变**（已实测验证）。账本的 `RestoreEntry.trashed_ino` 记的正是那个文件的 inode。改动**只在「落点缺失」这一个既有分支内部**展开，三种出口：

- 原址存在 **且** 其 inode == `trashed_ino` → 这就是当初那个文件，**确实已被放回**。App 重建的新文件必然是不同 inode，冒充不了。→ 新增 `RestoreStatus::AlreadyAtOriginal`
- 原址存在但 inode 不符（缓存重建、用户新建同名） → 仍 `SkippedTrashMissing`。**注意不要图省事复用 `SkippedTargetOccupied`**：那个状态的既有语义是「落点还在废纸篓、原址被占所以不覆盖」，隐含「你的文件还等着」；而这里落点已经没了，文件并不在等着。用错状态就是换个方式撒同一个谎。
- 原址不存在 → 落点也没了，文件确已消失 → 仍 `SkippedTrashMissing`

落点仍在的那条主路径（含既有的落点 ino 校验与 `SkippedTargetOccupied`）**一行不动**。

这不是「加一档猜测」，是把一个**可证明**的事实报出来。而且它复用的正是本仓已有的 inode 身份校验思路——`restore.rs` 的 headline 安全场景（macOS 清空废纸篓后名字复用）就是靠 inode 防误恢复。

_为什么改 core 而不是在 GUI 命令层自己判_：CLI 今天就在同一处撒同样的谎——`crates/cli/src/commands/undo.rs:88` 对已撤销的运行打印「跳过（废纸篓中已无此项）」。判别放 GUI 层等于让 CLI 继续错，违反本仓「同一语义单一真源」的一贯做法（`select_entry` 从 CLI 上提到 core 就是先例，见 `history.rs:466` 注释）。

_剩余的诚实边界_：inode 会被复用（文件删除后号可回收）。这是极低概率且需要恰好命中同一号，与本仓既有 inode 校验承担的是同一风险等级——不为它单开一档，但也不把结论说成绝对。文案用「已放回原处」这个可证实的表述，不加「绝对」「保证」这类强化词。

_代价（必须一并处理）_：`RestoreStatus` 加变体会破坏前端联合类型契约。`crates/gui/frontend/src/lib/ipc.ts:137-151` 的 `countRestore` 用 `else` 兜底把未知状态**默默归入 skipped**——新变体会被静默吞掉且不报错。这是必须在同一改动里堵上的洞，见 U2 的测试场景。`RestoreStatus` 不进账本（账本只存 `RestoreEntry`），故无持久化格式影响。

#### KTD3 — `list_history` 返回投影摘要，倒序 + 条数上限，探测按需单条

`HistoryEntry` 含 `deleted_paths` 与 `restorable` 两份完整路径清单。按真实形状估算：单条 1000 项约 0.27 MiB，5000 项约 1.34 MiB；100 条这样的记录整本回传约 27 MiB。而 clean 是**文件级**归类（`scan_with_rules` 按最长前缀把文件归入规则），一次系统缓存清理上万条路径完全可能。历史列表一个字段都用不到这些路径。

**两条边界**：

1. **投影**。`list_history` 每条只返回 `run_id` / `timestamp` / `command` / `freed` / `count` / `categories` / `restorable_total`。**不含**路径清单。撤销走既有 `undo(run_id)`，它自己从账本读完整映射——路径从不过 IPC。
2. **上限 + 显式披露**。倒序取最新 N 条（默认 100），回传 `total_matched` 让界面显式告知截断。本仓已有「杜绝静默截断」的先例（`crates/gui/frontend/src/lib/ipc.ts:360` 的 `LargeFileReport` 注释）。

**探测不阻塞首屏，但也不要求用户逐条点开**。这里有一个必须避开的坑：这个功能存在的理由就是「哪些还能拿回来」，若折叠列表只能把行分成「确定不能」与「不知道」两类，用户得逐条展开才能扫出候选——默认上限 100 条就是最坏 100 次点击，功能的核心问题被挪到了交互之后。

故取中间路线：**首屏同步渲染账本静态事实**（时间/类型/释放量/项数/分类，外加 `restorable_total == 0` 这一无需探测的判断），**绘制完成后对当前可视行异步并发探测**（带并发上限，滚动时补探），展开某行可强制重探。探测走独立命令 `probe_run(run_id)`，与 `list_history` 分离——这样探测的成本、失败与时机都不拖累列表本身。

_成本口径要诚实_：每条探测 = 每个 `restorable` 项 1–2 次 `symlink_metadata`。按上限 100 条、每条平均 200 项估算约两万次 syscall。**不要引用本机 EDR 的 syscall 税来论证这件事**——`docs/solutions/tooling-decisions/edr-syscall-tax-distorts-cpu-measurement.md` 的结论恰恰是本机环境会放大测量、不代表真实用户，拿它当设计依据是把那条学习用反了。真正的理由是可视行探测让成本与用户实际在看的条数成正比，而不与账本长度成正比。

**探测的返回体同样要投影**（否则边界从后门放回来）。`RestoreOutcome` 每项含 `original` + `trashed_to` 两个完整路径（`crates/core/src/restore.rs:41-47`），一项约 229 字节——5000 项就是 1.09 MiB，与 KTD3 挡掉的账本原始条目同量级。故 `probe_run` **不原样返回 `RestoreReport`**，只回五类状态计数 + `total_probed` + 一份有上限的失败样例（前 20 条 `original` 与原因）+ `sample_truncated` 标志。

_权衡_：用户要多一次交互才知道某条能否撤销。换取打开历史面恒定廉价，且探测成本与用户实际关心的条数成正比而非与账本长度成正比。

#### KTD4 — 跨界面一致性靠观测物理事实，不靠同步前端状态

2026-07-17 踩过一次同形缺陷：`CleanReceipt` 与 `UndoToast` 各守各的 in-flight 状态、互相看不见，先点吐司再点回执会对已放回的文件二次 restore，得到「已放回 0 项 · 跳过 N」的误导报告。修法是把生命周期上提到路由组件（`crates/gui/frontend/src/routes/Clean.svelte:212-227` 的 `undoResult`/`undoPromise`）。

历史面是第三个入口，且在另一棵组件子树里。自然的反应是「再上提一层到应用级共享 store」——**但这里不需要，而且会更糟**。核实过 `crates/gui/frontend/src/App.svelte:137-147`：tab 是互斥 `{#if}` 链，无 keep-alive，切 tab **销毁**旧路由组件；`UndoToast` 虽是 `position: fixed` 浮层，也随路由销毁一起消失。所以：

- **同屏竞态不存在**。回执与历史面不可能同时在屏。
- **真实风险只有一个方向**：在 Clean 撤销成功 → 切到历史面 → 该 run 显示什么。若历史面只看 `restorable` 非空，它会显示「可撤销」，点下去得到全 `SkippedTrashMissing` 的误导报告——正是那条学习记载的、已修过一次的 bug 在新界面重现。

**而这个方向 KTD1/KTD2 的探测已经解决**：探测会验出原址文件的 inode 与账本记录一致，返回 `AlreadyAtOriginal`。历史面显示「已放回原处」，不再谎称可撤销。

**决策：不引入应用级 store。** 那会为解决一个探测已解掉的问题，引入一个跨 tab 的缓存生命周期问题（何时失效？跨会话怎么办？——而物理事实本来就跨界面一致）。这是那条学习的更深一层：**能观测的就别缓存**。

_保留的原有护栏_：路由内 `undoResult`/`undoPromise` 的合并与缓存**原样不动**（它防的是同一屏内两入口的二次 restore，仍然有效）。历史面自己也按同样形状持有一份 per-run 状态——它有 N 行，每行需要独立的 in-flight/结果状态，不能复用 `CleanReceipt` 的单例形状。

_这一条必须有回归护栏_：跨 tab 陈旧读取（Clean 撤销 → 切历史 → 断言显示「已放回原处」而非「可撤销」）要有 e2e，并按 U6 手工攻击它。

#### KTD5 — 顺手修 `orphans` 把孤儿清理误记为 `clean` 的既有缺陷

`crates/gui/src/commands/orphans.rs:85` 写的是 `HistoryCommand::Clean`。这不是本轮引入的，但它**今天就已经在骗用户**：`maccleaner history` 用 `entry.command.label()` 渲染类型列（`crates/cli/src/commands/history.rs:50`），`maccleaner undo` 也用它（`undo.rs:37/75/78`）——孤儿清理在 CLI 里现在就显示为 "clean"。

历史面加类型列会让这个谎言多一个展示面。修法：`HistoryCommand` 加 `Orphans` 变体。`#[serde(rename_all = "lowercase")]` 使旧行不受影响；`label()` 补一支。

_权衡_：动了 core 的一个 enum。但这是修既有事实错误，不是扩语义——把它留着并在新界面上复述，比修它代价大。

#### KTD6 — TUI 本轮排除（明确排除，非遗漏）

**决定性理由：TUI 一条账本都不写。** 全仓 `record_run` 的调用方只有 CLI 的 `clean`/`purge` 与 GUI 的 `clean`/`purge`/`orphans`；`crates/tui/src/` 里零次。更彻底的是 `crates/tui/src/delete.rs:169` 把 `Engine::clean` 的 `CleanReport` 直接丢掉（`Ok(Ok(_report)) => {}`）——而这个 report 是 `trashed_to`/`trashed_ino` 的**唯一**来源，也就是 `restorable` 的唯一来源。

所以现在给 TUI 加历史面，用户看到的是 CLI 与 GUI 的清理记录，**而他自己在 TUI 里的删除一条都不在里面、也永远撤销不了**。在一个主打「你可以反悔」的功能上，这是比没有功能更糟的信任缺口。

补上它也不是一行的事：`delete.rs:149-158` 的 `spawn_trash_thread` 把项拍平成 `(PathBuf, u64)` 后**合成假的 `ScanItem`**（`SafetyLevel::Safe` + 空 category），账本条目的分类聚合会因此全部落进空分类。要写出有意义的账本，得先把真实的 category/safety 一路带到删除线程。这是一条独立的工作线。

次要理由（成本）：`AppState` 现有 8 个变体（`crates/tui/src/app.rs:10`），全仓 `AppState::` 匹配点约 132 处分布在 11 个文件，其中 `crates/tui/src/lib.rs` 一个文件占 50 处且总长 2221 行。其中只有三处是编译期强制的（按键分派、渲染分派、`keymap::hints_for`），其余**漏改不报错**——鼠标滚动与点击分派都是 `_ => {}` 兜底，新列表会得到一个能用的键盘和一个死掉的滚轮，而编译器不吭声。加上「新列表 = 新坐标系」这笔本仓反复付过的代价（`docs/solutions/design-patterns/render-layer-sort-permutation-indices.md`），代价与当前收益不匹配。

**结论：排除，且必须显式披露**——不在 README 或帮助里暗示 TUI 有历史功能。正确的补法是先让 TUI 删除写账本，再加历史面；届时应连同 Orphans（今天也不在 TUI 菜单里）一起补，而不是单点追加。

### High-Level Technical Design

数据流。新增部分标 `*`：

```mermaid
sequenceDiagram
    participant HIS as History.svelte*
    participant ROW as HistoryRow.svelte*
    participant LST as tauri list_history*
    participant PRB as tauri probe_run*
    participant UND as tauri undo（既有）
    participant CORE as mc_core history + restore

    HIS->>LST: invoke("list_history", { limit })
    LST->>CORE: history::load(default_path())
    CORE-->>LST: Vec<HistoryEntry>
    Note over LST: 投影掉路径清单、倒序、截断（KTD3）<br/>不做任何文件系统探测
    LST-->>HIS: HistoryListing { entries, total_matched, skipped_lines }*

    Note over HIS,ROW: 首屏渲染到此为止，不阻塞于探测。

    ROW->>PRB: 绘制后对可视行异步探测（滚动补探；展开可强制重探）*
    PRB->>CORE: select_entry(Some(run_id)) + restore(dry_run=true)
    Note over CORE: 只读：同一套判定，不动文件
    CORE-->>PRB: RestoreReport
    Note over PRB: 投影成 ProbeSummary：五类计数 + 有上限的失败样例<br/>不回完整路径清单（KTD3 探测侧边界）*
    PRB-->>ROW: ProbeSummary → 派生三档*

    alt 探测有 Restored
        ROW->>UND: 点撤销 → invoke("undo", { runId })
        UND->>CORE: select_entry(Some(run_id)) + restore(dry_run=false)
        CORE-->>UND: RestoreReport
        UND-->>ROW: 渲染放回/跳过/失败三类
    else 有 AlreadyAtOriginal
        Note over ROW: 「已放回原处」——inode 证明，非推断*
    else 皆无
        Note over ROW: 「废纸篓中已无这些项」+ 打开废纸篓
    end
```

每行的状态判定（**这张表是 R9/R10 的实现契约**）：

```mermaid
flowchart TD
    A[账本条目] --> B{restorable_total == 0?}
    B -->|是| C["无确定性落点记录<br/>→ 打开废纸篓（R6）<br/>无需探测"]
    B -->|否| D["用户展开 → probe_run（KTD3 按需）"]
    D --> E{探测结果}
    E -->|"有 Restored"| F["可撤销 N 项"]
    E -->|"有 AlreadyAtOriginal"| G["已放回原处<br/>（inode 证明，R10）"]
    E -->|"皆无"| H["废纸篓中已无这些项<br/>→ 打开废纸篓"]
```

### Assumptions

（pipeline 模式下未逐一确认，按最贴合既有架构的默认推进）

- **A1** 历史面是第六个顶层路由，与既有五个并列。理由：它是独立的产品能力（回看 + 跨会话撤销），挂在 Clean 下会让 purge/orphans 的记录无处安放。
- **A2** 相对时间格式化在前端做一份 TS 实现，与 `crates/cli/src/commands/history.rs:74-81` 的 Rust 版并存。这**违反单一真源**，故显式记录：另一选择是命令返回预格式化字符串，但那会把展示层语义塞进 IPC。选择前端实现，并加一条分档对齐的契约测试（照 `history.rs:88` 的 `humanize_age_buckets` 先例）——否则同一条记录 CLI 说「1 小时前」、GUI 说「59 分钟前」。
- **A3** 刷新时机取「进入路由（`onMount`，tab 销毁重建天然覆盖切走再切回）+ 显式刷新按钮 + 本行撤销后重拉」，不做文件监听（要引 `tauri-plugin-fs` 依赖 + 新事件通道，收益不匹配）。
- **A4** 长驻窗口里相对时间不设定时器自动刷新，切 tab 时重算即可。
- **A5** 历史面的撤销**不加** type-to-confirm。放回是安全动作（不覆盖、逐项降级），加确认反而暗示危险；改用「展开先看分类明细再点」来防误触。
- **A6** 展示上限默认取 100 条最新记录。真实账本规模无法在本机测得（开发机无账本），故取一个保守值并显式披露截断，而非猜一个「够大」的数。

---

## Implementation Units

### U1. `HistoryCommand` 补 `Orphans` 变体，修正孤儿清理的类型记录

**Goal:** 让账本如实记录孤儿清理的命令类型，止住 CLI 今天就在展示的错误标签（KTD5）。

**Requirements:** R1（类型列如实）

**Dependencies:** 无

**Files:**
- `crates/core/src/history.rs`（`HistoryCommand` 加 `Orphans`；`label()` 补一支；测试）
- `crates/gui/src/commands/orphans.rs`（`record_run` 改传 `HistoryCommand::Orphans`）

**Approach:**
1. `HistoryCommand` 加 `Orphans` 变体。`#[serde(rename_all = "lowercase")]` 已在（`history.rs:24`），序列化为 `"orphans"`。
2. `label()` 返回 `"orphans"`。
3. `orphans.rs:85` 改传新变体。

旧账本行不含 `"orphans"` 值，反序列化不受影响；新写的行 CLI 也能读（`label()` 已覆盖）。

**Execution note:** 先加一个断言「孤儿清理写入的条目类型是 Orphans」的失败测试，再改实现——这是行为修正，不是重构。

**Patterns to follow:** `crates/core/src/history.rs:22-38` 既有 enum 与 `label()`。

**Test scenarios:**
- `HistoryCommand::Orphans` 序列化为 `"orphans"`，反序列化往返相等。
- 不含 `restorable` 且 `command` 为旧值 `"clean"` / `"purge"` 的旧行仍能加载（回归 `load_old_entry_without_restorable_field_defaults_empty` 的兼容承诺）。
- `label()` 对三个变体各返回对应字符串。
- GUI `clean_orphans` 成功后写入的账本条目 `command == Orphans`（在 `crates/gui/src/commands/orphans.rs` 的测试模块，用临时账本）。

**Verification:** `cargo test -p mc-core history::` 与 `cargo test -p mc-gui orphans` 全绿；`maccleaner history` 对孤儿记录显示 `orphans`。

---

### U2. `RestoreStatus::AlreadyAtOriginal`：用 inode 证明「已放回原处」

**Goal:** 把「文件确实已被放回」从猜测变成可证明的判定，并同步修正 CLI 今天的误导文案（R9 / R10 / KTD2）。

**Requirements:** R9, R10

**Dependencies:** 无

**Files:**
- `crates/core/src/restore.rs`（`RestoreStatus` 加 `AlreadyAtOriginal`；`restore_one` 落点缺失分支内补原址 inode 比对；`skipped_count` 归类；测试）
- `crates/cli/src/commands/undo.rs`（渲染补一支，修正误导文案）
- `crates/gui/frontend/src/lib/ipc.ts`（`RestoreStatus` 联合类型加成员；**修 `countRestore` 的 `else` 兜底**）
- `crates/gui/frontend/src/lib/CleanReceipt.svelte`（`skippedOutcomes` 的状态过滤补新成员）

**Approach:**
1. `restore_one` 现在的第一分支是「落点 `symlink_metadata` 失败 → `SkippedTrashMissing`」。改为在这一分支**内部**展开：原址存在**且 inode == `entry.trashed_ino`** → `AlreadyAtOriginal`；其余（原址不存在，或原址存在但 inode 不符）→ 仍 `SkippedTrashMissing`。**落点仍在的主路径一行不动**，任何放回行为都不变。
2. inode 相等即证明是同一个文件：放回走 `fs::rename`（`restore.rs:130`），rename 保持 inode。App 重建的同名新文件必然是不同 inode，故不会被误报（这正是只判存在性会犯的错，见 KTD2）。
3. **不要**把 inode 不符的情形归到 `SkippedTargetOccupied`——那个状态隐含「文件仍在废纸篓等着」，而此处落点已消失（KTD2 已论证）。
4. `RestoreReport::skipped_count` 把新状态计入跳过（它不是失败）。
5. CLI 渲染补一支：`AlreadyAtOriginal` → 「跳过（已放回原处）」。今天它对这种情形打印「废纸篓中已无此项」（`crates/cli/src/commands/undo.rs:88`），技术上为真、语义上误导。
6. **前端 `countRestore` 的 `else` 兜底是个静默吞噬点**（`crates/gui/frontend/src/lib/ipc.ts:145-149`）：未知状态被默默归入 skipped，加新变体不会报错。改为对四个已知状态显式分支。

**Execution note:** 先加失败测试（已放回的项应得 `AlreadyAtOriginal`；缓存重建的项**不应**得它），确认红，再改实现。这是行为可观测性的修正，不是重构。

**Patterns to follow:** `crates/core/src/restore.rs:136-320` 的测试风格——每条用 tempdir 造真实文件系统状态，断言状态**与**文件系统事实两者。inode 比对的既有先例就在 `restore_one` 自身的落点身份校验（`:113`）。

**Test scenarios:**
- 真放回一次后再 `restore` → 该项报 `AlreadyAtOriginal`（这条要改既有的 `restore_is_idempotent_second_run_all_trash_missing`，改后仍须断言**文件未被二次移动**）。
- **缓存重建场景（KTD2 的核心防线）**：落点已删除（模拟清空废纸篓）+ 原址另建一个同名但**不同 inode** 的文件 → 必须报 `SkippedTrashMissing`，**不得**报 `AlreadyAtOriginal`。这条锁死「只判存在性」那个错法。
- 落点已移走且原址为空 → 仍 `SkippedTrashMissing`。
- 落点在但 ino 不符 → 仍 `SkippedTrashMissing`。
- `skipped_count` 把 `AlreadyAtOriginal` 计入跳过，`restored_count`/`failed_count` 不受影响。
- dry-run 下同样报 `AlreadyAtOriginal` 且**不移动任何文件**。
- 前端 `countRestore` 对四种状态各归类正确（含新成员），且新增一个未知状态时**不静默归入 skipped**。

**Verification:** `cargo test -p mc-core restore::`、`cargo test -p maccleaner`（CLI 包名即二进制名）、`pnpm test`；`cargo clippy --all-targets` 干净。

---

### U3. `list_history` 与 `probe_run`：两侧都投影

**Goal:** 后端提供历史列表数据源与单条可放回探测，**两者的返回体都与路径数解耦**（R1 / R4 / R9 / R12 / KTD1 / KTD3）。

**Requirements:** R1, R4, R9, R12

**Dependencies:** U2（探测要能报 `AlreadyAtOriginal`）。与 U1 只在测试夹具上耦合（`orphans` 那条夹具），非实现依赖，两者可并行。

**Files:**
- `crates/gui/src/commands/history.rs`（新建，两条命令）
- `crates/gui/src/commands/mod.rs`（挂载 `pub mod history;`）
- `crates/gui/src/lib.rs`（`generate_handler!` 注册两条）

**Approach:**
1. 照 `crates/gui/src/commands/undo.rs:21-27` 的形状，各拆一个纯函数（`list_from_ledger(ledger_path, limit)`、`probe_from_ledger(ledger_path, run_id)`），`#[tauri::command]` 只做 `spawn_blocking` 包装——测试用 tempfile，不碰真实 `~/.local/state`。
2. `HistorySummary`（`Serialize`）字段：`run_id`、`timestamp`、`command`、`freed`、`count`、`categories`、`restorable_total`。**不含**路径清单（KTD3）。
3. `HistoryListing`：`entries`、`total_matched`、`skipped_lines`。倒序、取最新 `limit` 条。
4. `probe_run(run_id)` → `select_entry(Some(&run_id))` → `restore::restore(&entry.restorable, true)` → **投影成 `ProbeSummary`**：五类状态计数（`restored` / `already_at_original` / `skipped_target_occupied` / `skipped_trash_missing` / `failed`）+ `total_probed` + 前 20 条失败样例 + `sample_truncated`。**不原样返回 `RestoreReport`**——那会把完整路径清单推过 IPC，正是 KTD3 要挡的（一项约 229 字节，5000 项即 1.09 MiB）。**探测只在此命令发生**，`list_history` 不探测。
5. **坏行计数**：`history::load` 跳过坏行只 warn，不告诉调用方跳了几行（`crates/core/src/history.rs:226-247`）。为满足 R4，命令层自己数非空行数与 `entries.len()` 之差——零核心改动，不为一个展示需求改 core 读取契约。

**Execution note:** `unused_async` 是本仓 clippy pedantic 下的常见绊脚点，注意命令签名。

**Patterns to follow:** `crates/gui/src/commands/undo.rs` 的纯函数 + 命令包装分离与其 tempfile 测试；`crates/gui/frontend/src/lib/ipc.ts:360` 的 `LargeFileReport` 显式披露截断的先例。

**Test scenarios:**
- 账本三条（clean/purge/orphans）→ 倒序返回，各字段与账本条目一致，`total_matched == 3`。
- 条数超过 `limit` → 只返回最新 `limit` 条，`total_matched` 仍为总数（**截断可被界面显式披露**，不静默）。
- Covers AE8. `probe_run` / `undo` 对一个较早的 `run_id`，账本中存在更晚的其他含落点条目 → 只作用于该条，更晚条目的落点原样保留（`select_entry(Some(..))` 的精确命中，模板见 `crates/gui/src/commands/undo.rs:136` 的 `undo_ignores_newer_unrelated_entry`）。
- `restorable` 为空的旧记录 → `restorable_total == 0`。
- 账本不存在 → 空列表、`total_matched == 0`，不报错。
- 账本含 1 行坏 JSON → 有效记录照常返回，`skipped_lines == 1`。
- 返回的摘要序列化后**不含** `deleted_paths` / `restorable` 键（锁死 KTD3，防将来有人图省事直接返回 `HistoryEntry`）。
- `list_from_ledger` **不做任何文件系统探测**：对一个 `restorable` 指向不存在落点的账本，它照样正常返回且不报错（锁死「探测不在列表期」，这是 KTD3 的性能契约）。
- `probe_run` 落点齐全 → 报告全 `Restored`（dry-run 语义：将会放回）。
- `probe_run` 落点已移走且原址有文件 → 报告 `AlreadyAtOriginal`（跨 tab 陈旧读取的后端支点）。
- `probe_run` 落点已清空且原址为空 → `SkippedTrashMissing`。
- `probe_run` **不改动文件系统**：调用前后落点与原址均原封不动（R9 的安全底座）。
- `probe_run` 对不存在的 `run_id` → 空摘要，不 panic。
- `probe_run` 返回体序列化后**不含**超过样例上限条数的路径（与「摘要不含 `deleted_paths`/`restorable`」同构，锁死 KTD3 的探测侧边界）。
- **同一 `original` 跨两个 run**（缓存目录被反复清理）：run A 与 run B 记录了同一原址、不同落点 → `probe_run` 能报出该 run 的哪些项也出现在更晚的条目里（供 R8c 的界面提示取数）。

**Verification:** `cargo test -p mc-gui history`；`cargo clippy -p mc-gui --all-targets` 干净。

---

### U4. 前端 IPC 类型与 mock 契约

**Goal:** 两条新命令的类型化包装与 e2e mock 支持就位（R1）。

**Requirements:** R1

**Dependencies:** U3

**Files:**
- `crates/gui/frontend/src/lib/ipc.ts`（`HistorySummary`/`HistoryListing` 类型 + `listHistory()` / `probeRun()` 包装）
- `crates/gui/frontend/e2e/support/tauri-mock.ts`（`CommandResultMap` 加两条）
- `crates/gui/frontend/e2e/support/fixtures.ts`（`restoreReport()` 补 `alreadyAtOriginal` 参数；新增 `historyListing()` 工厂；`defaultHandlers()` 补两条空默认值）
- `crates/gui/frontend/e2e/contract.test.ts`（`EXPECTED_COMMANDS` 加两条命令名）

**Approach:** 类型逐字对齐 Rust 的 serde 输出（snake_case，同本文件既有约定）。契约门禁的命令清单是**唯一真源**、条数由清单派生（`contract.test.ts:99-131`，它已经修过「硬编码条数与清单两处都要改」的旧坑），所以只需在 `EXPECTED_COMMANDS` 加名字。

**夹具三处必改**（不改会在 U5 才撞上，届时要回头补 U4）：

1. `restoreReport()`（`fixtures.ts:138-153`）目前把 `skipped` 硬编码成 `"skipped_target_occupied"`，造不出 `AlreadyAtOriginal`——而 AE3/AE5 正需要它。补一个 `alreadyAtOriginal?: string[]` 参数映射到 `"already_at_original"`。
2. 新增 `historyListing()` 摘要工厂，与既有 `scanResult()`/`cleanResponse()` 同构。
3. `defaultHandlers()`（`fixtures.ts:305`）补 `list_history` 与 `probe_run` 的空默认值。理由与既有 `undo: { result: emptyRestoreReport() }` 同源：mock 对未注册命令直接 `throw new Error("Unmocked command")`（`tauri-mock.ts:185`），历史面 `onMount` 即发 `list_history`，任何顺手切到该 tab 的既有 spec 都会炸。

它会静态校验命令名与参数三方一致——注册漏一条即红。但它只证明三方**一致**，不证明数据**正确**（本仓记录过的「漂移门禁验同步不验正确」），正确性由 U3 的单测与 U5 的 e2e 承担。

**Patterns to follow:** `crates/gui/frontend/src/lib/ipc.ts:109-151` 的 `RestoreStatus`/`RestoreReport` 类型与 `countRestore` 派生助手。

**Test scenarios:**
- `contract.test.ts` 通过（三方一致、无重复）。
- 类型检查：mock 里给 `list_history` 一个形状不符的 result 会被 `pnpm check` 报错（验证新命令确实接入了 `HandlerSpec` 的泛型映射，而非落到 `unknown`——本仓踩过 42 处 mock 形状错误类型检查一个都没报的坑）。

**Verification:** `pnpm check`、`pnpm test`。

---

### U5. 历史面只读列表（可独立交付）

**Goal:** 用户能看见历次清理的账本记录——倒序、字段如实、空态与坏行诚实（R1–R4 / R12）。

**Requirements:** R1, R2, R3, R4, R12

**Dependencies:** U4（类型与 mock）

**Files:**
- `crates/gui/frontend/src/routes/History.svelte`（新建：列表 + 相位机 + 刷新）
- `crates/gui/frontend/src/lib/relative-time.ts` + `.test.ts`（新建，见 A2）
- `crates/gui/frontend/src/App.svelte`（`Tab` 联合类型 `:14`、`TAB_LABELS` `:17-23`、`staticCommands` 加 `nav.history` `:35-43`、导航按钮 `:106-126`、`{#if}` 分支 `:137-147`）
- `crates/gui/frontend/e2e/history.spec.ts`（新建：列表侧 e2e）

**Approach:**
1. 复用 `crates/gui/frontend/src/lib/Shell.svelte` 三区外壳，与既有五个路由同构。相位机照 `Orphans.svelte` 的单阶段形状：`loading | ready | empty | error`。
2. **首屏渲染不阻塞于探测**（KTD3）。每行先呈现账本静态事实（时间/类型/释放量/项数/分类）与「`restorable_total == 0` → 无确定性落点记录」这一无需探测的判断；探测由 U5b 在绘制后异步补上。
3. 刷新：`onMount` 拉一次（切走再切回天然覆盖，因为 tab 销毁重建）+ 显式「刷新」按钮（R3）。列表头标注数据时刻与账本路径（CLI 已有此先例，`crates/cli/src/commands/history.rs:39`）。
4. **空态三分**（R2）：无账本文件 → 复用 CLI 文案「暂无清理记录…回收趋势会在此累计」；有记录但全部无 `restorable` → 列表正常显示，每条标注原因；有记录且可探测 → 正常。把前两者混为一谈是最常见的错。
5. 截断显式披露（R12）：条数超上限时告知总数。

**Execution note:** 交付后应能单独跑起来看到一个只读历史面——U5b 未落地时不出现任何撤销入口。这个中间态本身要可验收。

**Patterns to follow:** `crates/gui/frontend/src/routes/Orphans.svelte:1-60`（单阶段相位机、`Shell` 用法、`registerRouteCommands`）。注意 `App.svelte:145` 目前最后一个路由是裸 `{:else}`，加第六个要把它改成 `{:else if tab === "orphans"}` + 新的 `{:else}`。

**Test scenarios:**
- Covers AE1. 三条记录倒序渲染，字段正确。
- Covers AE6/R2. 空账本 → 空状态文案，无 error 横幅。
- Covers AE13/R2. 空状态与列表头声明覆盖范围（只记录命令行与桌面端清理，TUI 删除不写账本）——断言该声明出现，且不出现笼统的「清理后都会在此累计」这类会被 TUI 用户证伪的承诺。
- Covers AE7/R4. 坏行 → 其余记录正常，提示跳过行数。
- Covers R12. 列表合计 == 各行释放量之和；单行分类小计之和 == 该行释放量（**夹具数值本身必须自洽**——本仓踩过示意计数与夹具内容不符导致判据结构性失效）。
- Covers AE9/R12/KTD3. 截断：账本条数超过 limit → 界面**显式**告知只显示最新 N 条（断言告知文案出现且含总数，不只断言列表长度——只断言长度分不清「截断了并告知」与「截断了但没说」）。
- Covers R3. 进入路由只拉取一次、不轮询（断言 mock 的 `list_history` 调用次数）；点「刷新」后重拉；列表头显示数据时刻与账本路径。
- Covers A2. `relative-time.ts` 的分档边界与 `crates/cli/src/commands/history.rs:74-81` 的 `humanize_age` 逐档对齐（照 `history.rs:88` 的 `humanize_age_buckets` 用例表）——否则同一条记录 CLI 说「1 小时前」、GUI 说「59 分钟前」。
- 首屏渲染**不阻塞**于 `probe_run`（KTD3 的真正性能契约）：mock 让 `probe_run` 悬挂，断言列表静态字段已完整渲染。锁「不阻塞」而非「不发」——后者锁的是实现手段，会挡住可视行异步探测这个正确做法。
- 命令面板能导航到历史面。
- 导航栏含 6 个 tab（用 `toHaveCount` 而非逐个点名——既有 `command-palette.spec.ts:139-146` 只点名四个，Orphans 已经漏在断言外，别再加一个漏网的）。

**Verification:** `pnpm test`（含 `relative-time.test.ts` 的分档对齐）；`pnpm e2e`；`pnpm check`；960×680 视口下 6 个 tab 不拥挤（`crates/gui/tauri.conf.json:16-17` 是默认窗口尺寸）。

---

### U5b. 展开探测与逐行撤销

**Goal:** 用户能对任意一条仍可放回的记录一键撤销，且每条状态表述都物理可证（R5–R11 / R8b）。

**Requirements:** R5, R6, R7, R8, R8b, R8c, R9, R10, R11

**Dependencies:** U2（探测能报 `AlreadyAtOriginal`）、U5（列表已在）

**Files:**
- `crates/gui/frontend/src/lib/HistoryRow.svelte`（新建：单行折叠/展开 + per-run 探测与撤销状态）
- `crates/gui/frontend/src/routes/History.svelte`（接线展开与撤销回调）
- `crates/gui/frontend/e2e/history.spec.ts`（扩展：撤销侧 e2e，含跨 tab 陈旧读取护栏）

**Approach:**
1. 首屏绘制后对**当前可视行**异步并发探测（带并发上限，滚动补探）；展开某行可强制重探。按探测结果落三档（HTD 第二张图）：
   - 有 `Restored` → 「撤销这次清理（可放回 N 项）」
   - 无 `Restored`、有 `AlreadyAtOriginal` → 「已放回原处」
   - 无 `Restored`、无 `AlreadyAtOriginal` → 「废纸篓中已无这些项，无法自动放回」
2. 每行独立持有 in-flight/结果状态（N 行 = N 份，不能复用 `CleanReceipt` 的单例形状）。同一行内沿用既有的「有实际放回才缓存、空报告不缓存允许重试」语义。
3. 撤销结果渲染复用 `countRestore` 派生计数，跳过与失败视觉分列——照 `CleanReceipt.svelte:39-47` 的既有分列先例。
4. `restorable_total == 0` 的行不提供撤销、不发探测；措辞按 R6 不承诺废纸篓里一定还在。
5. 无障碍：撤销结果区 `role="status" aria-live="polite"`，照 `CleanReceipt` 先例。

**Execution note:** 文案是安全承载的，先写断言再写实现。本仓记录过「关键词存在测试漏极性」——只断言出现「废纸篓」三个字挡不住一句反转的话。每条关键文案要同时断言：该出现的词、**不该出现的反义表述**、以及极性锚点。

**Patterns to follow:** `crates/gui/frontend/src/lib/CleanReceipt.svelte`（RestoreReport 三态渲染与分列）；`crates/gui/frontend/src/routes/Clean.svelte:212-227`（有实际放回才缓存的语义，按行复刻）。

**Test scenarios:**
- Covers AE2. 展开 → 探测报可放回 → 点撤销 → 调 `undo` 带正确 `run_id` → 转已撤销态显示放回项数。
- Covers AE3/R10/KTD4. 探测报 `AlreadyAtOriginal` → 显示「已放回原处」，**不出现**「可撤销」。
- Covers AE10/R10. 探测报 `SkippedTrashMissing`（缓存重建：原址有同名文件但 inode 不符）→ **不得出现**「已放回」任何表述；显示为已无法自动放回。这条锁死 KTD2 否掉的那个错法在 UI 层不复活。
- Covers AE4/R6. `restorable_total == 0` → 无撤销按钮、无需探测、显示无落点记录；废纸篓入口措辞不承诺文件一定还在。
- Covers AE5/KTD4（**跨 tab 陈旧读取回归护栏**）。在 Clean 回执撤销 → 切到历史面 → 展开该行 → 断言显示「已放回原处」而非「可撤销」。
- Covers AE8. 撤销一条较早的 run，账本中存在更晚的其他 run → 只放回该条的项（断言 `undo` 收到的 `run_id`）。
- Covers R7. 混合结果（放回 N / 跳过 M / 失败 K）→ 三类计数如实、跳过与失败分列、失败原因可见。
- Covers R8. 同一行连点撤销 → 只发一次 `undo`，第二次复用已有放回结果。
- Covers R8b. 一行撤销进行中/完成后，其余行的探测与撤销状态不受影响。
- Covers R11. 界面任何位置不出现暗示永久删除可撤销的表述。
- Covers AE11/R8c（**同址跨 run 陷阱**）。同一原址出现在更晚的 run 里 → 展开较早那行时出现后果提示并标出更晚 run 的时间。这条防的是「撤销 A 反而永久堵死 B」被当成正常行为。
- Covers AE12/R7（**探测—撤销落差对账**）。mock 让 `probe_run` 报可放回 N、`undo` 返回全 `skipped_trash_missing` → 断言落差提示出现且触发重探，而不是只显示「放回 0 项」。

**Verification:** `pnpm e2e`（新增撤销侧用例 + 既有套件不回归）；`pnpm check`。

---

### U6. 护栏手工攻击与文档同步

**Goal:** 同步领域词汇，并汇总各单元的护栏攻击记录。

**说明**：七条攻击本身**下沉到各自所属单元**执行（见下表的单元标注）——它们是那些单元 Verification 的一部分，不该攒到最后一次性做。本单元只负责两件独立可交付的事：`CONCEPTS.md` 词条，以及把攻击记录汇总进 PR 描述。

**Requirements:** R9, R10, R12

**Dependencies:** U1–U5b（汇总性质）

**Files:**
- `CONCEPTS.md`（补「清理账本」与「确定性放回」词条——今天两者都不在词汇表里，已核实）
- 各测试文件（攻击后复原）

**Approach:** 攻击清单如下，**每条在其所属单元落地时就地执行**（施加攻击 → 确认变红 → 复原），本单元只汇总记录：

1. **（U2）** 把 inode 比对削弱成只判存在性 → AE10 的缓存重建用例（core 与 UI 两层）必须红。**这条是 KTD2 的核心防线**：它防的正是「让用户以为数据还在、实则不可恢复」这个方向的谎。
2. **（U2）** 让前端 `countRestore` 恢复 `else` 兜底 → 「新增未知状态不静默归入 skipped」必须红。攻击 1 只压生产端，消费面要单独压。
3. **（U5b）** 让探测恒返回「可撤销」→ 跨 tab 陈旧读取用例（AE5）必须红。**这条最重要**：它是 KTD4 全部论证的支点，若攻击后仍绿，说明整个「靠观测而非同步状态」的选择没有护栏。
4. **（U5）** 让 `list_history` 返回空数组 → 确认失败的是列表用例而非空状态用例（否则说明空状态用例是那个恰好在过的）。
5. **（U5）** 破坏账本→UI 的合计恒等（改一个分类小计）→ R12 的对账断言必须红。
6. **（U5）** 让首屏渲染阻塞在探测上 → 「首屏不阻塞于 `probe_run`」必须红（KTD3 的性能契约）。
7. **（U3）** 让 `probe_run` 原样返回 `RestoreReport` → 「返回体不含超过样例上限的路径」必须红（KTD3 的探测侧边界）。

「攻击后仍绿」有三种诊断（判据恒真该删、施压错过被测窗口该修驱动、判据只覆盖一个方向该拓宽），别默认第一种就删掉一条其实有用的护栏。

**Execution note:** 本单元不产出新功能代码。攻击在各单元就地做完，这里只汇总进 PR 描述。

**Test scenarios:** 见上七条，每条都要在其所属单元观察到红→复原→绿。

**Verification:** 七条攻击全部观察到预期变红并记录在案；`CONCEPTS.md` 新词条与代码事实一致。

---

## Verification Contract

| 门禁 | 命令 | 适用单元 |
| --- | --- | --- |
| core 单测 | `cargo test -p mc-core` | U1, U2 |
| GUI 后端单测 | `cargo test -p mc-gui` | U1, U3 |
| 前端 e2e 撤销侧 | `pnpm e2e` | U5, U5b |
| 全仓单测 | `cargo test` | 全部 |
| Clippy（pedantic 全开） | `cargo clippy --all-targets` | U1, U2, U3 |
| 前端类型检查 | `pnpm check`（在 `crates/gui/frontend`） | U2, U4, U5 |
| 前端单测 | `pnpm test` | U2, U4, U5 |
| IPC 契约门禁 | `pnpm test`（含 `e2e/contract.test.ts`） | U3, U4 |
| e2e | `pnpm e2e` | U2, U5 |
| 护栏变异验证 | 手工攻击七条，逐条在所属单元观察变红 | U2, U3, U5, U5b（U6 汇总） |

GUI e2e 在沙箱里 Playwright 自启 vite 会超时——手动起 dev 后用 `PW_NO_WEBSERVER=1` 复用。这是本机绕行，**不要写进交付配置**。

## Definition of Done

- R1–R12（含 R8b、R8c）各有至少一条测试覆盖；AE1–AE13 各有对应用例。
- 七条护栏攻击全部在其所属单元观察到预期变红，且未把任何一条判据误诊为恒真而删除。
- 历史面每一条状态表述都物理可证：观测到什么说什么，不作「已撤销」这类因果断言（KTD2/R10）。
- `AlreadyAtOriginal` 的新增未被任何消费方静默吞掉：前端 `countRestore` 显式分支、`CleanReceipt` 分列过滤、CLI 渲染各补一支，有测试锁死。
- 首屏渲染不阻塞于探测，且 `probe_run` 的返回体不含超过样例上限的路径——两条都有测试锁死（KTD3 的两侧边界）。
- `list_history` 的返回体不含路径清单，有序列化断言锁死；截断被显式披露。
- 跨 tab 陈旧读取有 e2e 回归护栏（AE5），且经手工攻击验证。
- 孤儿清理在 `maccleaner history` 中显示为 `orphans`（U1 修的既有缺陷）。
- CLI 对已放回项的文案不再说「废纸篓中已无此项」（U2 修的既有误导）。
- TUI 的排除是显式的：无任何文档或帮助文案暗示 TUI 有历史功能。
- `CONCEPTS.md` 补齐「清理账本」「确定性放回」词条。
- 探索期试验代码已清除，diff 中无废弃路径。
- 若 GUI 外观有变（新增第六个 tab 必然改变门面），README 截图属人工重跑范围（`*.shots.ts` 不进 CI），在 PR 里点明。

## System-Wide Impact

- **`RestoreStatus` 加变体波及三个消费面**：CLI 渲染、前端联合类型、`CleanReceipt` 的分列过滤。`countRestore` 的 `else` 兜底是静默吞噬点，必须显式堵上（U2）。`RestoreStatus` **不进账本**（账本只存 `RestoreEntry`），故无持久化格式影响。
- **`HistoryCommand` 加 `Orphans` 变体是持久化格式变更，但方向安全**：新写的行含 `"orphans"`，旧版本二进制读到会当作坏行跳过（`history.rs:243` 的容错）——即降级为少显示一条，不是崩溃或误恢复。反向（新读旧）完全兼容。
- **账本读者从两个变成三个**：CLI `history`/`undo`、GUI 回执撤销、GUI 历史面。三者共用 `select_entry(Some(run_id))` 的精确命中语义，不引入第二套。
- **安全模型不变**：仍恒走 `DeleteMode::Trash`，restore 的护栏（不覆盖、inode 校验、逐项降级、跨卷不复制）原样继承。本轮只增加**观测**，不改变任何放回行为。

---

## Risks & Dependencies

- **风险1：`AlreadyAtOriginal` 被某个消费面静默吞掉。** 前端 `countRestore` 的 `else` 分支就是这样一个洞。**缓解**：U2 显式堵上，并由「`countRestore` 对四种状态显式分支、新增未知状态时不静默归入 skipped」这条用例承担。U6 第 6 条攻击只验证生产端观测，覆盖不到消费面——别把两者混为一谈。
- **风险2：真实账本规模未知。** 开发机无账本（已核实），单条路径数只能估算不能实测。**缓解**：KTD3 的投影 + 上限把最坏情况挡在 IPC 边界外；A6 记录了取保守值的理由。实现时若能造出真实账本，值得实测一次再定 limit。
- **风险3：GUI e2e 在沙箱里 webServer 超时（已知）。缓解**：手动起 dev + `PW_NO_WEBSERVER=1` 复用。不把沙箱限制写进交付配置。
- **风险4：第六个 tab 在 960×680 下挤。缓解**：U5 的验证项显式包含该视口；本仓踩过「错误视口掩盖布局问题」。
- **依赖链**：U1 ∥ U2 → U3 → U4 → U5 → U5b → U6。U3 依赖 U2（探测要能报新状态）；U1 与 U3 只在测试夹具上耦合（`orphans` 那条），非实现依赖，故 U1/U2 可并行起步。U5 交付后即可独立验收一个只读历史面，U5b 在其上叠加探测与撤销。

---

## Sources / Research

- `docs/plans/2026-07-17-025-feat-gui-one-click-undo-plan.md` — 本轮的直接上游。其 Scope Boundaries 明列的两条 Deferred 就是本计划。**注意两处已过时**：账本路径写作 `~/.local/state/mc/history.jsonl`，实际是 `~/.local/state/maccleaner/history.jsonl`（`crates/core/src/history.rs:152`）；其「uninstall/analyze/orphans 不写账本」的表述对 orphans 已不成立（`orphans.rs:85`，plan 028 之后）。别照抄。
- `crates/core/src/restore.rs:99-135` — `restore_one` 的判定顺序。KTD2 的全部论证来自逐行推演这段：判别信号（原址状态）存在，但被落点缺失分支的短路 return 丢弃。`restore_is_idempotent_second_run_all_trash_missing`（`:243-257`）钉死了当前行为，U2 要改的正是它。
- `crates/core/src/history.rs:157-173` — `select_entry` 的两种语义。`None` 取「全局最近含落点条目」是 CLI 专用默认，GUI **任何**入口都必须传 `Some(run_id)`，否则会被并发的终端清理劫持。
- `crates/cli/src/commands/undo.rs:88` — CLI 今天对已放回项打印「跳过（废纸篓中已无此项）」，U2 要修的既有误导文案。
- `crates/gui/frontend/src/lib/ipc.ts:136-151` — `countRestore` 的 `else` 兜底会把未知状态默默归入 skipped，加 `AlreadyAtOriginal` 时必须一并堵上。
- `crates/gui/frontend/src/routes/Clean.svelte:203-227` — 现行撤销缓存与它的成因注释。KTD4 论证为什么**不**把它上提，以及为什么它本身要保留。
- `crates/gui/frontend/e2e/contract.test.ts:99-131` — 命令清单是唯一真源、条数由清单派生（它已修过「两处都要改」的旧坑）。
- `docs/solutions/design-patterns/assertion-and-artifact-decoupled-green-lies.md` — 「它能不能绿着骗我」判据、护栏写完必须亲手攻击、「攻击后仍绿」的三种诊断、夹具内部算术关系必须自洽（R12 与 U6 的来源）。
- `docs/solutions/design-patterns/drift-gate-checks-consistency-not-correctness.md` — `contract.test.ts` 属这一类：验三方同步，不验数据正确。
- `docs/solutions/tooling-decisions/edr-syscall-tax-distorts-cpu-measurement.md` — 本机 EDR 给文件 syscall 加税，是 KTD3 把探测改成按需的直接依据。
- `docs/solutions/design-patterns/render-layer-sort-permutation-indices.md`、`state-transition-silently-swaps-coordinate-system.md` — KTD6 排除 TUI 的第二条理由（新列表 = 新坐标系）。
- `docs/solutions/design-patterns/progressive-disclosure-changes-the-question.md` — 折叠层答「值不值」、展开层答「它到底是什么」。历史行的两层设计依据，也正好与 KTD3 的按需探测同构。
- `crates/gui/frontend/src/lib/ipc.ts:360` 的 `LargeFileReport` — 「杜绝静默截断」的既有先例，KTD3 的 `total_matched` 照它。
- `crates/cli/src/commands/history.rs:34-81` — 空态文案、行格式与 `humanize_age` 分档，A2 的 TS 实现要与它对齐。
- `crates/gui/tauri.conf.json:16-17` — 默认窗口 960×680，第六个 tab 的布局风险要在这个视口下验。
