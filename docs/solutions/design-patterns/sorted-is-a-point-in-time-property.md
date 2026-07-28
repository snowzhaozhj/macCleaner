---
title: "\"排序过\"是时点性质，不是状态不变量——finalize 后的顺序会被后续 mutation 悄悄打破"
date: 2026-07-27
category: design-patterns
module: mc-tui
problem_type: design_pattern
component: rails_view
severity: high
applies_when:
  - "某个阶段一次性排好序，后续阶段仍会原地修改同一结构"
  - "想用\"已排序\"这个前提省掉展示坐标与存储坐标之间的置换翻译"
  - "同一数据结构在两种状态/两种渲染模式下用不同坐标系解释同一个索引"
  - "保序但不重排的 mutation（剪枝后重算聚合值、原地更新权重）"
tags:
  - tui
  - display-vs-storage-order
  - permutation-indices
  - invariant-lifetime
  - cursor-navigation
  - prune-recompute
---

# "排序过"是时点性质，不是状态不变量

> 注：`component: rails_view` 沿用姊妹文档的取值——本模式的实际载体是 `mc-tui` 的渲染/导航层，与 Rails 无关。

## Context

[[render-layer-sort-permutation-indices]] 立下的规矩是：增量建树期间**不原地排序**，实时体积降序只作为渲染层的**索引置换**存在；`cursor` 属于展示坐标系，`nav_path` 属于存储坐标系，跨系必经翻译。

给大文件清单加"跳转到树中所在层"时，需要把一条绝对路径翻译成导航坐标。当时的推理是：

> 稳定态（`Analyzing`）的树已经 `finalize`（children 按体积降序排好），所以 `size_desc_order` 退化为**恒等置换**；两态因此可以共用同一条翻译，无需为 `Analyzing` / `AnalyzingLive` 各写一份。

这条推理写进了计划的关键技术决策，也写进了函数文档。它**看起来**只是在陈述一个显而易见的事实——排序过的序列，显示序当然等于存储序。

## The Bug

前提在 `finalize` 那一瞬间成立，但那棵树**从未真正冻结**：删除完成后 `prune_paths` 会剪掉已删节点并自底向上**重算各层 size**——重算，但**不重排**。

于是一个纯用户操作序列就能把它打破：

1. 分析完成（children 降序，恒等置换成立）。
2. 删掉某个子目录里的内容 → 该目录 size 归零，但它仍留在原存储位置。
3. 此后存储序不再降序，恒等置换的前提消失。
4. 从清单跳转 → 翻译返回**显示序**，而稳定态的渲染（`draw` 传 `sorted: false`）与按键（`children.get(cursor)`）都按**存储序**解释它。

结果：跳转落错行、高亮错行、`Space` 标记到**错误路径**。这正是当年一刀切封锁"按位置标记"的那个误删形态，在稳定态被放了回来。

安全网没被击穿（确认框仍按 `marked` 里的真实路径回查证据、未知路径 fail-closed），所以它是"删错目标"而不是"越权删除"——但对用户来说，删错目标同样是数据损失。

**为什么测试没抓到**：所有跳转测试都建立在 pristine 的 finalize 树上，恒等与非恒等无法区分；唯一缺的场景是"稳定态 + 删除后存储序非降序"的组合。前提被写成注释里的断言，而不是测试里的构造，于是没人验证它在真实生命周期里还成立。

## Guidance

1. **把"已排序"当作时点事件，而不是类型或状态的属性。** 问的不该是"这个状态排序过吗"，而是"从排序那一刻到现在，有谁动过它"。保序但不重排的 mutation（剪枝后重算聚合值、原地更新权重、追加）都是那个"谁"。
2. **别用不变量去省掉跨坐标系翻译。** 省掉翻译换来的是零收益（置换退化时翻译本身几乎不花钱）和一个静默失效面。若真要省，让它成为**类型级证据**（`SortedChildren` newtype，只有排序函数能造、任何 mutation 消费掉它），而不是注释里的一句话。
3. **坐标系由消费方显式声明，并与渲染同源。** 本仓的修法：翻译函数收一个 `display_order` 形参，取值与该态 `render_children_list` 的 `sorted` 参数**同源**；再把"取哪棵树"和"该态用什么坐标系"绑成同一次返回（`analyze_tree`），让两者无法各改一处。
4. **给"前提"写测试，而不是写注释。** 每条形如"因为 X 所以可以省掉 Y"的推理，都该有一条测试构造出 **¬X** 并断言仍然正确（或至少断言前提本身）。本轮补的是"删除后非降序时跳转仍落在目标上"，并做了变异验证（改坏被测行为确认会红）。

## Why This Matters

这条边界是 [[render-layer-sort-permutation-indices]] 没覆盖的那一半。那篇说的是"结构一旦冻结，置换可退化为恒等"——真正的坑在于**判断它是否冻结**。一个被删除持续修改的树看起来是"分析完成后的静态结果"，实际上是活的。

更一般地：任何"某阶段之后 P 恒成立"的断言，寿命只到下一次 mutation。写下这种断言时，要么把它变成结构上无法违反的东西，要么承认它是时点性质并在每个消费点重新确认。

## When to Apply

- 引入任何"因为已经排序/规范化/校验过，所以下游可以跳过某一步"的优化时。
- 同一个索引在不同状态、不同渲染模式下被赋予不同含义时（展示序 vs 存储序、过滤前 vs 过滤后、分页前 vs 分页后）。
- 审查里看到注释在陈述一个跨阶段的前提，而附近没有测试构造它的反例时。

## Examples

修前（一律返回显示序，靠注释里的假设支撑）：

```rust
/// 两态共用这一条翻译：`finalize` 已把 children 按体积降序排好，稳定态下
/// `size_desc_order` 退化为恒等置换，故无需为两态各写一份。
let display = display_index_of(&node.children, stored)?;
return Some(NavTarget { cursor: display, .. });
```

修后（坐标系由调用方按态显式指定，与渲染同源）：

```rust
/// `display_order` 必须与**目标态渲染时用的坐标系**一致（`render_children_list` 的 `sorted`）。
fn resolve_nav_to_path(root: &DirNode, target: &Path, display_order: bool) -> Option<NavTarget>

/// 把"取哪棵树"与"该态的光标坐标系"绑成同一次返回，两者因此无法漂移。
fn analyze_tree(state: &AppState) -> Option<(&DirNode, bool)> {
    match state {
        AppState::Analyzing { tree_root, .. } => Some((tree_root.as_ref(), false)),
        AppState::AnalyzingLive { tree_root, .. } => Some((tree_root, true)),
        _ => None,
    }
}
```

回归锚（`crates/tui/src/lib.rs`）：`settled_jump_lands_on_storage_index_after_delete_broke_desc_order`——先经 `restore_analyzer_after_delete` 真触发一次剪枝重算把降序打破，再跳转，最后端到端断言"这个位置上按 `Space` 标到的就是目标"。

## Related

- [[render-layer-sort-permutation-indices]] —— 姊妹文档，立下"显示序只在渲染层、跨系必经置换"的规矩；本篇补的是"结构是否真的冻结"这条它未覆盖的边界。
- [[state-transition-silently-swaps-coordinate-system]] —— 第三面：本篇讲同一时刻两套坐标系怎么翻译，那篇讲坐标系**整体被状态转换换掉**、且换它的不在用户视线里。
- [[streaming-aggregation-key-is-action-granularity]] —— 同一枚硬币的第三面：身份键要选实体（路径）而非展示维度。
- [[analyze-unknown-path-deletion-fail-closed]] —— 本次 bug 只造成"删错目标"而非"越权删除"，靠的正是那篇的 fail-closed 授权链：展示坐标只负责找到路径，不能决定 safety 或替代授权身份。
