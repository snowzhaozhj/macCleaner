import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import {
  CATEGORY_ANALYZER_SELECTION,
  CATEGORY_APP_BUNDLE,
  KNOWN_CATEGORIES,
  KNOWN_PURGE_CATEGORIES,
} from "./categories";

/** 从规则 TOML 源码提取 category 集合（clean/purge 两张表共用）。 */
function backendCategories(relTomlPath: string): Set<string> {
  const tomlPath = fileURLToPath(new URL(relTomlPath, import.meta.url));
  const toml = readFileSync(tomlPath, "utf8");
  return new Set([...toml.matchAll(/category\s*=\s*"([^"]+)"/g)].map((m) => m[1]));
}

/**
 * Parity 守卫：前端预印分类集必须覆盖后端 clean_rules.toml 里出现的每个 category。
 * 否则新品类的行会在扫描中途插入 → 行新增 → 跳变（破坏防跳变本质目标）。
 */
describe("KNOWN_CATEGORIES 与 clean_rules.toml parity", () => {
  it("覆盖后端规则里所有 category", () => {
    const backend = backendCategories("../../../../core/src/clean_rules.toml");
    expect(backend.size).toBeGreaterThan(0); // 断言确实读到了规则
    const known = new Set<string>(KNOWN_CATEGORIES);
    const missing = [...backend].filter((c) => !known.has(c));
    expect(missing, `前端未预印的后端分类: ${missing.join(", ")}`).toEqual([]);
  });
});

/**
 * Purge parity 比 clean 更严格：断言**集合相等**而非仅覆盖——purge 预印 13 个占位行，
 * 前端多出的幽灵分类会永远占一行空位（clean 只有 2 类无此风险，维持原覆盖断言）。
 */
describe("KNOWN_PURGE_CATEGORIES 与 purge_rules.toml parity", () => {
  it("与后端规则的 category 集合完全相等", () => {
    const backend = backendCategories("../../../../core/src/purge_rules.toml");
    expect(backend.size).toBeGreaterThan(0);
    expect(new Set<string>(KNOWN_PURGE_CATEGORIES)).toEqual(backend);
  });
});

/**
 * 本体分类锚点的 parity 守卫（U6 / R9 / R30）。
 *
 * 这个常量在前端不是显示用的文案，而是**定位应用本体的锚点**：撤销回执靠它判本体是否回到
 * 原址、删除后靠它决定是否把该应用从列表剔除。后端那一侧（`mc_core::models`）改了字面量而
 * 前端没跟，两处都不会报错——前端只会静默地"找不到本体"，退化成不给本体结论、不剪列表。
 * 那是刻意选的 fail-safe 方向，但它同时也让缺陷**无声**，故必须有一条直接比对源码的断言。
 *
 * 断言的是"与后端逐字相等"，不是"前端自己等于某个字面量"——后者只能挡住手滑改前端，
 * 挡不住真正的漂移（后端改、前端不改）。
 */
describe("CATEGORY_APP_BUNDLE 与 core models.rs parity", () => {
  it("与 mc_core::models::CATEGORY_APP_BUNDLE 逐字相等", () => {
    const modelsPath = fileURLToPath(
      new URL("../../../../core/src/models.rs", import.meta.url),
    );
    const models = readFileSync(modelsPath, "utf8");
    const m = models.match(/CATEGORY_APP_BUNDLE\s*:\s*&str\s*=\s*"([^"]+)"/);
    // 先证明确实读到了那行定义：常量被改名/挪走时，正则失配不能表现为"parity 通过"。
    expect(m, "未能在 core/src/models.rs 中定位 CATEGORY_APP_BUNDLE 定义").not.toBeNull();
    expect(CATEGORY_APP_BUNDLE).toBe(m![1]);
  });
});

/**
 * 分析器来源标签的 parity 守卫（U7 / R8 / KTD3）。
 *
 * 与本体锚点纳入同一套断言、同一个方向：断言"与后端逐字相等"，而不是"前端自己等于某个
 * 字面量"——后者只能挡住手滑改前端，挡不住真正的漂移（后端改、前端不改）。
 *
 * 这个标签不参与前端的行为分支（分析器回执不提供就地撤销，无需按分类定位某一项），
 * 故漂移在运行时完全无声：账本里写着一个说法、前端源码里存着另一个说法，两边都不报错。
 * 镜像常量的全部价值就在这条断言上。
 */
describe("CATEGORY_ANALYZER_SELECTION 与 core models.rs parity", () => {
  it("与 mc_core::models::CATEGORY_ANALYZER_SELECTION 逐字相等", () => {
    const modelsPath = fileURLToPath(
      new URL("../../../../core/src/models.rs", import.meta.url),
    );
    const models = readFileSync(modelsPath, "utf8");
    const m = models.match(/CATEGORY_ANALYZER_SELECTION\s*:\s*&str\s*=\s*"([^"]+)"/);
    expect(m, "未能在 core/src/models.rs 中定位 CATEGORY_ANALYZER_SELECTION 定义").not.toBeNull();
    expect(CATEGORY_ANALYZER_SELECTION).toBe(m![1]);
  });

  it("与本体锚点是两个不同的值（同一列里必须能区分卸载与分析器删除）", () => {
    // 极性对照：两个常量若被误合成同一个字面量，上一条断言仍会绿（它只比对各自的后端定义），
    // 而账本类型列会把「卸载了一个应用」与「在分析器里手选删除」显示成同一件事。
    expect(CATEGORY_ANALYZER_SELECTION).not.toBe(CATEGORY_APP_BUNDLE);
  });
});
