---
title: "状态转换点会静默换掉坐标系——用户的注意力不会跟着状态机跳"
date: 2026-07-28
category: design-patterns
module: mc-tui
problem_type: design_pattern
component: rails_view
severity: high
applies_when:
  - "后台完成某项工作后自动切换状态，并在切换时重置导航/选中/滚动位置"
  - "同一按键在切换前后作用于不同的坐标系或不同的数据范围"
  - "异步完成事件与用户按键竞争同一份位置状态"
  - "把某个坐标系失效的补偿只做在一条触发路径上（如「删除后」），而该失效有多条到达路径"
tags:
  - tui
  - state-transition
  - coordinate-system
  - async-completion-race
  - navigation-reset
  - disclosure
  - fail-closed
---

# 状态转换点会静默换掉坐标系

> 注：`component: rails_view` 沿用姊妹文档的取值——本模式的实际载体是 `mc-tui` 的渲染/导航层，与 Rails 无关。

## Context

[[render-layer-sort-permutation-indices]] 与 [[sorted-is-a-point-in-time-property]] 讲的是**同一时刻**两套坐标系之间怎么翻译。这一篇讲的是它们没覆盖的另一维：**坐标系本身会在某个时刻被整体换掉**，而换掉它的既不是用户、也不在用户视线里。

`mc-tui` 的 Analyze 有两个分析态：`AnalyzingLive`（建树中，可导航）与 `Analyzing`（稳定态）。扫描自然结束时，后台 finalize 重排了 `children`，discovery-order 索引全部失效，故 `finish_sorting` 把导航重置为根：

```rust
// finalize() 重排了 children，实时态的 discovery-order 索引已失效，故导航重置为根。
app.state = AppState::Analyzing {
    tree_root: Arc::new(sorted_tree),
    nav_path: Vec::new(),
    cursor: 0,
    cursor_stack: Vec::new(),
};
```

这个重置是**正确的**——沿用失效索引才是真 bug。问题在于它**没有任何用户可见的信号**。

## 真机撞到的形态

给大文件清单加了「`Enter` 跳到所在层」之后，真机验证时撞到这条序列：

1. 扫描期按 `F` 打开清单、`Enter` 跳到 6 层深的 `claudevm.bundle`，光标钉在 `rootfs.img` 上
2. 按 `G`（想跳到末行）——**恰在这一刻扫描结束**，finalize 把导航重置到根层
3. `G` 于是作用在**根层**，落到根层末行
4. 随后一下 `Space`，标记到的是 `~/Library`——**整个 206.56 GB 目录**

用户的眼睛还在第 6 层，按键已经在根层了。屏幕当然刷新了，但人的注意力不会跟着状态机跳——尤其在一个「刚刚才主动跳进来、正准备操作」的位置上。

## 为什么安全网兜住了

真机上没有造成误删，因为 `~/Library` 未命中任何清理规则 →
[[analyze-unknown-path-deletion-fail-closed]] 把它归为 `Risky` → 强制 type-to-confirm（输入
`delete`，`Enter` 不绑定确认）。确认框如实显示了「✕ ~/Library (206.56 GB)」，Esc 取消即无损。

**这正是 fail-closed 的价值所在：它兜住的是设计者没预料到的到达路径。** 当时写那条规则时想的是「未知路径可能是用户数据」，不是「用户会在状态切换的缝隙里误标一个巨型目录」——但兜住了。

## 教训

**补偿要做在失效本身上，不是做在某一条触发路径上。**

这次的直接诱因是：同一个「导航被 finalize 归零」的失效有**两条**到达路径——

| 到达路径 | 是否已披露 |
| --- | --- |
| live 态删除 → 必经 finalize → 回根层 | 有（R17：完成文案明说「已回到根层，按 F 可取回清单」） |
| **扫描自然结束** → finalize → 回根层 | **无** |

第一条被发现是因为它有个明确的「动作完成」时刻，作者顺手在完成文案里加了披露。第二条没有动作、没有文案落点，就漏了。**披露挂在动作上，而失效挂在状态转换上——两者不同构，于是漏掉了没有动作的那条路径。**

推广开：当某个转换点会重置用户的位置状态，问的不该是「哪个操作之后要提示」，而是「这个重置有几条到达路径，每一条用户都能察觉吗」。

**次生教训：新增的便捷入口会放大既有的时序窗口。** 归零行为是既有的（KD8 把「按路径恢复层级」明确列为 Deferred），但这次跳转功能让它暴露得多得多：以前用户要手动走 8 层才到深处，那段时间本身就够扫描结束了；现在一个 `Enter` 直达，用户停留在深层且正准备操作的概率大幅上升。**评估既有 Deferred 项的风险时，要重新评——不是沿用上次的结论，因为可达性变了。**

## Prevention

- 状态机里每一个**重置位置状态**的转换点，列出它的全部到达路径，逐条确认用户可察觉；不要只覆盖带「动作完成」文案的那条。
- 异步完成事件与用户按键竞争同一份位置状态时，把「按键作用于哪个坐标系」当成可能在两次按键之间变化的量。
- 新增快捷入口（跳转、深链、书签）后，回头重评既有 Deferred 项：入口变短会把原本难以触发的时序窗口变成常见路径。
- 依赖 fail-closed 兜底是对的，但**它兜住的次数正是设计遗漏的计数**——真机撞上一次就该回头补披露，而不是因为「没删成」就归档。
