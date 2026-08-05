---
title: "断言 DOM、产出像素——验证机制的判据与产物解耦时，绿灯不代表产物对"
date: 2026-08-01
category: design-patterns
module: gui-frontend
problem_type: verification_gap
component: playwright_e2e
severity: high
applies_when:
  - "自动化机制的断言对象与它交付的产物不是同一样东西（断言 DOM/状态，交付图片/文件/报表）"
  - "用 e2e 装置生成对外交付物（README 截图、文档配图、宣传素材）"
  - "等待条件用来表达「UI 已稳定」，尤其界面存在跨状态过渡动画"
  - "夹具里手写了本应来自配置/规则表的领域数据"
tags:
  - verification-gap
  - playwright
  - screenshot-generation
  - view-transition
  - wait-predicate
  - fixture-fidelity
  - attack-your-own-guard
---

## 现象

给 README 生成 4 张 GUI 截图，走 Playwright + 已有的 Tauri IPC mock。三条用例全绿、退出码 0，人工打开产物才发现 5 张里 3 张是坏的：拍到了扫描中的骨架屏（分类全是 0 B）、以及文字带双重描边的撕裂帧。

修完一轮后，代码评审又指出第四处等待判据同样无效——同一个病根，一轮内犯了两次。

## 根因

**判据与产物是两样东西。** 这个机制断言的是 DOM 状态，交付的是像素，两者可以解耦。具体有三条独立的解耦路径：

1. **View Transition 让 DOM 与像素在时间上分离。** 相位切换走 `document.startViewTransition`（`src/lib/transition.ts`），过渡期浏览器把**旧帧作为伪元素覆盖层**压在新 DOM 之上。于是任何基于 DOM 的等待都会**正确地**立即满足——新按钮确实在 DOM 里了——而屏幕上仍是新旧叠加。这类缺陷加强等待条件治不了，只能消除过渡本身。

2. **以元素缺席为条件的等待分不清「已结束」与「未开始」。** 曾用 `取消按钮 detached` 表达「扫描已结束」，但 detached 对「尚未出现」同样成立，判据在扫描开始前就满足，等于没等。

3. **判据元素不与目标状态互斥。** 用「命令行等价」证明「分类已展开」，但那个节点的渲染条件是 `hasItems && !scanning`，**不含 `expanded`**——折叠态就已存在。这处是评审的两名独立评审者同时指出的，而证据一直摆在眼前：已提交的折叠态截图里就能看到那一行。

## 解法

### 判据一律用正向证据，且必须与目标状态互斥

```ts
// 坏：缺席条件，对「未开始」同样成立
await page.getByRole("button", { name: "取消" }).waitFor({ state: "detached" });

// 坏：该节点在折叠态也渲染，与 expanded 无关
await page.getByText("命令行等价").waitFor();

// 好：只在目标相位/状态存在的元素
await expect(page.getByRole("button", { name: /移入废纸篓 · 释放/ })).toBeEnabled();
await page.getByText(`${FAKE_HOME}/Library/Caches`, { exact: true }).waitFor();
```

判断方法是回到组件读**渲染条件**，而不是凭「这个元素看起来属于那个状态」。

### 消除过渡，而不是与它赛跑

```ts
test.beforeEach(async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
});
```

一次关掉三层：View Transition 走 `transition.ts` 的瞬切分支、`tokens.css` 把 transition/animation 压到 0.001ms、骨架 shimmer 停转。

**坑：`test.use({ reducedMotion: "reduce" })` 在本仓 Playwright 1.61 下静默失效**——页内 `matchMedia("(prefers-reduced-motion: reduce)").matches` 仍报 `false`。换 `page.emulateMedia` 才生效。这是「配置写了不等于生效」的实例，也正是下面那道断言存在的理由。

另有一层动画不受 CSS 覆盖约束：Svelte 的 `animate:flip` 时长是 JS 侧传参（`{{ duration: scanning ? 0 : 250 }}`），`prefers-reduced-motion` 的 CSS 只压 `transition-duration`/`animation-duration`。这层由 `page.screenshot({ animations: "disabled" })` 兜住——它遍历 `getAnimations()` finish/cancel，覆盖 Web Animations API。

### 把「能机械判定的前提」变成断言

```ts
async function shoot(page: Page, name: (typeof SHOTS)[number]) {
  expect(
    await page.evaluate(() => matchMedia("(prefers-reduced-motion: reduce)").matches),
    "关动效未生效——View Transition 会叠加旧帧，产出撕裂的门面图",
  ).toBe(true);
  await expect(page.getByRole("button", { name: "取消" }), `${name}: 仍在扫描途中`).toHaveCount(0);
  await page.screenshot({ path: `${OUT}/${name}.png`, animations: "disabled" });
}
```

注意这里的 `toHaveCount(0)` 是缺席条件，但**安全**——调用点已先用正向判据确认到达终态，此处只是复核，不是拿缺席**代替**正向证据。同一个技法在不同位置有不同的正确性，取决于它是唯一判据还是复核。

### 产物与引用双向对账，且只认本轮产物

```ts
test.describe.configure({ mode: "serial" }); // 顺序契约放文件内，别只靠调用方传 --workers=1

const RUN_STARTED = Date.now(); // 模块加载时刻，早于任何截图落盘

// 名字集合对账拦「改名产生孤儿/404」；mtime 拦「图还在只是没更新」
expect(onDisk).toEqual(SHOTS.map((n) => `${n}.png`).sort());
expect((await fs.stat(`${OUT}/${name}.png`)).mtimeMs).toBeGreaterThanOrEqual(RUN_STARTED);
```

两道都必要，各拦一半：只有名字集合时，截图用例失败而留下上一轮陈旧图依然全绿（名字集合恒真）。

## 亲手攻击每一道护栏——有一道因此被删掉

写完护栏要逐条**故意破坏它守护的东西**，看它是否真的报警。本轮结果：

| 护栏 | 攻击 | 结果 |
| --- | --- | --- |
| 关动效已生效 | 注释掉 `emulateMedia` | ✅ 三条用例全部以该断言失败 |
| 不在扫描途中 | 让 `scan_clean` 停在 pending | ✅ 以「仍在扫描」失败 |
| 产物对账 | 造孤儿 PNG / 删 README 引用 / 单跑对账 | ✅ 三个方向都失败 |
| 目标目录已落地 | 让 dialog 返回 `FAKE_HOME` | ✅ 判据失败 |
| **PNG 体积下界** | **让 clean 停在扫描态** | ❌ **通过——护栏无效，已删除** |

体积下界那条值得单独记：直觉认为骨架屏的 PNG 应该明显更小，**实测扫描态与正常 results 态的 `gui-clean.png` 都是 50 KB**，熵相近。留着它就是一道假护栏——比没有更糟，因为它会让人以为这一类已被覆盖。**没经攻击验证的护栏，不知道它守的是什么。**

**但"攻击后仍通过"有三种诊断，处置各不相同，别一律判为假护栏。** 上表的体积下界是第一种（断言在任何实现下都成立，删掉）；第二种是护栏与断言都正确，只是**驱动器分步施压跨过了被测的瞬态窗口**，压力从未落到它守的地方，那时该改的是驱动方式；第三种是**判据只覆盖了一半失效模式**，而变异恰好制造了它不查的那个方向（如对账只查"前端超过后端"，人为丢批不会红），那时该补的是判据本身。区分方法：先问被测行为是否只活在一个瞬态窗口里（跨帧提交前、锁释放前、防抖窗口内），若是，检查施压动作之间有没有让出点；若不是，检查变异制造的偏差方向判据查不查。本仓随后两种都撞上了，详见 [[driver-round-trips-skip-the-window-under-test]] 与 [[reconciliation-needs-a-shared-domain-not-a-tighter-comparison]]。本例的攻击（让 clean 停在扫描态）与时序无关、判据也是双向的，故删除结论仍成立。

## 夹具里的领域数据必须来自配置源

截图夹具最初编了「Xcode 缓存」「包管理器缓存」「IDE 缓存」四个分类和「中等」安全档。但 `clean_rules.toml` 只有「系统缓存」「浏览器缓存」两个分类且**全部 Safe**（由 `rules.rs` 的 `clean_rules_all_safe` 契约测试钉死）——那些值在产品里根本不可能出现。

严重性不在「图不好看」：README 紧挨这张图承诺「规则全部公开，你不必读代码就能审计它会动哪些文件」。**拿截图伪证一个可审计性承诺**，比构图难看严重得多。现在分类、安全档、impact/recovery 逐字取自规则表，只有体积是自由维度（它取决于用户机器，不由规则表决定）。

判据：**对外交付物里出现的领域数据，凡是配置/规则表能决定的，就必须来自它。**

后续一轮补上了这条判据的第二面：**夹具内部互有算术关系的数值也必须自洽**（计数 = 元素个数、总和 = 各项之和）。GUI Analyze 的 e2e 夹具长期用 `1234`/`5678` 这类示意计数当后端 `Progress`，与同一夹具投递的 entry 之和毫不相干；判据一从单向改成恒等，11 处集体变红。它们此前之所以合法，正是因为旧判据结构性地不可能失败。所以这两条要一起问：**这个值该不该来自配置源？它和夹具里别的值对不对得上？** 详见 [[reconciliation-needs-a-shared-domain-not-a-tighter-comparison]]。

## 顺带发现：门禁的覆盖范围要亲自核实

把 `e2e/**/*.ts` 加进 `tsconfig.json` 的 `include` 后，`pnpm check` 立刻报出一个既存错误——`orphans.spec.ts` 从 `fixtures.ts` 导入了未被 re-export 的 `ScanItem` 类型。这个坏导入存在已久，因为 `e2e/` 从来不在类型检查范围内（`include` 只有 `src/**`）。

`tsc --noEmit --listFiles | rg /e2e/` 是权威判据；`svelte-check` 报的文件数会因缓存而偏低，不能作为覆盖范围的证据。

## 已知取舍：本机制无 CI 守护

`playwright.config.ts` 按 `PW_SHOTS` 把 `*.shots.ts` 与 `*.spec.ts` 互斥分流，故截图脚本不进 `pnpm e2e`，也不进 CI。理由是截图脚本随界面演进而失效属正常，不该让 CI 变红。

代价要说清楚：界面改版后旧图会静默留在 README 里，只有人主动重跑 `pnpm shots` 才会发现。跨模型对抗评审把这条标为 P1，判断成立——但要加 CI 门禁，得先解决「截图正确性无法机械判定」这个更难的问题。本轮的选择是把**前提**做成断言（那些能机械判定），把**构图**留给人眼，并把这条限制写进代码注释，免得下一个人误以为绿灯等于图对。

## 可迁移的判断

1. **机制的断言对象 ≠ 交付物时，先问「它能不能绿着骗我」。** 本例是 DOM vs 像素；同族还有 [[drift-gate-checks-consistency-not-correctness]]（验文件与生成器一致，不验生成器正确）。凡验证机制都值得问一遍。
2. **以「缺席」为条件的等待要格外警惕**——它对「未开始」同样成立。作为唯一判据即缺陷，作为正向判据之后的复核则安全。
3. **判据元素是否与目标状态互斥，要回组件读渲染条件**，不能凭直觉。这与 [[sorted-is-a-point-in-time-property]] 同源：状态性质不能靠推断，要看它此刻是否真的成立。
4. **护栏写完必须亲手攻击。** 本轮五道里有一道因此被证明无效并删除。
5. **对外交付物里的领域数据必须来自配置源**，否则可能伪证产品自己的承诺。
6. **门禁的覆盖范围要用权威手段核实**，别信带缓存的工具报的数字。

## 也别忘了检查显而易见的事实

视口最初写 1280×800 并注为「Tauri 窗口默认尺寸量级」——`tauri.conf.json` 里其实是 **960×680**，那句注释是错的。这条由跨模型对抗评审（Codex）独立发现，本地五个评审者全漏。

门面图应代表用户**首次打开真正看到的窗口**；更宽的视口会隐藏换行、截断、底部操作区拥挤等真实布局问题，README 就成了一张过于乐观的图。教训朴素：**一个能查证的数字，不要凭印象写注释。**
