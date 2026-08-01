---
title: "两道漂移门禁全绿而生成物在撒谎——门禁验的是「文件与生成器一致」，不是「生成器正确」"
date: 2026-07-30
category: design-patterns
module: xtask
problem_type: verification_gap
component: rails_view
severity: high
applies_when:
  - "用「重跑生成器 + git diff --exit-code」这种漂移门禁守护派生文件"
  - "派生文件是给人看的透明度/文档页，而非只被机器消费的产物"
  - "生成器直接透传源数据字段，而运行时对同一字段还有额外判据"
  - "同一事实在源数据、运行时逻辑、展示层三处各自表达"
tags:
  - drift-gate
  - generated-artifacts
  - serde-default
  - transparency-page
  - contract-test
  - tautological-check
---

# 门禁一致 ≠ 门禁正确

## Context

`RULES.md` 是规则透明度页，由 `cargo run -p xtask -- gen-rules` 从规则表机械投影而成。仓库为它设了**两道**漂移门禁（`ci.yml` 与 `release.yml` 各一道），逻辑都是：重跑生成器，然后 `git diff --exit-code RULES.md`。设计意图是「规则改了却忘重跑生成器」必然失败。

发版前审查时发现：这一页在**三条最不可恢复的规则**上撒谎。Docker Desktop Data（含命名卷，内含数据库等不可再生数据）、Xcode Archives（含已发布 App 的 dSYM，删了无法再符号化线上崩溃）、Android AVD（含已装好环境的模拟器镜像）——「默认预选」列全写着「是」。

而同一页的图例明写：「**Risky**：默认不勾选，删除需在 TUI 输入 `delete` 二次确认。」页面自己和自己矛盾。

## 病根

生成器原样打印 `r.preselect`：

```rust
if r.preselect { "是" } else { "否" }    // 错
```

三条 Risky 规则的 TOML 都**没写** `preselect` 字段，而它是 `#[serde(default = "default_true")]`，于是反序列化后全是 `true`。

但运行时的预选判据不是这个字段，而是**两条串联**（`ScanItem::new`）：

```rust
selected = safety != SafetyLevel::Risky && rule.preselect
```

`safety` 这一条把 Risky 挡在预选之外。生成器只读了第二条。

## 为什么两道门禁都放行

因为门禁问的问题不是「这一页说的对不对」，而是「这一页和生成器的输出一不一样」。文件与生成器**完全一致**——错的是生成器。这类检查在生成器出错时是**同义反复**：它拿被检验对象的产出去检验被检验对象。

这不是门禁写错了，而是它的能力边界：漂移门禁能挡住「源改了、产物没跟上」，挡不住「产物忠实反映了一个错误的投影规则」。第三道同构门禁不会有任何帮助。

## 有效的做法

补的不是门禁，是**对着运行时语义的断言**——让测试直接引用同一判据，而不是复述它：

```rust
/// 规则实际是否默认勾选——必须与 `ScanItem::new` 的运行时语义一致。
/// **不能直接打印 `r.preselect`。**
fn effective_preselect(r: &CleanRule) -> bool {
    r.safety != SafetyLevel::Risky && r.preselect
}

#[test]
fn risky_rules_never_shown_as_preselected() {
    let risky: Vec<_> = all_rules().into_iter()
        .filter(|r| r.safety == SafetyLevel::Risky).collect();
    assert!(!risky.is_empty(), "规则集里应存在 Risky 规则，否则本测试失去意义");
    for r in &risky {
        assert!(!effective_preselect(r),
            "Risky 规则「{}」在透明度页被标为默认预选——页面在最危险的规则上撒谎", r.name);
    }
}
```

两个细节都不是装饰：

- **`!risky.is_empty()` 前置断言**。若哪天规则表被改空，遍历零条会让测试空过。测试的前提必须自己守住。
- **反向覆盖测试**。`non_risky_preselected_rules_shown_as_preselected` 断言确有规则显示为「是」，否则 `effective_preselect` 被写成恒 `false` 也能满足上面那条。任何「不得出现 X」的断言都要配一条「Y 必须出现」，否则一个瘫掉的实现就是最优解。

## 可复用的判断

1. **凡是「重跑生成器 + diff」型门禁，都要问一句它能不能挡住生成器本身写错。** 答案通常是不能。守护派生文件**正确性**的只能是对着语义源的断言。
2. **`#[serde(default)]` 的字段，凡是被展示层读取，都要先问运行时是否对它还有别的判据。** 默认值让「字段没写」和「字段写了默认值」不可区分，而运行时的额外判据恰恰常常就是为了兜住前者。
3. **同一事实在 N 处表达就会在 N 处漂。** 本轮 `selected = safety != Risky && preselect` 这条语义散落在：`ScanItem::new`（真值）、clap help 文案、`CLAUDE.md`、`CONCEPTS.md`、`RULES.md` 生成器、三个 CLI 子命令的 `--yes` 分支。同一轮审查在其中**四处**发现不一致——生成器、help 文案（写着「仅 safe 级别」）、`uninstall --yes`（完全没读 `selected`）、`CLAUDE.md`。修法不是逐处改对，而是让每处都**引用**唯一来源（`selected_items()` / `effective_preselect()`），并对文案加极性契约测试。
4. **优先审计最危险的那几条。** 这个缺陷在 26 条规则里只影响 3 条，但恰好是唯一 3 条不可恢复的。派生文档的审查顺序应当按「说错的代价」排，不按覆盖率排。

## 相关

- [[analyze-unknown-path-deletion-fail-closed]] —— 同一病根的另一面：同一事实在两处各自推断必然漂移。
- [[assertion-and-artifact-decoupled-green-lies]] —— 同族的另一种解耦：那边是断言 DOM 而交付像素，这边是验文件一致而不验生成器正确。两者都会绿着骗人。
- `docs/plans/2026-07-30-029-feat-v010-release-distribution-plan.md` KTD-2 —— 由本轮催生的「语义用契约测试钉住，不只改文案」决定。
