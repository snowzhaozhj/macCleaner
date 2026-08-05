---
title: "护栏绿着骗我，因为压力晚到了一帧——驱动器的每次往返都在推进时间"
date: 2026-08-05
category: design-patterns
module: gui-frontend
problem_type: design_pattern
component: testing_framework
severity: high
applies_when:
  - "被测行为只存在于一个瞬态窗口（跨帧提交前、防抖/节流窗口内、锁释放前、事务提交前）"
  - "测试用多次远程控制往返（page.evaluate / WebDriver 命令 / RPC / HTTP 请求）分步施加压力"
  - "实现里用 requestAnimationFrame、setTimeout、微任务队列做批量提交或节流"
  - "做了变异验证但撤销实现后测试仍绿，正准备据此判定护栏多余"
tags:
  - verification-gap
  - transient-window
  - test-driver-round-trip
  - playwright
  - request-animation-frame
  - mutation-testing
  - attack-your-own-guard
---

# 护栏绿着骗我，因为压力晚到了一帧

## Context

GUI 的磁盘分析（Analyze）在建树期是流式的：后端经 Tauri channel 连续推 `EntryBatch`，前端不逐批提交到树上——那样每批都触发一次 Svelte 重渲染。实现是把批次先塞进 `pendingBatches`，再用 `requestAnimationFrame` 节流成每帧一次提交（`crates/gui/frontend/src/routes/Analyze.svelte:296` 的 `scheduleCommit`，配 `:281` 的 `commitPending`）。

这个设计造出一个**瞬态窗口**：一批 entry 已经从后端送达、已经进了 `pendingBatches`，但**还没等到下一帧**。窗口宽度是一帧。

代码评审（评审 #4）指出取消路径在这个窗口里丢数据：取消分支原先无条件 `stopPendingCommits()`，而那个函数会清空 `pendingBatches`（`Analyze.svelte:263`），于是窗口内的批次被直接扔掉。后果不是"少几行"——后端**确实交付过**那些 entry，丢掉它们会让 partial 树比实际扫描进度更残缺，用户在那些行上打的标记也一并消失。修法是在收尾前先并入，调用 `flushPendingNow(id)`（`Analyze.svelte:366`，实现在 `:267`，它绕过 rAF 直接 `integrateBatch` 并顺手 `cancelAnimationFrame`）。自然完成分支则仍旧直接丢弃——那里权威树即将整体替换增量树，未提交批次没有保留价值。

修完写回归测试。测试绿了。**但它是假的。**

## Guidance

### 判据：我施加压力的那一刻，被测窗口还开着吗？

这条回归要制造的局面是"尾批已送达、rAF 尚未跑、此时取消"。测试原本分两步驱动：

```ts
// 修复前（已不在树上，据 PR #70 的提交记录复原）
await releaseGate(page, "tail");      // 第 1 次 page.evaluate：投递尾批事件
await releaseDeferred(page, "run1");  // 第 2 次 page.evaluate：让 analyze 以「已取消」resolve
```

两行都对：投递的事件对、resolve 的形状对、后面断言的两行也对。错的是**这两个动作之间隔了一次 CDP 往返**。`page.evaluate` 要把脚本送进浏览器、等它执行完、再把结果送回 Node 侧；这期间浏览器照常渲染，那个挂起的 rAF 回调**必然已经跑完**。等第二次 evaluate 抵达时 `pendingBatches` 早就空了，取消分支里加不加 `flushPendingNow` 完全无差别。

证据不是推理，是变异验证的结果：**撤销 `Analyze.svelte:366` 那行实现，测试依旧通过**。护栏在场，但压力从未落到它守的地方。

### 补救：把构成压力的多个动作压进同一个不可被调度打断的批次

新增一条驱动原语 `releaseGateThenDeferred`（`crates/gui/frontend/e2e/support/tauri-mock.ts:272`），把"投递事件"与"resolve promise"塞进**同一次 evaluate**。关键不在它做了什么新鲜事——它的两半分别就是 `releaseGate`（同文件 `:314`）与 `releaseDeferred`（`:252`）的函数体——而在于**两半之间没有让出点**。事件投递是同步的 `onmessage(evt)` 调用，resolve 只是标记 promise 已决；rAF 回调最早也要等本次 evaluate 的整个同步块跑完、渲染帧到来才可能执行。窗口被摁着打开，护栏才被压迫到。

调用现场只改一行（`crates/gui/frontend/e2e/analyze.spec.ts:1383`）。改完再做一次变异验证：撤销 `flushPendingNow(id)`，测试**变红**。这次它守的是它声称守的东西。

### 反向纪律：变异后仍绿，有三种诊断，处置各不相同

"看起来对但没生效"是这类缺陷的定义。读代码发现不了它——上面那两行分步驱动怎么读都合理，它的错误不在代码文本里，在**代码与被测时序的关系**里。唯一可靠的检测手段是撤销被守护的实现、确认测试变红。

但**变异后仍绿并不唯一地意味着"护栏多余"**，这是本篇相对 [[assertion-and-artifact-decoupled-green-lies]] 补上的那一层：

| 诊断 | 现象 | 处置 |
| --- | --- | --- |
| 护栏本身是假的 | 断言在任何实现下都成立（如 PNG 体积下界：坏图与好图同为 50 KB） | 删掉它，别留假安全感 |
| 护栏是真的，但压力没进窗口 | 断言正确、被测行为正确，驱动器分步施压跨过了瞬态窗口 | 改驱动，把动作折叠进一次往返 |
| 护栏只覆盖一半失效模式 | 变异制造的偏差恰好落在判据不查的那个方向（如对账只查"前端超过后端"，人为丢批不会红） | 补齐判据的另一方向，或对齐两侧定义域（见 [[reconciliation-needs-a-shared-domain-not-a-tighter-comparison]]） |

三者的处置**互不相同**——先判错会把一道有效护栏当假护栏删掉，或者在判据本身有洞时白改驱动。区分方法是问："被测行为活在一个瞬态窗口里吗？如果活，我的施压动作之间有没有让出点？如果不活，我的变异制造的偏差方向，判据查不查？"

同一轮工作里还有一条相关的变异结论值得记：`analyze.spec.ts:1298` 附近的注释记录了变异验证的**粒度**——`runId` 令牌在两处构成纵深防御，只破坏一处仍绿，两处都破坏才红，所以那条测试压迫的是这对守卫的合集，不是单独任一处。变异不红时，"守卫是冗余的"和"我只破坏了纵深中的一层"同样需要分辨。

配套一点：驱动原语在目标不存在时必须**显式抛错**，不能静默 no-op（理由见 `tauri-mock.ts:311` 的注释："静默 no-op 会让测试靠时序侥幸通过"——那正是同族缺陷）。这类"护栏之护栏"本身也要被测试：`analyze.spec.ts:1308` 覆盖 `releaseGate` 的门名校验，`:1314` 覆盖 `releaseGateThenDeferred` 的门名与 deferred 两道校验（后者是本次沉淀时补的，两道各自变异均确认变红）。

## Why This Matters

不遵守的后果是**得到一道注释详尽、命名准确、永远为真的测试**。它比没有测试更坏：下一个人改动 `Analyze.svelte` 的取消分支时，会看到一条名叫"取消时已送达但未跨帧提交的批次仍并入 partial 树"的用例绿着，于是相信这条路径受保护。真实后果是用户取消一次大目录分析，屏幕上的树无缘无故比刚才少一截，连同他刚勾上的几行标记。

**它与 [[assertion-and-artifact-decoupled-green-lies]] 那一族不是一回事，别混着治。** 那篇讲的是**判据与产物解耦**：机制断言的是 DOM 状态、交付的是像素，两者可以在时间上分离（View Transition 把旧帧作为伪元素覆盖层压在新 DOM 之上），于是任何基于 DOM 的等待都会**正确地**立即满足而屏幕上仍是旧图。那一族的病根在**断言对象选错了**，补救是换判据。

本条相反：**断言对象是对的**。`toBeVisible()` 查的就是那两行 checkbox，正是被守护行为的直接可观测后果，换任何判据都不会更好。错的是**施压时刻**——压力到达时被测窗口已经关上，所以无论断言多准确，它断言的都是一个没被扰动过的系统。补救不在断言侧，在**驱动侧**。

两者都是"绿着骗我"，诊断路径却相反。判据—产物解耦要问"我断言的东西等于我交付的东西吗"（对象轴）；本条要问"我施加压力的那一刻，被测窗口还开着吗"（时间轴）。拿前一族的解法（加强等待条件、换正向判据）来治本条，只会让假绿更精致。

## When to Apply

**被测行为只存在于瞬态窗口时**——常见形态：

- **跨帧提交前**：`requestAnimationFrame` / `setTimeout(0)` 节流的批量提交，窗口宽度一帧（本例）。
- **防抖 / 节流窗口内**：搜索框 debounce 期间的输入合并、resize 期间的重算抑制。
- **锁释放前 / 事务提交前**：并发写入的可见性窗口、事务内的中间状态。
- **事件循环让出前**：`await` 之间的同步块、微任务队列耗尽之前。
- **重试退避窗口内**：第 N 次失败到第 N+1 次发起之间的状态。

**而测试驱动器的每次控制往返本身就在推进时间或让出调度**——有这个性质的驱动器很常见：Playwright 的 `page.evaluate` 与每个 locator 动作（CDP 往返）、WebDriver 的每条命令（HTTP 往返到 driver）、跨进程 RPC 的每次调用、集成测试里的每次 HTTP 请求，以及任何 `await` 分隔的异步测试步骤——即使全在同进程内，`await` 也让出了微任务队列。

两个条件同时成立，"分步驱动"就会**静默跳过**被测窗口。此时把构成压力的多个动作压进一次往返（一个 `evaluate`、一个批处理命令、一个同步块），并做变异验证。

**不适用的情形也要认清**：不是每处分步驱动都有问题。`analyze.spec.ts:1242` 至今仍是 `releaseGate(page, "done")` 后接 `releaseDeferred(page, "run1")` 两次往返，那条测试是**对的**——它验的是"finalize 后导航停留在当前层、权威树确已替换增量树"，被测行为在 promise resolve **之后**才发生，不依赖任何瞬态窗口。判据不是"分步驱动 = 坏"，而是"被测行为是否活在窗口里"。

## Examples

本仓真实前后对比，均在分支 `feat/gui-analyze-live-streaming`（**PR #70，截至撰写时尚未合并**）：

| | 修复前 | 修复后 |
| --- | --- | --- |
| 驱动 | `releaseGate("tail")` + `releaseDeferred("run1")`，两次 `page.evaluate` | `releaseGateThenDeferred("tail", "run1")`，一次 `page.evaluate` |
| 施压时刻 | 尾批投递后已过若干帧，rAF 提交完毕，`pendingBatches` 已空 | 事件投递与 promise resolve 之间无让出点，窗口保持打开 |
| 断言 | 两行 checkbox 都可见（未变） | 同左 |
| 变异验证（撤销 `Analyze.svelte:366`） | **仍然绿** | **变红** |

测试夹具的事件序列（`analyze.spec.ts:1366` 起）值得一并记：`entryBatch(first.bin)` → `Progress` → `gate("tail")` → `entryBatch(tail.bin)`，配 `deferred: "run1"` 与取消形状的返回值。门（`gate`）把事件流劈成两段——门之前的部分在 invoke 返回前同步投完，门之后的部分挂在门上等测试放行。没有门就不存在"中间态"，整条流会在 invoke 返回前跑完，这类窗口连制造都制造不出来。**门提供了"停住"的能力，同批驱动提供了"精确复现窗口关闭前那一刻"的能力，两者缺一不可。**

同一轮工作里另有两次同族假绿，成因各不相同，一并记以示这不是孤例（据本次会话的历史检索）：

1. **`runId` 令牌测试压不到自己声称的守卫**：连做三轮变异全部仍绿。探针揭穿——第二轮 resolve 后 `live` 已置 `null`，迟到批次在该路径上根本不需要 `runId` 拦。改为在 analyzing 期推迟到批次（此时 `live` 非 null）后才真正压到。
2. **"绿是因为压根没东西可看"**：归因标签跨轮次残留的首版测试通过了，探针一打发现第二轮渲染行数为 0——"看不到旧标签"是因为没有任何行。这条属判据—产物族（缺席条件做唯一判据），与本条同一轮出现、成因不同，正说明两族要分开检查。

## Related

- [[assertion-and-artifact-decoupled-green-lies]] —— **必读对照**。同为"绿着骗我"，但那篇的病根是**断言对象与交付产物解耦**（断言 DOM、交付像素），补救在判据侧；本篇的断言对象是对的，病根在**施压时机错过被测窗口**，补救在驱动侧。那篇立下的"护栏写完必须亲手攻击"是本轮发现问题的手段，本篇补的是攻击不报警时的第二种诊断。
- [[drift-gate-checks-consistency-not-correctness]] —— 同族另一种恒真：那边检查的**形状**本身是同义反复（拿生成器的产出检验生成器），本篇是检查形状正确但**施压时机**永远落在窗口之外。
- [[reconciliation-needs-a-shared-domain-not-a-tighter-comparison]] —— 第四种：判据的**前提**不成立（两侧根本不覆盖同一批事件）。四篇共用同一句自检"这个机制能不能绿着骗我"，病灶各落一处：问题、时机、对象、前提。
- [[sorted-is-a-point-in-time-property]] —— 该篇判断 #4 立下"改坏被测行为确认会红"的变异验证纪律；本篇是它的失效模式——变异后仍绿未必说明护栏多余。
- [[engine-cancellation-contract-masked-by-old-consumer]] —— 取消路径的另一处"被掩盖"：那边是旧消费方恰好不看返回值掩盖了引擎契约缺口，这边是测试驱动器恰好跨了帧掩盖了取消收尾护栏失效。
- **源码**：`crates/gui/frontend/e2e/support/tauri-mock.ts`（`releaseGateThenDeferred:272`、`releaseGate:314`、`releaseDeferred:252`）、`crates/gui/frontend/e2e/analyze.spec.ts:1358`（被治好的那条测试）、`crates/gui/frontend/src/routes/Analyze.svelte`（`flushPendingNow:267`、`scheduleCommit:296`、取消分支 `:360`）。
