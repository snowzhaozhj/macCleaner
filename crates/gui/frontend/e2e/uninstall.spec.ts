import { test, expect, type Page } from "@playwright/test";
import { installTauriMock, lastCall, callsFor, releaseDeferred } from "./support/tauri-mock";
import {
  defaultHandlers,
  appInfo,
  scanItem,
  scanResult,
  cleanStream,
  cleanResponse,
  restoreReport,
  type Handlers,
} from "./support/fixtures";
import { CATEGORY_APP_BUNDLE } from "../src/lib/categories";
import type { AppInfo, ScanItem } from "../src/lib/ipc";

// move 7 第二段 Uninstall E2E（plan 021 / AE1–AE10）。两阶段：列应用→选应用解析残留→删除信任链。
// 关键分支：搜索过滤/零命中、扫描失败、残留预选与降级、纯 Safe 直删、删后剪树、隔离、布局。
// U6 追加：回执一键撤销（run_id 锚点）、撤销后以**重扫**为准恢复列表、本体是否回位的判读。

const MB = 1024 * 1024;

/** 进入「卸载」tab（四 tab 导航，U5）。 */
async function gotoUninstall(page: Page) {
  await page.goto("/");
  await page.getByRole("button", { name: "卸载", exact: true }).click();
}

const SAFARI = appInfo("Safari", 300 * MB, {
  path: "/Applications/Safari.app",
  bundle_id: "com.apple.Safari",
});
const NOTES = appInfo("Notes", 80 * MB, {
  path: "/Applications/Notes.app",
  bundle_id: "com.apple.Notes",
});

/**
 * 一条 app + 残留合成的 resolve_leftovers 结果（bundle 在前，残留在后）。
 *
 * 本体项的分类用 `CATEGORY_APP_BUNDLE`（镜像核心层常量）——前端就是按这个锚点认本体的
 * （撤销回执判本体回位、删后剪列表），夹具写别的串等于测了一个后端不会产生的形状。
 */
function leftoversFor(app: AppInfo, opts: { safeLeftover?: number; userData?: number } = {}): ScanItem[] {
  const items: ScanItem[] = [
    scanItem(app.path, app.size, { category: CATEGORY_APP_BUNDLE }),
  ];
  if (opts.safeLeftover) {
    items.push(scanItem(`~/Library/Caches/${app.bundle_id}`, opts.safeLeftover, { category: "应用残留 (Caches)" }));
  }
  if (opts.userData) {
    // 用户数据残留：Moderate + 不预选 + 证据（对齐 find_leftovers 的 D3 语义）。
    items.push(
      scanItem(`~/Library/Application Support/${app.bundle_id}`, opts.userData, {
        category: "应用残留 (Application Support)",
        safety: "Moderate",
        selected: false,
        impact: "可能含应用数据（数据库、缓存的文档/草稿、存档等）",
        recovery: "默认移入废纸篓可找回",
      }),
    );
  }
  return items;
}

function uninstallHandlers(apps: AppInfo[]): Handlers {
  return { ...defaultHandlers(), scan_uninstall: { result: apps } };
}

test("AE1 进入卸载 tab：scan_uninstall 触发，应用按体积降序展示", async ({ page }) => {
  await installTauriMock(page, uninstallHandlers([NOTES, SAFARI]));
  await gotoUninstall(page);

  expect(await lastCall(page, "scan_uninstall")).not.toBeNull();
  await expect(page.getByRole("button", { name: /Safari/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Notes/ })).toBeVisible();
  await expect(page.getByText("2 个")).toBeVisible();
  // 体积降序：Safari(300) 行在 Notes(80) 行之前。
  const rows = page.locator("ul.apps .app-name");
  await expect(rows.nth(0)).toHaveText("Safari");
  await expect(rows.nth(1)).toHaveText("Notes");
});

test("AE2 搜索过滤：按名称大小写不敏感命中，清空恢复；零命中显示无匹配空态", async ({ page }) => {
  await installTauriMock(page, uninstallHandlers([SAFARI, NOTES]));
  await gotoUninstall(page);

  await page.getByRole("searchbox", { name: "搜索应用" }).fill("SAFARI");
  await expect(page.getByRole("button", { name: /Safari/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Notes/ })).toHaveCount(0);

  await page.getByRole("searchbox", { name: "搜索应用" }).fill("xyzzy");
  await expect(page.getByText(/没有匹配「xyzzy」的应用/)).toBeVisible();

  await page.getByRole("searchbox", { name: "搜索应用" }).fill("");
  await expect(page.getByRole("button", { name: /Notes/ })).toBeVisible();
});

test("AE8 扫描失败：listError 显示错误横幅、UI 不冻结、可重扫", async ({ page }) => {
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_uninstall: { error: "无法读取应用目录：/Applications: 权限不足" },
  });
  await gotoUninstall(page);

  await expect(page.getByRole("alert")).toContainText("权限不足");
  await expect(page.getByRole("button", { name: "重新扫描应用" })).toBeVisible();
});

test("AE3 选应用解析残留：resolve_leftovers 带 bundle_id，用户数据残留不预选", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB, userData: 30 * MB });
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();

  const call = await lastCall(page, "resolve_leftovers");
  expect(call?.args.appPath).toBe(SAFARI.path);
  expect(call?.args.bundleId).toBe(SAFARI.bundle_id);

  // 残留类目可见；预选合计 = 应用本体 300 + Caches 50 = 350 MiB（Application Support 30 未预选）。
  await expect(page.getByRole("button", { name: /应用残留 \(Application Support\)/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /移入废纸篓 · 释放 350 MiB/ })).toBeVisible();
});

// #23 权限跳过展示（五入口对齐）：resolve_leftovers 返回 skipped_no_permission 时，review
// 相位出现「因权限跳过 N 项」折叠区并可展开（KTD5：跳过挂 review 相位而非 list 相位）。
test("权限跳过展示：resolve_leftovers 返回跳过项时 review 相位可展开列出", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const skipped = ["/Users/test/Library/Containers"];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items, skipped) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();

  const toggle = page.getByRole("button", { name: /因权限跳过 1 项/ });
  await expect(toggle).toBeVisible();
  await toggle.click();
  await expect(page.getByText("/Users/test/Library/Containers")).toBeVisible();
});

test("权限跳过状态隔离：切换应用后空结果清除旧提示", async ({ page }) => {
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI, NOTES]),
    resolve_leftovers: {
      sequence: [
        { result: scanResult(leftoversFor(SAFARI), ["/Users/test/Library/Containers"]) },
        { result: scanResult(leftoversFor(NOTES)) },
      ],
    },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await expect(page.getByRole("button", { name: /因权限跳过 1 项/ })).toBeVisible();

  await page.getByRole("button", { name: "返回列表" }).click();
  await page.getByRole("button", { name: /Notes/ }).click();
  await expect(page.getByText(/因权限跳过/)).toHaveCount(0);
});

test("AE4 无 bundle_id：仅 app 本体，明示「未能解析残留」", async ({ page }) => {
  const noBundle = appInfo("Legacy", 40 * MB, { path: "/Applications/Legacy.app", bundle_id: null });
  await installTauriMock(page, {
    ...uninstallHandlers([noBundle]),
    resolve_leftovers: { result: scanResult(leftoversFor(noBundle)) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Legacy/ }).click();

  const call = await lastCall(page, "resolve_leftovers");
  expect(call?.args.bundleId).toBeNull();
  await expect(page.getByText(/未能解析残留/)).toBeVisible();
});

test("AE10 有 bundle_id 但零残留：明示「未发现残留」（措辞区别于未能解析）", async ({ page }) => {
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(leftoversFor(SAFARI)) }, // 仅 app 本体，无残留
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();

  await expect(page.getByText(/未发现残留，仅移除应用本体/)).toBeVisible();
  await expect(page.getByText(/未能解析残留/)).toHaveCount(0);
});

test("reviewError：resolve_leftovers 失败显示错误并可返回列表", async ({ page }) => {
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { error: "解析残留失败" },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();

  await expect(page.getByRole("alert")).toContainText("解析残留失败");
  await expect(page.getByRole("button", { name: "返回列表" })).toBeVisible();
});

test("AE5/AE7 纯 Safe 删除：无模态，uninstall 空口令触发，回执+撤销吐司", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const paths = [SAFARI.path, `~/Library/Caches/${SAFARI.bundle_id}`];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1" }),
    },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  await expect(page.getByRole("dialog")).toHaveCount(0);
  const call = await lastCall(page, "uninstall");
  expect(call?.args.paths).toEqual(paths);
  expect(call?.args.confirmToken).toBe("");
  await expect(page.getByText(/已释放/)).toBeVisible();
  // 按文案定位 toast 而非 role=status：接上真撤销后回执的播报区也是 role=status，
  // 按角色取会命中两个元素（strict mode 违例）。
  await expect(page.getByText(/已移到废纸篓 · 释放/)).toBeVisible();

  // U6/R20：回执带真一键撤销（作用域到摘要区）。
  await expect(page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ })).toBeVisible();
  // toast 刻意不接真撤销（本体回位那句结论只在回执里），故它仍是开 Finder 的手动路径。
  await page.getByRole("button", { name: "在访达中恢复" }).first().click();
  expect(await lastCall(page, "open_trash")).not.toBeNull();
  // 只点了 Finder，没点撤销 → 不得有 undo IPC（撤销必须是显式动作）。
  expect(await callsFor(page, "undo")).toEqual([]);
});

test("R5 run_id 为空：无可撤销目标时不渲染撤销入口，只留访达手动放回", async ({ page }) => {
  // 空 run_id 同时表示「无成功项」与「写账本失败」，本轮显式接受这个歧义：两者对用户的
  // 后果相同——没有一键撤销可用。前端唯一正确反应是不显示那个按钮，而不是显示一个必然失败的。
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const paths = [SAFARI.path, `~/Library/Caches/${SAFARI.bundle_id}`];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      result: cleanResponse(paths, 175 * MB, { runId: null }),
    },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  await expect(page.getByText(/已释放/)).toBeVisible();
  await expect(page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ })).toHaveCount(0);
  await expect(page.locator(".slot-summary")).toContainText("文件在废纸篓中可恢复");
  expect(await callsFor(page, "undo")).toEqual([]);
});

// ---- 「记录 ≠ 能放回」：账本行存在但落点未捕获（评审 #1 / R13）----
//
// 后端 `pick_new_trash_entry` 在差集歧义（并发进程同时往废纸篓丢东西）、读不到 `~/.Trash`、
// stat 落点失败三种情形下诚实返回 None，而 `record_run_at` 照样写成功并回一个 `run_id`。
// 于是「账本有这一行、却一项落点都没记下」是后端会真实产生的组合：项已在废纸篓，账本里
// 没有映射可命中。只看 `run_id` 的撤销入口在这里会给出一个必然拿到空恢复报告的按钮。
//
// 两条成对：全未捕获必须**收掉**按钮，部分未捕获必须**保留**按钮——否则「一刀切隐藏」
// 同样能让第一条变绿，而那会把一条真实可用的恢复路径也拿走。

test("R13 账本有行、却一项落点都没记下：不给撤销入口，如实说明只能手动放回", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const paths = [SAFARI.path, `~/Library/Caches/${SAFARI.bundle_id}`];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      // 记账成功（run_id 非空），但两项落点都没捕获到。
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1", noLanding: paths }),
    },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const summary = page.locator(".slot-summary");
  await expect(summary.getByText(/已释放/)).toBeVisible();
  // 有 run_id ≠ 能放回：撤销入口必须消失，而不是显示一个点下去只拿到空报告的按钮。
  await expect(summary.getByRole("button", { name: /撤销清理/ })).toHaveCount(0);
  // 按钮消失不等于没有出路：访达手动放回仍在，且多一句「为什么没有一键撤销」。
  await expect(summary).toContainText("文件在废纸篓中可恢复");
  await expect(summary.getByRole("button", { name: "在访达中恢复" })).toBeVisible();
  const note = page.getByTestId("uninstall-no-landing-note");
  await expect(note).toContainText("未能记下");
  await expect(note).toContainText("手动放回");
  // 极性锚点：这句话不得反过来承诺能放回，也不得声称文件已被永久删除（GUI 恒走废纸篓）。
  await expect(note).not.toContainText("可一键放回");
  await expect(note).not.toContainText("永久删除");
  // 全程不得发出 undo（没有可命中的映射，发了只是空转并让用户以为放回过）。
  expect(await callsFor(page, "undo")).toEqual([]);
});

test("部分未捕获落点：撤销入口保留（仍能放回捕获到的那些项），且不出现「未记下落点」那句话", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const cachePath = `~/Library/Caches/${SAFARI.bundle_id}`;
  const paths = [SAFARI.path, cachePath];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI, NOTES]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      // 本体捕获到落点，缓存那项没捕获到 → 撤销能放回本体，界面不该把它一并藏掉。
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1", noLanding: [cachePath] }),
    },
    undo: { result: restoreReport({ restored: [SAFARI.path] }) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const summary = page.locator(".slot-summary");
  await expect(page.getByTestId("uninstall-no-landing-note")).toHaveCount(0);
  await summary.getByRole("button", { name: /撤销清理/ }).click();
  expect((await lastCall(page, "undo"))?.args.runId).toBe("uninstall-run-1");
  await expect(summary).toContainText("已放回 1 项");
  await expect(summary).toContainText("应用本体已回到原址");
});

test("评审 #2 撤销按 run_id 隔离：上一轮在途的 undo 不得被本轮复用，其迟到结果不得写进本轮回执", async ({ page }) => {
  // 竞态形状：A 的 undo IPC 在飞 → 离开回执 → 清理 B → 点 B 的「撤销清理」。
  // 缺少 run_id 绑定时 `undoPromise ??=` 会把 A 的 promise 交给 B（B 根本不发 IPC），
  // A 返回后还会把 A 的结果写进共享回执并触发 A 那一轮的重扫。
  const safariPaths = [SAFARI.path, `~/Library/Caches/${SAFARI.bundle_id}`];
  const notesPaths = [NOTES.path];
  await installTauriMock(page, {
    ...defaultHandlers(),
    // 非 sequence：进入 tab 一次 + 撤销成功后重扫，次数本身由下面显式断言。
    scan_uninstall: { result: [SAFARI, NOTES] },
    resolve_leftovers: {
      sequence: [
        { result: scanResult(leftoversFor(SAFARI, { safeLeftover: 50 * MB })) },
        { result: scanResult(leftoversFor(NOTES)) },
      ],
    },
    uninstall: {
      sequence: [
        {
          events: cleanStream(safariPaths, 350 * MB),
          result: cleanResponse(safariPaths, 175 * MB, { runId: "uninstall-run-1" }),
        },
        {
          events: cleanStream(notesPaths, 80 * MB),
          result: cleanResponse(notesPaths, 80 * MB, { runId: "uninstall-run-2" }),
        },
      ],
    },
    undo: {
      sequence: [
        // A 的撤销悬在半空（deferred），用户在它返回前就开始了下一轮清理。
        { deferred: "undo-safari", result: restoreReport({ restored: safariPaths }) }, // 2 项
        { result: restoreReport({ restored: notesPaths }) }, // 1 项
      ],
    },
  });
  await gotoUninstall(page);

  // 第一轮：卸载 Safari 并点撤销，让它停在在途状态。
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  const summary = page.locator(".slot-summary");
  await summary.getByRole("button", { name: /撤销清理/ }).click();
  await expect(summary.getByRole("button", { name: "撤销中…" })).toBeVisible();

  // 第二轮：离开回执，卸载 Notes，再点本轮的撤销。
  await page.getByRole("button", { name: "返回应用列表" }).click();
  await page.getByRole("button", { name: /Notes/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  await summary.getByRole("button", { name: /撤销清理/ }).click();

  // 本轮必须发出**属于本轮 run_id** 的 undo；复用上一轮 promise 时这里只会有一条调用。
  await expect
    .poll(async () => (await callsFor(page, "undo")).map((c) => c.args.runId))
    .toEqual(["uninstall-run-1", "uninstall-run-2"]);
  await expect(summary).toContainText("已放回 1 项");

  // 释放 A 的迟到响应。await 一次往返即保证它的 continuation（微任务）已跑完。
  await releaseDeferred(page, "undo-safari");
  expect((await callsFor(page, "undo")).length).toBe(2);
  // A 的 2 项结果绝不能覆盖本轮回执的 1 项。
  await expect(summary).toContainText("已放回 1 项");
  await expect(summary).not.toContainText("已放回 2 项");
  // 也不得触发 A 那一轮的重扫：只有本轮撤销那一次（外加进入 tab 那一次）。
  expect((await callsFor(page, "scan_uninstall")).length).toBe(2);
});

test("AE10/R22 撤销成功：以 run_id 调 undo，随后**重扫**应用，被放回的应用重回列表", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const cachePath = `~/Library/Caches/${SAFARI.bundle_id}`;
  const paths = [SAFARI.path, cachePath];
  await installTauriMock(page, {
    ...defaultHandlers(),
    // 两次 scan_uninstall：进入 tab 一次，撤销成功后重扫一次（磁盘上 Safari 已回来）。
    scan_uninstall: {
      sequence: [{ result: [SAFARI, NOTES] }, { result: [SAFARI, NOTES] }],
    },
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1" }),
    },
    undo: { result: restoreReport({ restored: paths }) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  await page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ }).click();
  const undoCall = await lastCall(page, "undo");
  expect(undoCall?.args.runId).toBe("uninstall-run-1");
  await expect(page.getByText("已放回 2 项")).toBeVisible();
  // R30：本体回位这句结论必须能读出来，且不得升级成「应用已完整恢复」。
  await expect(page.locator(".slot-summary")).toContainText("应用本体已回到原址");
  await expect(page.getByText(/应用已完整恢复/)).toHaveCount(0);

  // KTD7：列表恢复的数据源是重扫（第二次 scan_uninstall），不是手工塞回一条。
  expect((await callsFor(page, "scan_uninstall")).length).toBe(2);
  await page.getByRole("button", { name: "返回应用列表" }).click();
  await expect(page.getByRole("button", { name: /Safari/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Notes/ })).toBeVisible();
});

test("AE18 本体留在废纸篓、残留全部放回：回执读出本体未回位，列表只恢复真回来的东西", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const cachePath = `~/Library/Caches/${SAFARI.bundle_id}`;
  const paths = [SAFARI.path, cachePath];
  await installTauriMock(page, {
    ...defaultHandlers(),
    // 重扫返回的磁盘事实：Safari 没回来（原址被别的东西占着），只有 Notes 在装。
    scan_uninstall: {
      sequence: [{ result: [SAFARI, NOTES] }, { result: [NOTES] }],
    },
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1" }),
    },
    // 残留放回成功，本体因原址被占跳过——「已放回 1 项」全对，但应用并没有复原。
    undo: { result: restoreReport({ restored: [cachePath], skipped: [SAFARI.path] }) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  await page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ }).click();

  const summary = page.locator(".slot-summary");
  await expect(summary).toContainText("应用本体未回到原址");
  await expect(summary).toContainText("原位置已被占用");
  // 极性成对：不得出现"回位"表述，也不得出现"完整恢复"这种越权承诺。
  await expect(page.getByText(/应用本体已回到原址/)).toHaveCount(0);
  await expect(page.getByText(/应用已完整恢复/)).toHaveCount(0);

  // R22：列表以磁盘为准——Safari 没回来就不该出现（拿账本的成功删除路径回滚才会让它出现）。
  await page.getByRole("button", { name: "返回应用列表" }).click();
  await expect(page.getByRole("button", { name: /Notes/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Safari/ })).toHaveCount(0);
});

test("AE9 删后剪树：返回列表后已卸载应用被剔除", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const paths = [SAFARI.path, `~/Library/Caches/${SAFARI.bundle_id}`];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI, NOTES]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1" }),
    },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  await page.getByRole("button", { name: "返回应用列表" }).click();

  // Safari 已卸载被剔除；Notes 仍在。
  await expect(page.getByRole("button", { name: /Notes/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /Safari/ })).toHaveCount(0);
});

test("AE6 隔离（前端面）：uninstall 只带残留审查结果的路径，不触发 clean/purge", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const paths = [SAFARI.path, `~/Library/Caches/${SAFARI.bundle_id}`];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: {
      events: cleanStream(paths, 350 * MB),
      result: cleanResponse(paths, 175 * MB, { runId: "uninstall-run-1" }),
    },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  const call = await lastCall(page, "uninstall");
  expect(call?.args.paths).toEqual(paths);
  expect(await callsFor(page, "clean")).toEqual([]);
  expect(await callsFor(page, "purge")).toEqual([]);
});

test("删除 reject：done 相位诚实报错、不残留上次成功回执，应用不被剔除", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI, NOTES]),
    resolve_leftovers: { result: scanResult(items) },
    uninstall: { error: "删除失败：目标被占用" },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  // done 相位显示失败横幅，不显示「已释放」成功回执。
  await expect(page.getByRole("alert")).toContainText("卸载失败");
  await expect(page.getByText(/已释放/)).toHaveCount(0);

  // 返回列表：Safari 未被剔除（删除失败，仍在装）。
  await page.getByRole("button", { name: "返回应用列表" }).click();
  await expect(page.getByRole("button", { name: /Safari/ })).toBeVisible();
});

test("部分失败：本体删除失败但残留成功时应用不被剔除（prune 只认本体删除）", async ({ page }) => {
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  const cachePath = `~/Library/Caches/${SAFARI.bundle_id}`;
  const paths = [SAFARI.path, cachePath];
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI, NOTES]),
    resolve_leftovers: { result: scanResult(items) },
    // 本体 .app 删除失败，仅缓存成功：success_count>0 但本体仍在。
    uninstall: {
      events: cleanStream([cachePath], 50 * MB, [cachePath]),
      result: cleanResponse(paths, 50 * MB, { fail: [SAFARI.path], runId: "uninstall-run-1" }),
    },
    undo: { result: restoreReport({ restored: [cachePath] }) },
  });
  await gotoUninstall(page);
  await page.getByRole("button", { name: /Safari/ }).click();
  await page.getByRole("button", { name: /移入废纸篓/ }).click();

  // 本体压根没被删掉 → 撤销回执不该谈本体是否"回位"（它从未离开原址），R30 的 not_applicable 档。
  await page.locator(".slot-summary").getByRole("button", { name: /撤销清理/ }).click();
  await expect(page.getByText("已放回 1 项")).toBeVisible();
  await expect(page.getByText(/应用本体已回到原址/)).toHaveCount(0);
  await expect(page.getByText(/应用本体未回到原址/)).toHaveCount(0);

  await page.getByRole("button", { name: "返回应用列表" }).click();
  // 本体未删成功 → Safari 仍在列表（不能因删了缓存就误藏未卸载的应用）。
  await expect(page.getByRole("button", { name: /Safari/ })).toBeVisible();
});

test("四 tab 导航：卸载 tab 可切换，进入应用列表态，不串扰其它 tab", async ({ page }) => {
  await installTauriMock(page, uninstallHandlers([SAFARI]));
  await page.goto("/");

  await expect(page.getByRole("button", { name: "清理", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "开发清理" })).toBeVisible();
  await expect(page.getByRole("button", { name: "卸载", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "分析" })).toBeVisible();

  await page.getByRole("button", { name: "卸载", exact: true }).click();
  await expect(page.getByText("卸载模式")).toBeVisible();
  await expect(page.getByRole("button", { name: /Safari/ })).toBeVisible();
});

test("720×520 最小窗口：四 tab 与卸载操作可见可点、无横向滚动", async ({ page }) => {
  await page.setViewportSize({ width: 720, height: 520 });
  const items = leftoversFor(SAFARI, { safeLeftover: 50 * MB });
  await installTauriMock(page, {
    ...uninstallHandlers([SAFARI]),
    resolve_leftovers: { result: scanResult(items) },
  });
  await gotoUninstall(page);

  await expect(page.getByRole("button", { name: "卸载", exact: true })).toBeVisible();
  await expect(page.getByRole("searchbox", { name: "搜索应用" })).toBeVisible();
  await page.getByRole("button", { name: /Safari/ }).click();
  await expect(page.getByRole("button", { name: /移入废纸篓/ })).toBeVisible();

  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth > document.documentElement.clientWidth,
  );
  expect(overflow).toBe(false);
});
