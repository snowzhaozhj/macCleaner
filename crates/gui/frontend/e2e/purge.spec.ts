import { test, expect, type Page } from "@playwright/test";
import { installTauriMock, lastCall, callsFor, releaseDeferred } from "./support/tauri-mock";
import {
  defaultHandlers,
  scanStream,
  scanResult,
  scanItem,
  cleanStream,
  cleanResponse,
  restoreReport,
  FAKE_HOME,
  type Handlers,
} from "./support/fixtures";

// move 7 第一段 Purge E2E（plan 020 / AE1–AE7）。主干：选目录→扫描→聚合→删除信任链；
// 关键分支：选择器取消、Risky type-to-confirm、扫描取消、clean/purge 隔离、720×520 布局。

const MB = 1024 * 1024;

/** 进入「开发清理」tab（三 tab 导航，U5）。 */
async function gotoPurge(page: Page) {
  await page.goto("/");
  await page.getByRole("button", { name: "开发清理" }).click();
}

function devItems() {
  return [
    scanItem(`${FAKE_HOME}/code/web/node_modules`, 500 * MB, { category: "Node.js" }),
    scanItem(`${FAKE_HOME}/code/mc/target`, 300 * MB, { category: "Rust" }),
  ];
}

function purgeScanHandlers(items = devItems()): Handlers {
  return {
    ...defaultHandlers(),
    scan_purge: { events: scanStream(items), result: scanResult(items) },
  };
}

test("AE1 默认 ~ 扫描：idle 显示主目录为目标，开始扫描以 ~ 为根并按 purge 分类聚合", async ({ page }) => {
  await installTauriMock(page, purgeScanHandlers());
  await gotoPurge(page);

  // idle 态：目标目录可见 = 主目录；未自动开扫（与 Clean 的自动扫描不同）。
  await expect(page.getByText(FAKE_HOME, { exact: true })).toBeVisible();
  expect(await lastCall(page, "scan_purge")).toBeNull();

  await page.getByRole("button", { name: "开始扫描" }).click();

  const call = await lastCall(page, "scan_purge");
  expect(call?.args.path).toBe(FAKE_HOME);
  expect(call?.args.onEvent).toBe("[Channel]");

  // 完成 settle：命中的分类行可见，0 命中分类收拢（防跳变契约的完成态）。
  await expect(page.getByRole("button", { name: /Node\.js/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Rust/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Docker/ })).toHaveCount(0);
  // 首屏「可安全释放」= 预选合计 800 MiB（formatBytes ≥100 取整数位）。
  await expect(page.getByText("800 MiB").first()).toBeVisible();
});

// skip-fda-guide 计划 U3/R1：Purge 内联跳过块的 FDA 引导按钮（与 Clean 内联块平行的第二份手写副本，
// 可独立漂移，故独立覆盖）——扫描流含 SkippedNoPermission 时 results 相位出现按钮，点击触发 open_fda_settings。
test("权限跳过 FDA 引导：purge 内联跳过区『打开磁盘访问权限设置』触发 open_fda_settings", async ({ page }) => {
  const items = [scanItem(`${FAKE_HOME}/code/web/node_modules`, 500 * MB, { category: "Node.js" })];
  // scanStream 不发跳过事件，手动在 Complete 前插入 SkippedNoPermission（Purge 从流累积 skipped）。
  const events = scanStream(items);
  events.splice(events.length - 1, 0, {
    SkippedNoPermission: { path: `${FAKE_HOME}/Library/Mail` },
  });
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_purge: { events, result: scanResult(items, [`${FAKE_HOME}/Library/Mail`]) },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();

  await expect(page.getByRole("button", { name: /因权限跳过 1 项/ })).toBeVisible();
  await page.getByRole("button", { name: "打开磁盘访问权限设置" }).click();
  expect(await lastCall(page, "open_fda_settings")).not.toBeNull();
});

test("AE2 选择目录成功：目标路径更新并作为后续扫描根", async ({ page }) => {
  const workspace = `${FAKE_HOME}/code`;
  await installTauriMock(page, {
    ...purgeScanHandlers(),
    "plugin:dialog|open": { result: workspace },
  });
  await gotoPurge(page);

  await page.getByRole("button", { name: "选择目录" }).click();
  await expect(page.getByText(workspace, { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "开始扫描" }).click();
  const call = await lastCall(page, "scan_purge");
  expect(call?.args.path).toBe(workspace);
});

test("AE3 选择器取消：目标保持原值、停留 idle、无错误提示", async ({ page }) => {
  // defaultHandlers 的 dialog 默认 resolve null（用户取消）。
  await installTauriMock(page, purgeScanHandlers());
  await gotoPurge(page);
  await expect(page.getByText(FAKE_HOME, { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "选择目录" }).click();

  await expect(page.getByText(FAKE_HOME, { exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();
  expect(await lastCall(page, "scan_purge")).toBeNull();
});

test("AE7 纯 Safe/Moderate 删除：无确认模态，purge 空口令触发，回执+撤销吐司，撤销以 run_id 调 undo", async ({ page }) => {
  const items = devItems();
  const paths = items.map((i) => i.path);
  await installTauriMock(page, {
    ...purgeScanHandlers(items),
    purge: {
      events: cleanStream(paths, 800 * MB),
      result: cleanResponse(paths, 400 * MB, { runId: "purge-run-1" }),
    },
    undo: { result: restoreReport({ restored: paths }) },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();

  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  await expect(page.getByRole("dialog")).toHaveCount(0);
  const call = await lastCall(page, "purge");
  expect(call?.args.paths).toEqual(paths);
  expect(call?.args.confirmToken).toBe("");
  expect(call?.args.onEvent).toBe("[Channel]");

  await expect(page.getByText(/已释放/)).toBeVisible();
  await expect(page.getByText(/已移到废纸篓 · 释放/)).toBeVisible();

  // 撤销清理：回执按钮以本次 run_id 调 undo，渲染放回结果（作用域到摘要区，排除同名吐司按钮）。
  await page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ }).click();
  const undoCall = await lastCall(page, "undo");
  expect(undoCall?.args.runId).toBe("purge-run-1");
  await expect(page.getByText(/已放回/)).toBeVisible();
});

test("AE4 Risky 项：默认未预选不入删除批次；显式勾选后须 type-to-confirm，purge 带口令", async ({ page }) => {
  const safe = scanItem(`${FAKE_HOME}/code/web/node_modules`, 500 * MB, { category: "Node.js" });
  const risky = scanItem(`${FAKE_HOME}/code/app/.gradle`, 200 * MB, {
    category: "Gradle",
    safety: "Risky",
    selected: false,
  });
  const items = [safe, risky];
  await installTauriMock(page, {
    ...purgeScanHandlers(items),
    purge: {
      events: cleanStream([safe.path, risky.path], 700 * MB),
      result: cleanResponse([safe.path, risky.path], 350 * MB),
    },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();

  // Risky 未预选：删除按钮只计 Safe 项体积（500 MiB，无 Risky 的 200）。
  await expect(page.getByRole("button", { name: /移入废纸篓 · 释放 500 MiB/ })).toBeVisible();

  // 显式勾选 Risky → 删除 → type-to-confirm 模态。
  await page.getByRole("button", { name: /Gradle/ }).click();
  await page.getByRole("checkbox", { name: risky.path }).check();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const dialog = page.getByRole("dialog");
  await expect(dialog).toBeVisible();
  const deleteBtn = dialog.getByRole("button", { name: "删除" });
  await expect(deleteBtn).toBeDisabled();
  await dialog.getByRole("textbox").fill("delete");
  await expect(deleteBtn).toBeEnabled();
  await deleteBtn.click();

  const call = await lastCall(page, "purge");
  expect(call?.args.confirmToken).toBe("delete");
  expect(call?.args.paths).toContain(risky.path);
});

test("AE6 扫描中取消：cancel_scan 触发，部分项清空回 idle 无残留", async ({ page }) => {
  // 流入部分 Found 后保持悬挂：取消须把这些部分项清掉（后端已拒绝取消结果写 last_purge，
  // 保留会形成「可见但删除必然落空」的假结果）。
  const partial = devItems();
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_purge: { events: scanStream(partial).slice(0, -1), result: scanResult(partial), pending: true },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();

  const cancelBtn = page.getByRole("button", { name: "取消" });
  await expect(cancelBtn).toBeVisible();
  await cancelBtn.click();

  expect(await lastCall(page, "cancel_scan")).not.toBeNull();
  // 回 idle：可重新开扫，且流式部分项不残留。
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();
  await expect(page.getByRole("button", { name: /Node\.js/ })).toHaveCount(0);
});

test("扫描 Error 事件：结果态显示错误横幅而非静默", async ({ page }) => {
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_purge: { events: scanStream([], { error: "扫描失败：目录不可读" }), result: scanResult([]) },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();

  await expect(page.getByRole("alert")).toContainText("扫描失败：目录不可读");
});

test("R5 选择器失败(reject)：目标保持原值、停留 idle、无错误提示", async ({ page }) => {
  await installTauriMock(page, {
    ...purgeScanHandlers(),
    "plugin:dialog|open": { error: "选择器异常" },
  });
  await gotoPurge(page);
  await expect(page.getByText(FAKE_HOME, { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "选择目录" }).click();

  await expect(page.getByText(FAKE_HOME, { exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();
  expect(await lastCall(page, "scan_purge")).toBeNull();
});

test("results 相位改选目录：旧结果作废回 idle，不出现「标签新目录、删旧目录项」", async ({ page }) => {
  const workspace = `${FAKE_HOME}/code`;
  await installTauriMock(page, {
    ...purgeScanHandlers(),
    "plugin:dialog|open": { result: workspace },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();
  await expect(page.getByRole("button", { name: /Node\.js/ })).toBeVisible();

  await page.getByRole("button", { name: "选择目录" }).click();

  // 目标更新为新目录，旧目录的结果行与删除按钮全部清空，回 idle 待重扫。
  await expect(page.getByText(workspace, { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: /Node\.js/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /移入废纸篓/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();
});

test("AE5 隔离（前端面）：clean 与 purge 各自删除各自扫描的项", async ({ page }) => {
  const cleanItems = [scanItem("/Library/Caches/sys", 10 * MB, { category: "系统缓存" })];
  const purgeItems = devItems();
  const purgePaths = purgeItems.map((i) => i.path);
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_clean: { events: scanStream(cleanItems), result: scanResult(cleanItems) },
    scan_purge: { events: scanStream(purgeItems), result: scanResult(purgeItems) },
    purge: { events: cleanStream(purgePaths, 800 * MB), result: cleanResponse(purgePaths, 400 * MB) },
  });
  // 先进 Clean（自动扫描），再切开发清理扫描并删除。
  await page.goto("/");
  await expect(page.getByRole("button", { name: /系统缓存/ })).toBeVisible();
  await page.getByRole("button", { name: "开发清理" }).click();
  await page.getByRole("button", { name: "开始扫描" }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  // 删除走 purge 命令且只带 purge 扫描的路径；clean 命令未被触发。
  const call = await lastCall(page, "purge");
  expect(call?.args.paths).toEqual(purgePaths);
  expect(await callsFor(page, "clean")).toEqual([]);
});

test("三 tab 导航：切换互不串扰，purge 进入 idle 不自动扫描", async ({ page }) => {
  await installTauriMock(page, purgeScanHandlers());
  await page.goto("/");

  await expect(page.getByRole("button", { name: "清理", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "开发清理" })).toBeVisible();
  await expect(page.getByRole("button", { name: "分析" })).toBeVisible();

  await page.getByRole("button", { name: "开发清理" }).click();
  await expect(page.getByText("开发清理模式")).toBeVisible();
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();
  expect(await lastCall(page, "scan_purge")).toBeNull();

  // 切回清理再切回来：purge 重回 idle（独立生命周期，R2）。
  await page.getByRole("button", { name: "清理", exact: true }).click();
  await page.getByRole("button", { name: "开发清理" }).click();
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();
});

test("720×520 最小窗口：三 tab 与 purge 操作可见可点、无横向滚动", async ({ page }) => {
  await page.setViewportSize({ width: 720, height: 520 });
  await installTauriMock(page, purgeScanHandlers());
  await gotoPurge(page);

  await expect(page.getByRole("button", { name: "开发清理" })).toBeVisible();
  await expect(page.getByRole("button", { name: "选择目录" })).toBeVisible();
  await expect(page.getByRole("button", { name: "开始扫描" })).toBeVisible();

  await page.getByRole("button", { name: "开始扫描" }).click();
  await expect(page.getByRole("button", { name: /移入废纸篓/ })).toBeVisible();

  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth > document.documentElement.clientWidth,
  );
  expect(overflow).toBe(false);
});

// ---- 「记录 ≠ 能放回」在 Purge 路径上的护栏（覆盖补齐轮的残留修复，同 Clean）----
// `record_run_at` 在一项落点都没捕获到时照样写成功并回一个 run_id（后端 `pick_new_trash_entry`
// 在差集歧义、读不到 `~/.Trash`、stat 落点失败时诚实返回 None），故「有账本行 ≠ 能放回」。

test("R13 账本有行、却一项落点都没记下：回执与吐司都不给撤销入口，如实说明只能手动放回", async ({
  page,
}) => {
  const items = devItems();
  const paths = items.map((i) => i.path);
  await installTauriMock(page, {
    ...purgeScanHandlers(items),
    purge: {
      events: cleanStream(paths, 800 * MB),
      result: cleanResponse(paths, 400 * MB, { runId: "purge-run-1", noLanding: paths }),
    },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const receipt = page.locator(".slot-summary");
  await expect(receipt.getByText(/已释放/)).toBeVisible();
  // 有 run_id ≠ 能放回：两个入口都收掉，而不是给一个必然拿到空恢复报告的按钮。
  await expect(receipt.getByRole("button", { name: /撤销清理/ })).toHaveCount(0);
  await expect(page.locator(".toast").getByRole("button", { name: /撤销清理/ })).toHaveCount(0);
  await expect(receipt.getByRole("button", { name: "在访达中恢复" })).toBeVisible();
  const note = page.getByTestId("purge-no-landing-note");
  await expect(note).toContainText("未能记下");
  await expect(note).toContainText("手动放回");
  // 极性锚点：不得反过来承诺能放回，也不得声称文件已被永久删除（GUI 恒走废纸篓）。
  await expect(note).not.toContainText("可一键放回");
  await expect(note).not.toContainText("永久删除");
  expect(await callsFor(page, "undo")).toEqual([]);
});

test("撤销按 run_id 隔离：上一轮在途的 undo 不得被本轮复用，其迟到结果不得写进本轮回执", async ({
  page,
}) => {
  // 竞态形状：第一轮 undo 在飞 → 同一页「再次扫描」→ 又删一次 → 点本轮撤销。缺少 run_id 绑定时
  // `undoPromise ??=` 会把上一轮的 promise 交给本轮（本轮不发 IPC），上一轮的结果还会盖住本轮回执。
  const round1 = devItems();
  const p1 = round1.map((i) => i.path);
  const round2 = [scanItem(`${FAKE_HOME}/code/api/node_modules`, 100 * MB, { category: "Node.js" })];
  const p2 = round2.map((i) => i.path);
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_purge: {
      sequence: [
        { events: scanStream(round1), result: scanResult(round1) },
        { events: scanStream(round2), result: scanResult(round2) },
      ],
    },
    purge: {
      sequence: [
        {
          events: cleanStream(p1, 800 * MB),
          result: cleanResponse(p1, 400 * MB, { runId: "purge-run-1" }),
        },
        {
          events: cleanStream(p2, 100 * MB),
          result: cleanResponse(p2, 100 * MB, { runId: "purge-run-2" }),
        },
      ],
    },
    undo: {
      sequence: [
        { deferred: "undo-round-1", result: restoreReport({ restored: p1 }) }, // 2 项
        { result: restoreReport({ restored: p2 }) }, // 1 项
      ],
    },
  });
  await gotoPurge(page);
  await page.getByRole("button", { name: "开始扫描" }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const receipt = page.locator(".slot-summary");
  await receipt.getByRole("button", { name: /撤销清理/ }).click();
  await expect(receipt.getByRole("button", { name: "撤销中…" })).toBeVisible();

  await page.getByRole("button", { name: "再次扫描" }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  await receipt.getByRole("button", { name: /撤销清理/ }).click();

  // 本轮必须发出属于本轮 run_id 的 undo；复用上一轮 promise 时这里只会有一条调用。
  await expect
    .poll(async () => (await callsFor(page, "undo")).map((c) => c.args.runId))
    .toEqual(["purge-run-1", "purge-run-2"]);
  await expect(receipt).toContainText("已放回 1 项");

  await releaseDeferred(page, "undo-round-1");
  expect((await callsFor(page, "undo")).length).toBe(2);
  await expect(receipt).toContainText("已放回 1 项");
  await expect(receipt).not.toContainText("已放回 2 项");
});
