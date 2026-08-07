---
module: gui
tags: [race-condition, svelte-runes, generation-counter, in-flight-guard, stale-write, probe]
problem_type: logic_error
severity: high
---

# in-flight 守卫挡住了必须重来的那次

## 症状

历史面某行：展开（触发探测）→ 立刻点「撤销这次清理」→ 撤销成功、文件已回到原处，
但那一行随后又显示成「可放回 5 项」，撤销按钮重新出现。界面用撤销**之前**的结论
描述撤销**之后**的世界，用户可能再点一次去 restore 已经放回的文件。

## 根因

```ts
async function runProbe(force = false) {
  if (probing) return;              // ← 这一行
  if (probe !== null && !force) return;
  probing = true;
  try { reprobed = await probeRun(entry.run_id); }
  finally { probing = false; }
}
```

事件序列：

1. 展开 → `runProbe(true)` 发出探测 A，`probing = true`
2. 首屏批量探测早已报「可放回 5」，所以撤销按钮此刻就是可点的（不必等 A 回来）
3. 用户点撤销 → `undo()` 成功 → `runProbe(true)` 想重探
4. **但 A 还在飞，`if (probing) return` 让重探直接返回**
5. A 返回，写入 `reprobed = {restored: 5}` —— 撤销前的快照，盖住了撤销后的事实

`if (probing) return` 的本意是「别重复发同一个请求」。它对**幂等的补探**是对的，
对**强制重探**恰好相反：强制重探的语义是「世界变了，之前那次的答案已经作废」，
而这个守卫让作废的那次赢了。

## 修法：代次，而不是互斥

```ts
let probeGen = 0;   // 刻意不是 $state：只用于识别过期响应，不参与渲染

async function runProbe(force = false) {
  if (probe !== null && !force) return;
  if (probing && !force) return;        // 幂等补探仍互斥；强制重探不被挡
  probeGen += 1;
  const gen = probeGen;
  probing = true;
  try {
    const result = await probeRun(entry.run_id);
    if (gen !== probeGen) return;       // 更晚的探测已发出，本次结果作废
    reprobed = result;
  } catch (e) {
    if (gen !== probeGen) return;
    probeError = String(e);
  } finally {
    if (gen === probeGen) probing = false;  // 旧代不得把在飞的新探测标成已结束
  }
}
```

三个细节都是必需的：成功路径丢弃过期结果、错误路径同样丢弃（否则一次陈旧的失败会
盖掉新探测的成功）、`finally` 里判代次（否则旧代的 `finally` 把 `probing` 置 false，
界面以为探测结束了而新的那次还在飞）。

同一形态在父组件也有一份：刷新列表时上一份快照的 `probeRuns` 可能还在飞，晚于新列表
返回就会把旧时刻的可放回结论写到新快照上。同样用 `loadGen` 隔离。

## 预防

**问「这两次请求哪一次应该赢」，而不是「要不要允许并发」。** in-flight 互斥回答的是
后者，而它隐含假设了「先到的那次就是对的」。当后一次请求是因为**世界已经改变**才发出的
（删除后重查、保存后重载、撤销后重探），这个假设是错的——必须让最后发出的那次赢。

**副作用之后的重查一律用代次。** 判据：这次请求是不是因为「我刚改变了它要观测的东西」
才发的？是 → 它不能被在途请求挡掉，且它必须能作废在途请求的结果。

**代次变量刻意不做成响应式状态。** 它只用于识别过期响应、不参与任何渲染，做成 `$state`
只会让读它的 `$derived` / `$effect` 无谓重算——本仓已因反应式读写同一状态踩过自触发环
（那次是 `$effect` 里读了 `runProbe` 会写的 `probing`，一行被探测 5 次）。

**测这条护栏必须让请求真的悬停在途。** e2e 里用 deferred 把探测 A 停在中途，撤销之后
再放行它，断言那份陈旧结果没有盖掉新事实。若测试里 A 早就返回了，这个窗口根本没被压到
（同 [[driver-round-trips-skip-the-window-under-test]]）。同理，「连点只发一次 IPC」
这类护栏必须在第一次请求**仍在飞**时点第二下——等它完成后按钮已消失，那时点不动什么
都证明不了，护栏就压在了「按钮消失了」这个没有 bug 会去碰的地方。

## 发现途径

Codex 侧独立跨模型对抗性评审。相关既有学习：
[[per-component-guards-miss-cross-surface-races]]（守卫的作用域要匹配共享状态的作用域）、
[[assertion-and-artifact-decoupled-green-lies]]（护栏压在没有 bug 会去碰的地方）。
