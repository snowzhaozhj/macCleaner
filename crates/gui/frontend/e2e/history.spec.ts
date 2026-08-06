import { test, expect, type Page } from "@playwright/test";
import { installTauriMock, callsFor, lastCall, releaseDeferred } from "./support/tauri-mock";
import {
  cleanResponse,
  cleanStream,
  defaultHandlers,
  historyListing,
  historySummary,
  probeSummary,
  restoreReport,
  scanItem,
  scanResult,
  scanStream,
  type Handlers,
} from "./support/fixtures";

/**
 * 清理历史面 E2E（U5 只读列表 + U5b 展开探测与逐行撤销）。
 *
 * 列表侧覆盖 AE1（倒序）、AE6（空态非错误）、AE7（坏行如实告知）、AE9（截断显式披露）、
 * AE13（声明覆盖范围）、R3（不轮询 + 显式刷新）、R12（数字自洽）、KTD3（首屏不阻塞于探测）。
 *
 * 撤销侧覆盖 AE2（撤销主干）、AE3/AE10（已放回原处 vs 缓存重建的极性）、AE4（无落点）、
 * AE5（跨 tab 陈旧读取，KTD4 的支点）、AE11（同址跨 run 后果）、AE12（探测—撤销落差）、
 * R7（三类计数分列）、R8（只发一次）、R8b（逐行独立）、R11（不暗示永久删除可撤销）。
 */

const MB = 1024 * 1024;

async function gotoHistory(page: Page) {
  await page.goto("/");
  await page.getByRole("button", { name: "历史", exact: true }).click();
}

function historyHandlers(over: Partial<Handlers> = {}): Handlers {
  return { ...defaultHandlers(), ...over };
}

/** 三条记录：2 clean + 1 purge，时间递增（账本按写入顺序，故最后一条最新）。 */
function threeEntries() {
  return [
    historySummary("run-newest", {
      timestamp: 1_700_003_600,
      command: "purge",
      categories: [{ name: "node_modules", size: 300 * MB, count: 12 }],
    }),
    historySummary("run-middle", {
      timestamp: 1_700_000_000,
      command: "clean",
      categories: [{ name: "系统缓存", size: 200 * MB, count: 8 }],
    }),
    historySummary("run-oldest", {
      timestamp: 1_699_900_000,
      command: "clean",
      categories: [{ name: "日志", size: 100 * MB, count: 4 }],
    }),
  ];
}

test("AE1 倒序列出账本记录，每行呈现相对时间/类型/释放量/项数", async ({ page }) => {
  // 后端已倒序返回（list_from_ledger 的契约），界面按此顺序渲染。
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(threeEntries()) } }),
  );
  await gotoHistory(page);

  const rows = page.locator(".row");
  await expect(rows).toHaveCount(3);

  // 最新在最上（断言顺序，不只断言"都出现了"）。
  await expect(rows.nth(0)).toContainText("purge");
  await expect(rows.nth(0)).toContainText("12 项");
  await expect(rows.nth(1)).toContainText("clean");
  await expect(rows.nth(1)).toContainText("8 项");
  await expect(rows.nth(2)).toContainText("4 项");

  // 分类构成可见。
  await expect(rows.nth(0)).toContainText("node_modules");
  await expect(rows.nth(1)).toContainText("系统缓存");
});

test("AE6/R2 空账本呈现空状态，不呈现为错误", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing([]) } }),
  );
  await gotoHistory(page);

  await expect(page.getByText("暂无清理记录。")).toBeVisible();
  // 极性锚点：空态不得是错误态。
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.locator(".row")).toHaveCount(0);
});

test("AE13/R2 空状态与列表头声明覆盖范围，不作会被 TUI 用户证伪的承诺", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing([]) } }),
  );
  await gotoHistory(page);

  // 该出现的：明确说清范围（命令行 + 桌面端；TUI 不写账本）。
  const scope = page.locator(".scope");
  await expect(scope).toContainText("命令行");
  await expect(scope).toContainText("终端界面");
  await expect(scope).toContainText("不写入账本");

  // **不该出现的反义表述**：一句笼统的「所有清理都会记录」会被以 TUI 为主的用户证伪。
  // 只断言含「命令行」挡不住这种反转，故同时压不该出现的话。
  const body = page.locator(".shell-route");
  await expect(body).not.toContainText("所有清理");
  await expect(body).not.toContainText("每次清理都会");
});

test("AE7/R4 账本有坏行时如实告知跳过几行，其余记录正常显示", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(threeEntries(), { skippedLines: 2 }) },
    }),
  );
  await gotoHistory(page);

  await expect(page.locator(".warn")).toContainText("2 行无法解析");
  // 不是"因为有坏行就整本丢掉"：其余记录照常。
  await expect(page.locator(".row")).toHaveCount(3);
});

test("R4 无坏行时不显示跳过提示（不虚报）", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(threeEntries()) } }),
  );
  await gotoHistory(page);

  await expect(page.locator(".row")).toHaveCount(3);
  await expect(page.locator(".warn")).toHaveCount(0);
});

test("AE9/R12 截断被显式告知总数，不静默", async ({ page }) => {
  // 账本共 250 次，只回最新 3 条。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(threeEntries(), { totalMatched: 250 }) },
    }),
  );
  await gotoHistory(page);

  // **断言告知文案含总数**，而非只断言列表长度——只断长度分不清
  // 「截断了并告知」与「截断了但没说」。
  const head = page.locator(".head");
  await expect(head).toContainText("250");
  await expect(head).toContainText("仅显示最新");
  await expect(page.locator(".row")).toHaveCount(3);
});

test("R12 未截断时不虚报截断文案", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(threeEntries()) } }),
  );
  await gotoHistory(page);

  await expect(page.locator(".head")).not.toContainText("仅显示最新");
});

test("R12 列表合计 == 各行释放量之和，且行内分类小计与该行释放量自洽", async ({ page }) => {
  // 夹具的 freed 由 categories 之和派生（fixtures 的自洽约定），故这条断言压的是
  // 界面的加总逻辑，不是夹具的巧合。
  const entries = [
    historySummary("a", {
      timestamp: 1_700_000_000,
      categories: [
        { name: "系统缓存", size: 100 * MB, count: 2 },
        { name: "日志", size: 50 * MB, count: 1 },
      ],
    }),
    historySummary("b", {
      timestamp: 1_699_000_000,
      categories: [{ name: "浏览器缓存", size: 25 * MB, count: 3 }],
    }),
  ];
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(entries) } }),
  );
  await gotoHistory(page);

  // 合计 = 150 + 25 = 175 MiB；项数 = 3 + 3 = 6。
  // 单位是 MiB（二进制）——formatBytes 用 1024 进制，见 format.ts:19。
  const head = page.locator(".head");
  await expect(head).toContainText("175 MiB");
  await expect(head).toContainText("6 项");
  await expect(head).toContainText("2 次清理");

  // 行内：a 行释放量 150 MiB，两个分类小计 100 + 50 与之相符。
  // 小数位随量级变化（formatBytes：>=100 取 0 位、>=10 取 1 位），故 50 显示为 "50.0"。
  const rowA = page.locator(".row").nth(0);
  await expect(rowA).toContainText("150 MiB");
  await expect(rowA).toContainText("系统缓存 100 MiB");
  await expect(rowA).toContainText("日志 50.0 MiB");
});

test("R3 进入路由只拉一次、不轮询；点刷新才重拉", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(threeEntries()) } }),
  );
  await gotoHistory(page);
  await expect(page.locator(".row")).toHaveCount(3);

  expect(await callsFor(page, "list_history")).toHaveLength(1);

  // 等一段明显长于任何合理轮询间隔的时间，调用次数必须仍是 1。
  await page.waitForTimeout(1200);
  expect(await callsFor(page, "list_history")).toHaveLength(1);

  await page.getByRole("button", { name: "刷新" }).click();
  await expect
    .poll(async () => (await callsFor(page, "list_history")).length)
    .toBe(2);
});

test("R3 列表头标注数据时刻与账本路径（快照语义可见）", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: {
        result: historyListing(threeEntries(), {
          ledgerPath: "/Users/tester/.local/state/maccleaner/history.jsonl",
        }),
      },
    }),
  );
  await gotoHistory(page);

  const meta = page.locator(".meta");
  await expect(meta).toContainText("快照");
  await expect(meta).toContainText(".local/state/maccleaner/history.jsonl");
});

test("R6/AE4 无落点映射的记录陈述可证事实，不承诺废纸篓里还在", async ({ page }) => {
  const entries = [
    historySummary("no-mapping", {
      timestamp: 1_700_000_000,
      restorableTotal: 0,
      categories: [{ name: "系统缓存", size: 10 * MB, count: 1 }],
    }),
  ];
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(entries) } }),
  );
  await gotoHistory(page);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("无确定性落点记录");

  // **不得承诺放回**：--permanent 删除同样写账本且 restorable 为空，与「Trash 但落点
  // 未捕获」在账本上不可区分。承诺"到废纸篓即可放回"就是在对永久删除撒谎。
  await expect(row).not.toContainText("即可放回");
  await expect(row).not.toContainText("可以放回");
  await expect(row).not.toContainText("到废纸篓恢复");
});

test("KTD3 首屏渲染不阻塞于探测：probe_run 全部悬挂时列表静态字段已完整渲染", async ({ page }) => {
  // 锁「不阻塞」而非「不发」——后者锁的是实现手段，会挡住"可视行异步探测"这个正确做法。
  //
  // 每行的探测各给一个独立 deferred id：mock 对同 id 的第二次调用会抛
  // "Duplicate deferred id"，那样测到的就是 mock 的限制而非产品行为。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(threeEntries()) },
      probe_run: {
        sequence: [
          { deferred: "probe-hang-1", result: probeSummary({ restored: 5 }) },
          { deferred: "probe-hang-2", result: probeSummary({ restored: 5 }) },
          { deferred: "probe-hang-3", result: probeSummary({ restored: 5 }) },
        ],
      },
    }),
  );
  await gotoHistory(page);

  // 三行探测全部悬在途中，账本静态事实仍必须完整在屏。
  const rows = page.locator(".row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("purge");
  await expect(rows.nth(0)).toContainText("12 项");
  await expect(page.locator(".head")).toContainText("600 MiB");

  // 确认探测确实已发出（否则这条用例可能因"根本没探测"而空过）。
  expect((await callsFor(page, "probe_run")).length).toBeGreaterThan(0);

  // 放行一条：静态字段不受影响，该行转为可撤销。
  await releaseDeferred(page, "probe-hang-1");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("可放回 5 项");
});

test("R1 读取账本失败时显式报错，不伪装成空态", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { error: "账本读取失败：权限不足" } }),
  );
  await gotoHistory(page);

  await expect(page.getByRole("alert")).toContainText("读取清理账本失败");
  // 极性锚点：错误态不得显示成"暂无记录"（那会让用户以为自己没清理过）。
  await expect(page.getByText("暂无清理记录。")).toHaveCount(0);
});

test("导航：命令面板可进历史面，导航栏共 6 个 tab", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(threeEntries()) } }),
  );
  await page.goto("/");

  // 用 toHaveCount 而非逐个点名：既有 command-palette.spec.ts 只点名四个，
  // Orphans 已经漏在断言外，别再加一个漏网的。
  const nav = page.getByRole("navigation", { name: "功能切换" });
  await expect(nav.getByRole("button")).toHaveCount(6);

  await page.keyboard.press("Meta+k");
  await page.getByRole("option", { name: "历史" }).click();
  await expect(page.getByText("历史模式")).toBeVisible();
  await expect(page.locator(".row")).toHaveCount(3);
});

// ---- U5b：展开探测与逐行撤销（R5–R11 / R8b / AE2、AE3、AE5、AE8、AE10–AE12）----

/** 展开第 n 行（0 起）。 */
async function expandRow(page: Page, n: number) {
  await page.locator(".row-head").nth(n).click();
}

/** 单条可撤销记录的常用夹具。 */
function oneRestorableEntry(runId = "run-1") {
  return [
    historySummary(runId, {
      timestamp: 1_700_000_000,
      categories: [{ name: "系统缓存", size: 100 * MB, count: 5 }],
      restorableTotal: 5,
    }),
  ];
}

test("AE2 展开→探测报可放回→点撤销→调 undo 带正确 run_id→转已撤销态", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry("run-target")) },
      probe_run: { result: probeSummary({ restored: 5 }) },
      undo: { result: restoreReport({ restored: ["/cache/a", "/cache/b"] }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("可放回 5 项");

  await row.getByRole("button", { name: /撤销这次清理/ }).click();

  // 撤销必须按该行自身的 run_id 精确命中（KTD0：绝不用「最近一次」）。
  await expect.poll(async () => (await callsFor(page, "undo")).length).toBe(1);
  const call = await lastCall(page, "undo");
  expect(call?.args.runId).toBe("run-target");

  await expect(row).toContainText("已放回 2 项");
  // 已撤销后不再呈现撤销入口。
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
});

test("AE3/R10 探测报已放回原处→显示该表述且不出现「可放回」", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ alreadyAtOriginal: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("已放回原处");
  // 极性锚点：该出现的词 + 不该出现的反义表述 + 无撤销入口。
  await expect(row).not.toContainText("可放回");
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
});

test("AE10/R10 缓存重建（探测报 trash_missing）→不得出现任何「已放回」表述", async ({ page }) => {
  // 后端已用 inode 比对把「清空废纸篓 + App 重建同名文件」判为 skipped_trash_missing。
  // 这条锁死 KTD2 否掉的那个错法（只判存在性）在 UI 层不复活。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ skippedTrashMissing: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("已无法自动放回");
  await expect(row).not.toContainText("已放回原处");
  await expect(row).not.toContainText("可放回");
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
});

test("AE4/R6 无落点映射的行不发探测、无撤销入口", async ({ page }) => {
  const entries = [
    historySummary("no-map", {
      timestamp: 1_700_000_000,
      restorableTotal: 0,
      categories: [{ name: "系统缓存", size: 10 * MB, count: 1 }],
    }),
  ];
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing(entries) } }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("无确定性落点记录");
  // 无需探测即可断言的事实，故一次 IPC 都不该发。
  expect(await callsFor(page, "probe_run")).toHaveLength(0);
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
});

test("AE5/KTD4 跨 tab 陈旧读取：Clean 撤销后切到历史面显示已放回原处，而非可撤销", async ({ page }) => {
  // **KTD4 全部论证的支点**：不引入应用级 store，靠观测物理事实达成跨界面一致。
  // 若历史面只看账本的 restorable 非空，它会显示「可撤销」，点下去得到全 SkippedTrashMissing
  // 的误导报告——正是那条学习记载的、已修过一次的 bug 在新界面重现。
  const items = [scanItem("/Library/Caches/x", 50 * MB)];
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_clean: { events: scanStream(items), result: scanResult(items) },
    clean: {
      events: cleanStream(["/Library/Caches/x"], 50 * MB),
      result: cleanResponse(["/Library/Caches/x"], 50 * MB, { runId: "run-undone" }),
    },
    undo: { result: restoreReport({ restored: ["/Library/Caches/x"] }) },
    list_history: {
      result: historyListing([
        historySummary("run-undone", {
          timestamp: 1_700_000_000,
          categories: [{ name: "系统缓存", size: 50 * MB, count: 1 }],
          restorableTotal: 1,
        }),
      ]),
    },
    // 探测的是**此刻的物理事实**：文件已被放回，inode 与账本记录一致 → AlreadyAtOriginal。
    probe_run: { result: probeSummary({ alreadyAtOriginal: 1 }) },
  });

  // 在 Clean 路由完成一次清理并撤销（Clean 进入即自动扫描，无需点扫描）。
  await page.goto("/");
  await page.getByRole("button", { name: /移入废纸篓/ }).click();
  // 作用域到回执（摘要区），排除同名的吐司按钮——照 clean.spec.ts 的既有做法。
  const receipt = page.locator(".slot-summary");
  await receipt.getByRole("button", { name: /撤销清理/ }).click();
  await expect(receipt.getByText(/已放回/)).toBeVisible();

  // 切到历史面展开该行。
  await page.getByRole("button", { name: "历史", exact: true }).click();
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("已放回原处");
  await expect(row).not.toContainText("可放回");
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
});

test("R7 混合结果：三类计数如实、跳过与失败分列、失败原因可见", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
      undo: {
        result: restoreReport({
          restored: ["/ok/a", "/ok/b", "/ok/c", "/ok/d", "/ok/e"],
          skipped: ["/occupied/x"],
          failed: ["/fail/y"],
        }),
      },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);
  await page.locator(".row").nth(0).getByRole("button", { name: /撤销这次清理/ }).click();

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("已放回 5 项");
  await expect(row).toContainText("跳过 1");
  await expect(row).toContainText("失败 1");
  // 跳过与失败视觉分列，且失败带原因。
  await expect(row.locator(".skips")).toContainText("/occupied/x");
  await expect(row.locator(".failures")).toContainText("/fail/y");
  await expect(row.locator(".failures")).toContainText("跨卷 rename 失败");
});

test("R8 同一行连点撤销只发一次 undo", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
      undo: { result: restoreReport({ restored: ["/cache/a"] }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  const btn = row.getByRole("button", { name: /撤销这次清理/ });
  await btn.click();
  await expect(row).toContainText("已放回 1 项");
  // 成功后按钮已消失；即便再触发也不得二次 restore（已放回的文件绝不再动）。
  await expect(btn).toHaveCount(0);
  expect(await callsFor(page, "undo")).toHaveLength(1);
});

test("R8b 一行撤销不影响其余行的状态", async ({ page }) => {
  const entries = [
    historySummary("row-a", {
      timestamp: 1_700_003_000,
      categories: [{ name: "系统缓存", size: 100 * MB, count: 2 }],
      restorableTotal: 2,
    }),
    historySummary("row-b", {
      timestamp: 1_700_000_000,
      categories: [{ name: "日志", size: 50 * MB, count: 3 }],
      restorableTotal: 3,
    }),
  ];
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(entries) },
      probe_run: { result: probeSummary({ restored: 2 }) },
      undo: { result: restoreReport({ restored: ["/a"] }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);
  await page.locator(".row").nth(0).getByRole("button", { name: /撤销这次清理/ }).click();
  await expect(page.locator(".row").nth(0)).toContainText("已放回 1 项");

  // 第二行不受影响：仍可撤销，且它的撤销按钮独立可用。
  await expandRow(page, 1);
  const rowB = page.locator(".row").nth(1);
  await expect(rowB).toContainText("可放回");
  await expect(rowB).not.toContainText("已放回 1 项");
  await rowB.getByRole("button", { name: /撤销这次清理/ }).click();
  await expect.poll(async () => (await callsFor(page, "undo")).length).toBe(2);
  // 两次撤销各带自己的 run_id。
  const calls = await callsFor(page, "undo");
  expect(calls.map((c) => c.args.runId)).toEqual(["row-a", "row-b"]);
});

test("AE11/R8c 同址跨 run：展开较早那行提示后果并标出更晚 run 的时间", async ({ page }) => {
  // 防的是「撤销 A 反而永久堵死 B」被当成正常行为。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry("run-earlier")) },
      probe_run: {
        result: probeSummary({
          restored: 5,
          overlappingLaterRuns: [
            { run_id: "run-later", timestamp: 1_700_000_000 - 3600, overlapping_count: 2 },
          ],
        }),
      },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("2 项在更晚的清理");
  await expect(row).toContainText("使更晚那次无法自动放回");
  // 仍提供撤销（这是知情后的选择，不是禁止）。
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toBeVisible();
});

test("R8c 无同址重叠时不虚报后果提示", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  await expect(page.locator(".row").nth(0)).not.toContainText("更晚的清理");
});

test("AE12/R7 探测—撤销落差：显式说明不一致并重新探测", async ({ page }) => {
  // 探测报可放回 5，用户读明细期间在 Finder 清空了废纸篓，撤销得到全 skipped。
  //
  // sequence 要按**真实调用序**排：可视行自动探测(1) → 展开强制重探(2) → 撤销后重探(3)。
  // 前两次都报「可放回 5」，第三次才反映废纸篓已被清空的新事实。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: {
        sequence: [
          { result: probeSummary({ restored: 5 }) },
          { result: probeSummary({ restored: 5 }) },
          // 撤销后的重探：物理事实已变（废纸篓被清空）。
          { result: probeSummary({ skippedTrashMissing: 5 }) },
        ],
      },
      undo: { result: restoreReport({ skipped: ["/a", "/b", "/c", "/d", "/e"] }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("可放回 5 项");
  await row.getByRole("button", { name: /撤销这次清理/ }).click();

  // 不能只显示「放回 0 项」——那看起来像功能坏了。须说明与探测时的落差。
  await expect(row).toContainText("探测时可放回 5 项");
  await expect(row).toContainText("实际放回 0 项");
  await expect(row).toContainText("已重新探测");
  // 确实重探了（撤销后又发了一次 probe_run）。
  await expect.poll(async () => (await callsFor(page, "probe_run")).length).toBe(3);
});

test("R11 界面任何位置不暗示永久删除可撤销", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: {
        result: historyListing([
          ...oneRestorableEntry("has-map"),
          historySummary("no-map", { timestamp: 1_699_000_000, restorableTotal: 0 }),
        ]),
      },
      probe_run: { result: probeSummary({ restored: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);
  await expandRow(page, 1);

  const body = page.locator(".shell-route");
  // 「永久删除」这个词若出现，必须不是与「可撤销/可恢复」同句；最稳的断言是它压根不出现。
  await expect(body).not.toContainText("永久删除");
  await expect(body).not.toContainText("彻底删除");
  // 无落点那行不得承诺放回。
  const noMapRow = page.locator(".row").nth(1);
  await expect(noMapRow).not.toContainText("即可放回");
  await expect(noMapRow).not.toContainText("可以放回");
});

test("探测失败时显式报错并可重试，不谎称已无法放回", async ({ page }) => {
  // sequence 按真实调用序：自动探测(1) 失败 → 展开重探(2) 失败 → 点重试(3) 成功。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: {
        sequence: [
          { error: "探测线程异常" },
          { error: "探测线程异常" },
          { result: probeSummary({ restored: 5 }) },
        ],
      },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("探测失败");
  // 极性锚点：把探测失败说成"已无法放回"是在陈述一个没验证过的事实。
  await expect(row).not.toContainText("已无法自动放回");
  await expect(row).not.toContainText("已放回原处");

  await row.getByRole("button", { name: "重试" }).click();
  await expect(row).toContainText("可放回 5 项");
});

test("KTD3 一行至多自动探测一次：展开后总调用次数不因 effect 自触发而放大", async ({ page }) => {
  // 回归护栏。曾经 `$effect(() => { if (autoProbe) void runProbe() })` 读了 runProbe 自己会写的
  // probing/probe/probeError，构成自触发环——一行被探测 5 次，探测成本随状态写入次数放大，
  // 而这正是 KTD3 要按可视行封顶的那个成本。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expect(page.locator(".row")).toHaveCount(1);

  // 自动探测（可视行）：恰好一次。
  await expect.poll(async () => (await callsFor(page, "probe_run")).length).toBe(1);
  await page.waitForTimeout(600);
  expect(await callsFor(page, "probe_run")).toHaveLength(1);

  // 展开强制重探：再加一次，共两次——不是 5 次、也不是每次状态写入都加一次。
  await expandRow(page, 0);
  await expect.poll(async () => (await callsFor(page, "probe_run")).length).toBe(2);
  await page.waitForTimeout(600);
  expect(await callsFor(page, "probe_run")).toHaveLength(2);
});

test("960×680 默认窗口：6 个 tab 可见可点、无横向滚动", async ({ page }) => {
  // tauri.conf.json 的默认窗口尺寸。第六个 tab 的布局风险必须在这个视口下验。
  await page.setViewportSize({ width: 960, height: 680 });
  await installTauriMock(page, defaultHandlers());
  await page.goto("/");

  const nav = page.getByRole("navigation", { name: "功能切换" });
  const tabs = nav.getByRole("button");
  await expect(tabs).toHaveCount(6);
  for (let i = 0; i < 6; i += 1) {
    await expect(tabs.nth(i)).toBeVisible();
  }
  // 无横向滚动（挤出去的 tab 会造成 scrollWidth > clientWidth）。
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect(overflow).toBeLessThanOrEqual(0);

  // 点最后一个 tab 确实可达。
  await tabs.nth(5).click();
  await expect(page.getByText("历史模式")).toBeVisible();
});
