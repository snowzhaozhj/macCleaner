import { test, expect, type Page } from "@playwright/test";
import { installTauriMock, callsFor, releaseDeferred } from "./support/tauri-mock";
import {
  defaultHandlers,
  historyListing,
  historySummary,
  probeSummary,
  type Handlers,
} from "./support/fixtures";

/**
 * 清理历史面 E2E（U5 只读列表侧 / R1–R4 / R12）。
 *
 * 覆盖 AE1（倒序列出）、AE6（空态非错误）、AE7（坏行如实告知）、AE9（截断显式披露）、
 * AE13（声明覆盖范围）、R3（不轮询 + 显式刷新）、R12（数字自洽），
 * 以及 KTD3 的性能契约（首屏渲染不阻塞于探测）。
 *
 * 撤销侧（展开探测、逐行撤销、跨 tab 陈旧读取）在 U5b 扩展。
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

test("KTD3 首屏渲染不阻塞于探测：probe_run 悬挂时列表静态字段已完整渲染", async ({ page }) => {
  // 锁「不阻塞」而非「不发」——后者锁的是实现手段，会挡住"可视行异步探测"这个正确做法。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(threeEntries()) },
      probe_run: { deferred: "probe-hang", result: probeSummary({ restored: 5 }) },
    }),
  );
  await gotoHistory(page);

  // 探测无论是否已发出、是否已回，账本静态事实都必须已经在屏上。
  const rows = page.locator(".row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("purge");
  await expect(rows.nth(0)).toContainText("12 项");
  await expect(page.locator(".head")).toContainText("600 MiB");

  // 若确实发了探测，放行它不应破坏已渲染的静态字段。
  const probes = await callsFor(page, "probe_run");
  if (probes.length > 0) {
    await releaseDeferred(page, "probe-hang");
    await expect(rows).toHaveCount(3);
  }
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
