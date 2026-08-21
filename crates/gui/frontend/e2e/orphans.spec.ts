import { test, expect, type Page } from "@playwright/test";
import { installTauriMock, lastCall, callsFor, releaseDeferred } from "./support/tauri-mock";
import {
  defaultHandlers,
  scanResult,
  scanItem,
  cleanStream,
  cleanResponse,
  restoreReport,
  FAKE_HOME,
  type ScanItem,
  type Handlers,
} from "./support/fixtures";

// 孤儿残留（反向卸载）E2E（plan 028 / R1–R7）。主干：进入即扫→审查（一律未勾选 R2）→
// 勾选删除信任链→回执+run_id 撤销；分支：空态、扫描失败态、隔离（clean 结果不入孤儿删除）。

const MB = 1024 * 1024;

/** 进入「孤儿残留」tab（第五 tab，U4）。 */
async function gotoOrphans(page: Page) {
  await page.goto("/");
  await page.getByRole("button", { name: "孤儿残留" }).click();
}

/** 孤儿候选：核心保证一律 preselect=false，故 selected 显式置 false（含 Safe/Moderate）。 */
function orphanItems(): ScanItem[] {
  return [
    scanItem(`${FAKE_HOME}/Library/Caches/com.gone.app`, 120 * MB, {
      category: "应用残留 (Caches)",
      safety: "Safe",
      selected: false,
    }),
    scanItem(`${FAKE_HOME}/Library/Application Support/com.dead.tool`, 80 * MB, {
      category: "应用残留 (Application Support)",
      safety: "Moderate",
      selected: false,
    }),
  ];
}

function orphanScanHandlers(items = orphanItems()): Handlers {
  return {
    ...defaultHandlers(),
    // 同步查询：无事件流，仅 result（区别于 scan_clean/scan_purge 的流式）。
    scan_orphans: { result: scanResult(items) },
  };
}

test("R1 进入即扫描：切到孤儿 tab 自动调 scan_orphans 并按各项 category 列出候选", async ({ page }) => {
  await installTauriMock(page, orphanScanHandlers());
  await gotoOrphans(page);

  await expect(page.getByText("孤儿残留模式")).toBeVisible();
  const call = await lastCall(page, "scan_orphans");
  expect(call).not.toBeNull();

  await expect(page.getByRole("button", { name: /应用残留 \(Caches\)/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /应用残留 \(Application Support\)/ })).toBeVisible();
});

// #23 权限跳过展示（五入口对齐）：scan_orphans 返回 skipped_no_permission 时，ready 相位
// 出现「因权限跳过 N 项」折叠区，展开列出路径；无跳过项时该区不出现（对照，防恒显）。
test("权限跳过展示：scan_orphans 返回跳过项时 ready 相位可展开列出", async ({ page }) => {
  const skipped = [`${FAKE_HOME}/Library/Containers`, `${FAKE_HOME}/Library/Mail`];
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_orphans: { result: scanResult(orphanItems(), skipped) },
  });
  await gotoOrphans(page);

  const toggle = page.getByRole("button", { name: /因权限跳过 2 项/ });
  await expect(toggle).toBeVisible();
  await toggle.click();
  await expect(page.getByText(`${FAKE_HOME}/Library/Containers`)).toBeVisible();
  await expect(page.getByText(`${FAKE_HOME}/Library/Mail`)).toBeVisible();
});

// skip-fda-guide 计划 U3/R1/R3：共享组件 SkippedNoPermission 的 FDA 引导按钮（覆盖三入口
// Analyze/Orphans/Uninstall 之一即验去重载体）——点击触发 open_fda_settings，且跳过项永不入待删集。
test("权限跳过 FDA 引导：orphans 跳过区『打开磁盘访问权限设置』触发 open_fda_settings 且不污染待删集", async ({ page }) => {
  const skipped = [`${FAKE_HOME}/Library/Containers`];
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_orphans: { result: scanResult(orphanItems(), skipped) },
  });
  await gotoOrphans(page);

  await expect(page.getByRole("button", { name: /因权限跳过 1 项/ })).toBeVisible();
  await page.getByRole("button", { name: "打开磁盘访问权限设置" }).click();
  expect(await lastCall(page, "open_fda_settings")).not.toBeNull();

  // R3：点 FDA 按钮不改待删集——初始零勾选（孤儿一律 preselect=false），删除按钮仍无目标。
  await expect(page.getByRole("button", { name: /移入废纸篓/ })).toBeDisabled();
});

test("权限跳过展示对照：无跳过项时不出现跳过区", async ({ page }) => {
  await installTauriMock(page, orphanScanHandlers());
  await gotoOrphans(page);
  await expect(page.getByRole("button", { name: /应用残留 \(Caches\)/ })).toBeVisible();
  await expect(page.getByText(/因权限跳过/)).toHaveCount(0);
});

test("R2 一律不预选：初始零勾选，删除按钮无可删目标（禁用），手动勾选文案可见", async ({ page }) => {
  await installTauriMock(page, orphanScanHandlers());
  await gotoOrphans(page);

  // 手动勾选文案（KTD2）。
  await expect(page.getByText(/手动勾选/)).toBeVisible();

  // 首屏「可安全释放」= 预选合计 0（无任何项预选，R2）。
  await expect(page.getByText("0 B").first()).toBeVisible();
  // 删除按钮无选中项时禁用。
  await expect(page.getByRole("button", { name: /移入废纸篓/ })).toBeDisabled();
});

test("R4/R5 勾选删除：空口令触发 clean_orphans，回执+撤销吐司，撤销以 run_id 调 undo", async ({ page }) => {
  const items = orphanItems();
  const paths = items.map((i) => i.path);
  await installTauriMock(page, {
    ...orphanScanHandlers(items),
    clean_orphans: {
      events: cleanStream(paths, 200 * MB),
      result: cleanResponse(paths, 200 * MB, { runId: "orphans-run-1" }),
    },
    undo: { result: restoreReport({ restored: paths }) },
  });
  await gotoOrphans(page);

  // 勾选两项（初始全未勾）→ 删除按钮解禁。各项在各自分类下，先展开分类再勾选。
  await page.getByRole("button", { name: /应用残留 \(Caches\)/ }).click();
  await page.getByRole("button", { name: /应用残留 \(Application Support\)/ }).click();
  for (const it of items) {
    await page.getByRole("checkbox", { name: it.path }).check();
  }
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  // 纯 Safe/Moderate：无确认模态，空口令直删。
  await expect(page.getByRole("dialog")).toHaveCount(0);
  const call = await lastCall(page, "clean_orphans");
  expect(call?.args.paths).toEqual(paths);
  expect(call?.args.confirmToken).toBe("");
  expect(call?.args.onEvent).toBe("[Channel]");

  await expect(page.getByText(/已释放/)).toBeVisible();
  await expect(page.getByText(/已移到废纸篓 · 释放/)).toBeVisible();

  // 撤销清理：回执按钮以本次 run_id 调 undo（作用域到摘要区，排除同名吐司按钮）。
  await page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ }).click();
  const undoCall = await lastCall(page, "undo");
  expect(undoCall?.args.runId).toBe("orphans-run-1");
  await expect(page.getByText(/已放回/)).toBeVisible();
});

test("R6 空扫描：无孤儿时显示中性空态，不把 fail-closed 结果解释为确定无残留", async ({ page }) => {
  await installTauriMock(page, orphanScanHandlers([]));
  await gotoOrphans(page);

  await expect(page.getByText("未发现孤儿残留。")).toBeVisible();
  await expect(page.getByText(/已卸载应用未留下/)).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "重新扫描" })).toBeVisible();
});

test("R6 扫描失败：命令 reject 时显示错误态而非冻结/空白", async ({ page }) => {
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_orphans: { error: "扫描孤儿残留失败：~/Library 不可读" },
  });
  await gotoOrphans(page);

  await expect(page.getByRole("alert")).toContainText("扫描孤儿残留失败");
  await expect(page.getByRole("button", { name: "重新扫描" })).toBeVisible();
});

test("R6 删除失败：命令 reject 后显示本次错误，不残留成功回执", async ({ page }) => {
  const [item] = orphanItems();
  await installTauriMock(page, {
    ...orphanScanHandlers([item]),
    clean_orphans: { error: "删除失败：目标被占用" },
  });
  await gotoOrphans(page);

  await page.getByRole("button", { name: /应用残留 \(Caches\)/ }).click();
  await page.getByRole("checkbox", { name: item.path }).check();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  await expect(page.getByRole("alert")).toContainText("清理失败");
  await expect(page.getByRole("alert")).toContainText("目标被占用");
  await expect(page.getByText(/已释放/)).toHaveCount(0);
  await expect(page.getByRole("button", { name: "再次扫描" })).toBeVisible();
});

test("R7 隔离（前端面）：clean 结果不进入孤儿删除；删除只带孤儿扫描的路径", async ({ page }) => {
  const cleanItems = [scanItem("/Library/Caches/sys", 10 * MB, { category: "系统缓存" })];
  const orphans = orphanItems();
  const orphanPaths = orphans.map((i) => i.path);
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_clean: {
      events: [],
      result: scanResult(cleanItems),
    },
    scan_orphans: { result: scanResult(orphans) },
    clean_orphans: {
      events: cleanStream(orphanPaths, 200 * MB),
      result: cleanResponse(orphanPaths, 200 * MB),
    },
  });
  // 先进 Clean（自动扫描），再切孤儿扫描并删除。
  await page.goto("/");
  await expect(page.getByRole("button", { name: /系统缓存/ })).toBeVisible();
  await page.getByRole("button", { name: "孤儿残留" }).click();

  await page.getByRole("button", { name: /应用残留 \(Caches\)/ }).click();
  await page.getByRole("button", { name: /应用残留 \(Application Support\)/ }).click();
  for (const it of orphans) {
    await page.getByRole("checkbox", { name: it.path }).check();
  }
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  // 删除走 clean_orphans 且只带孤儿扫描的路径；clean 命令未被触发。
  const call = await lastCall(page, "clean_orphans");
  expect(call?.args.paths).toEqual(orphanPaths);
  expect(await callsFor(page, "clean")).toEqual([]);
});

test("五 tab 导航：孤儿 tab 可见可切，Cmd+K 面板含孤儿导航命令", async ({ page }) => {
  await installTauriMock(page, orphanScanHandlers());
  await page.goto("/");

  await expect(page.getByRole("button", { name: "孤儿残留" })).toBeVisible();

  // Cmd+K 面板导航到孤儿。
  await page.keyboard.press("Meta+k");
  await page.getByRole("textbox").fill("孤儿");
  await page.getByText("孤儿残留").last().click();
  await expect(page.getByText("孤儿残留模式")).toBeVisible();
});

// ---- 「记录 ≠ 能放回」在孤儿清理路径上的护栏（覆盖补齐轮的残留修复，同 Clean/Purge）----
// `record_run_at` 在一项落点都没捕获到时照样写成功并回一个 run_id（后端 `pick_new_trash_entry`
// 在差集歧义、读不到 `~/.Trash`、stat 落点失败时诚实返回 None），故「有账本行 ≠ 能放回」。

/** 展开两个分类并勾选全部孤儿候选（初始一律未勾，R2）。 */
async function selectAllOrphans(page: Page, items: ScanItem[]) {
  await page.getByRole("button", { name: /应用残留 \(Caches\)/ }).click();
  await page.getByRole("button", { name: /应用残留 \(Application Support\)/ }).click();
  for (const it of items) {
    await page.getByRole("checkbox", { name: it.path }).check();
  }
}

test("R13 账本有行、却一项落点都没记下：回执与吐司都不给撤销入口，如实说明只能手动放回", async ({
  page,
}) => {
  const items = orphanItems();
  const paths = items.map((i) => i.path);
  await installTauriMock(page, {
    ...orphanScanHandlers(items),
    clean_orphans: {
      events: cleanStream(paths, 200 * MB),
      result: cleanResponse(paths, 200 * MB, { runId: "orphans-run-1", noLanding: paths }),
    },
  });
  await gotoOrphans(page);
  await selectAllOrphans(page, items);
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const receipt = page.locator(".slot-summary");
  await expect(receipt.getByText(/已释放/)).toBeVisible();
  // 有 run_id ≠ 能放回：两个入口都收掉，而不是给一个必然拿到空恢复报告的按钮。
  await expect(receipt.getByRole("button", { name: /撤销清理/ })).toHaveCount(0);
  await expect(page.locator(".toast").getByRole("button", { name: /撤销清理/ })).toHaveCount(0);
  await expect(receipt.getByRole("button", { name: "在访达中恢复" })).toBeVisible();
  const note = page.getByTestId("orphans-no-landing-note");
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
  const round1 = orphanItems();
  const p1 = round1.map((i) => i.path);
  const round2 = [round1[0]];
  const p2 = [round1[0].path];
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_orphans: {
      sequence: [{ result: scanResult(round1) }, { result: scanResult(round2) }],
    },
    clean_orphans: {
      sequence: [
        {
          events: cleanStream(p1, 200 * MB),
          result: cleanResponse(p1, 100 * MB, { runId: "orphans-run-1" }),
        },
        {
          events: cleanStream(p2, 120 * MB),
          result: cleanResponse(p2, 120 * MB, { runId: "orphans-run-2" }),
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
  await gotoOrphans(page);
  await selectAllOrphans(page, round1);
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const receipt = page.locator(".slot-summary");
  await receipt.getByRole("button", { name: /撤销清理/ }).click();
  await expect(receipt.getByRole("button", { name: "撤销中…" })).toBeVisible();

  // 第二轮：同一页「再次扫描」→ 只剩一项候选，勾选后再删。
  await page.getByRole("button", { name: "再次扫描" }).click();
  await page.getByRole("button", { name: /应用残留 \(Caches\)/ }).click();
  await page.getByRole("checkbox", { name: p2[0] }).check();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  await receipt.getByRole("button", { name: /撤销清理/ }).click();

  // 本轮必须发出属于本轮 run_id 的 undo；复用上一轮 promise 时这里只会有一条调用。
  await expect
    .poll(async () => (await callsFor(page, "undo")).map((c) => c.args.runId))
    .toEqual(["orphans-run-1", "orphans-run-2"]);
  await expect(receipt).toContainText("已放回 1 项");

  await releaseDeferred(page, "undo-round-1");
  expect((await callsFor(page, "undo")).length).toBe(2);
  await expect(receipt).toContainText("已放回 1 项");
  await expect(receipt).not.toContainText("已放回 2 项");
});
