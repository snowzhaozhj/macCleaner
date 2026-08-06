---
module: gui
tags: [honesty, fallback-branch, state-machine, restore, trash, ui-copy, green-lie]
problem_type: logic_error
severity: high
---

# 兜底档的文案会去描述它描述不了的世界

## 症状

GUI 历史面对「原址被同名项占住、废纸篓落点仍在」的清理记录显示：

> 这些项已不在废纸篓，无法自动放回（可能已被清空废纸篓）。

而物理事实恰好相反——那些文件**就在废纸篓里**，用户手动就能取回。界面把「你的数据还在，
只是我不能自动帮你放」说成了「你的数据没了」。

## 根因

`rowState()` 的判定链是这样的：

```
restored > 0            → 可撤销
already_at_original > 0 → 已放回原处
failed > 0              → 探测失败
（以上皆非）            → gone「已不在废纸篓」
```

`skipped_target_occupied` 没有自己的分支，于是落进最后那个兜底档。

但兜底档不是「剩下的都差不多」，它是**一句具体的断言**。`SkippedTargetOccupied` 的判定
发生在落点 inode 校验**通过之后**（`restore.rs:149-154`）——能走到那一行，恰恰证明落点
还在废纸篓。它和 `SkippedTrashMissing` 是物理相反的两件事，却共用了后者的文案。

## 更值得记的：测试把这个错误期望钉死了

```ts
it("原址被占（非已放回）不得被当成已放回", () => {
  const s = rowState(entry(2), probe({ skipped_target_occupied: 2 }));
  expect(s).toEqual({ kind: "gone" });   // ← 这一行
});
```

写这条测试时的关注点是「不得被当成已放回」。这个判据**是满足的**——`gone` 确实不是
「已放回」。于是判据绿了，而产物（界面实际说出的那句话）在撒谎，且被 `toEqual` 锁死了。

这是 [[assertion-and-artifact-decoupled-green-lies]] 的一个新形态，且比之前遇到的更隐蔽：
不是测试压在了错误的**位置**（如包装函数），而是测试压在了错误的**维度**——检查了
「不是 A」，没检查「那它说了什么」。一个只排除错误答案的断言，不能保证剩下的那个是对的。

## 修法

给它自己一档、自己一套文案，并排在 `gone` 之前：

```ts
| { kind: "target-occupied"; count: number }   // 落点仍在废纸篓，原址被占
...
if (probe.skipped_target_occupied > 0) {
  return { kind: "target-occupied", count: probe.skipped_target_occupied };
}
return { kind: "gone" };   // 真正的「以上皆非」
```

文案说清两件事：数据还在（所以给「可到废纸篓手动取回」的出口），但不会自动覆盖原址
（所以不提供撤销按钮）。

## 预防

**枚举兜底档时，先问它的文案是什么。** 若兜底档要说一句具体的话（而不是「未知」
「无法判断」这类真正中立的表述），那它就不是兜底档，是一个有确切含义的档——任何
被塞进来的新状态都会借用它的断言。中立的兜底（`unknown` / `probe-error`）可以收留
未知情形；有断言的兜底不行。

**状态机的测试要断言产物，不只断言判据。** 「不得被判成 X」和「应当说出 Y」是两个不同的
断言，前者绿不代表后者对。对每个状态都问：*这一档最终会对用户说哪句话？那句话在这个
物理情形下成立吗？*

**排查顺序对应物理证据链，不对应代码书写顺序。** 本例的判定链有一条隐含信息：能走到
`SkippedTargetOccupied` 就说明落点 inode 校验过了。这个「走到这里意味着什么」的信息
存在于代码路径中，但不存在于 `ProbeSummary` 的扁平计数里——消费扁平计数的一侧看不到它，
所以要在类型注释里把它写下来（现在写了）。

## 发现途径

Codex 侧独立跨模型对抗性评审（`ce-code-review` 的 adversarial 通道）。三个同模型精简
评审都没看出来——它们和主 agent 共享同一份对「这段代码想干什么」的理解，而这条缺陷恰好
藏在那份理解的盲区里：我们都认为「不说成已放回」就够了。这是 [[dont-fan-out-same-model-reviewers]]
成立的另一面：同模型分身不提供外部视角，跨模型才提供。
