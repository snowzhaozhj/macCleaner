import { test, expect, type Page } from "@playwright/test";
import { installTauriMock, callsFor, lastCall, releaseDeferred } from "./support/tauri-mock";
import {
  cleanResponse,
  cleanStream,
  defaultHandlers,
  emptyRestoreReport,
  historyListing,
  historySummary,
  probeEntriesAll,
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

/**
 * 组装 handlers。若用例给了 `probe_run` 的单一 `result` 而未显式给 `probe_runs`，
 * 自动按同一摘要合成批量结果：首屏由 `probe_runs` 填充、展开走单条 `probe_run`，
 * 两条路径喂同一份事实，用例才不必为这个内部拆分逐个改写。
 *
 * `windowRunIds` 省略时用 `WINDOW_IDS`（本文件各夹具用到的全部 run_id）——多给无害，
 * 因为前端只取自己请求的那些行。
 */
function historyHandlers(
  over: Partial<Handlers> = {},
  windowRunIds: string[] = WINDOW_IDS,
): Handlers {
  const base = { ...defaultHandlers(), ...over };
  const single = over.probe_run;
  if (!over.probe_runs && single && "result" in single && single.result) {
    base.probe_runs = { result: probeEntriesAll(windowRunIds, single.result) };
  }
  return base;
}

/** 本文件各夹具会用到的 run_id 全集，供批量探测结果覆盖首屏窗口。 */
const WINDOW_IDS = [
  "run-newest",
  "run-middle",
  "run-oldest",
  "run-1",
  "run-target",
  "run-earlier",
  "run-undone",
  "has-map",
  "no-map",
  "no-mapping",
  "row-a",
  "row-b",
  "a",
  "b",
];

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

test("R12/R13 空状态与列表头声明覆盖范围，不作会被三类落点结果证伪的承诺", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({ list_history: { result: historyListing([]) } }),
  );
  await gotoHistory(page);

  // 该出现的 ①：五类命令全在场。覆盖补齐后没有命令维度的缺口了，故声明要正面列举而非列举例外。
  // 这里硬编码五个类型只验**渲染**；真正的漂移门禁在 core 侧对 `HistoryCommand::ALL` 的集合
  // 断言（`coverage_note_covers_every_command_type_and_promises_nothing_universal`）——
  // 新增变体而忘了改文案时那一条会红，e2e 只保证文案确实进了页面。
  const scope = page.locator(".scope");
  for (const label of ["clean", "purge", "orphans", "uninstall", "analyze"]) {
    await expect(scope).toContainText(label);
  }
  // 该出现的 ②：记录 ≠ 能放回。这是本轮唯一剩下的真实边界——永久删除与落点未捕获的项都
  // 记了账却无法自动放回。少了这句，五类全记账的声明本身就成了「所有清理都能撤销」的暗示。
  await expect(scope).toContainText("记录不等于能放回");
  await expect(scope).toContainText("废纸篓");

  // 空状态是第二个说谎点，必须自带断言：同一份矩阵 + 主声明装不下的三件事。
  const empty = page.locator(".empty");
  for (const label of ["clean", "purge", "orphans", "uninstall", "analyze"]) {
    await expect(empty).toContainText(label);
  }
  await expect(empty).toContainText("本体"); // 卸载的按面语义差异
  await expect(empty).toContainText("从不删除"); // analyze 类型的来源不是同名子命令
  await expect(empty).toContainText("整份删除"); // 账本记什么、用户唯一的补救手段

  // **不该出现的反义表述**。三组反转各压一条：
  // ① 笼统承诺——会被永久删除与落点未捕获这两类当场证伪。
  // ② 补齐前的缺口表述——「不写入账本」「不会出现在这里」现在是谎言。这一组是本轮新加的：
  //    旧断言查的是 `.scope` **含**「卸载残留」「分析器」，而新文案照样含这两个概念（只不过
  //    在包含侧），所以旧断言对这次反转完全无感——只断言「含某词」挡不住一句反转的话。
  // ③ 按**界面**划分——三面同类命令的记账行为一致，说某一面的删除不写入账本是反过来的谎。
  const body = page.locator(".shell-route");
  await expect(body).not.toContainText("所有清理");
  await expect(body).not.toContainText("每次清理都会");
  await expect(body).not.toContainText("不写入账本");
  await expect(body).not.toContainText("不会出现在这里");
  await expect(body).not.toContainText("终端界面（TUI）里的删除不写入账本");
  await expect(body).not.toContainText("只记录命令行与桌面端");
});

test("KTD8 坏行告知跳过几行，且不把版本偏斜断定为损坏", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(threeEntries(), { skippedLines: 2 }) },
    }),
  );
  await gotoHistory(page);

  const warn = page.locator(".warn");
  await expect(warn).toContainText("2 行无法解析");
  // 混装旧命令行与新桌面端时，跳过的行往往是**完好的**新类型记录。一口断定为损坏是误诊，
  // 而用户被这条噪声训练成忽略它之后，真损坏就没有信号了。
  await expect(warn).toContainText("更新版本");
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

test("KTD3 首屏渲染不阻塞于探测：批量探测悬挂时列表静态字段已完整渲染", async ({ page }) => {
  // 锁「不阻塞」而非「不发」——后者锁的是实现手段，会挡住"可视窗口异步探测"这个正确做法。
  await installTauriMock(page, {
    ...defaultHandlers(),
    list_history: { result: historyListing(threeEntries()) },
    probe_runs: {
      deferred: "window-probe-hang",
      result: probeEntriesAll(WINDOW_IDS, probeSummary({ restored: 5 })),
    },
  });
  await gotoHistory(page);

  // 批量探测悬在途中，账本静态事实仍必须完整在屏。
  const rows = page.locator(".row");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("purge");
  await expect(rows.nth(0)).toContainText("12 项");
  await expect(page.locator(".head")).toContainText("600 MiB");

  // 确认探测确实已发出（否则这条用例可能因"根本没探测"而空过）。
  expect((await callsFor(page, "probe_runs")).length).toBe(1);

  // 放行后静态字段不受影响，各行转为可撤销。
  await releaseDeferred(page, "window-probe-hang");
  await expect(rows).toHaveCount(3);
  await expect(rows.nth(0)).toContainText("可放回 5 项");
});

test("KTD3 首屏探测只发一次 IPC：整个可视窗口共用一次 probe_runs", async ({ page }) => {
  // 回归护栏。曾经逐行各发一次 probe_run，后端于是把整本账本解析 N 遍——首屏 12 行
  // 即 13 次全量解析（1 次列表 + 12 次探测），且 12 个 spawn_blocking 并发跑，
  // 峰值内存是账本体积的 12 倍。「打开历史面恒定廉价」这个目标从**体积**一侧被架空。
  const many = Array.from({ length: 20 }, (_, i) =>
    historySummary(`bulk-${i}`, {
      timestamp: 1_700_000_000 - i * 3600,
      restorableTotal: 3,
    }),
  );
  await installTauriMock(page, {
    ...defaultHandlers(),
    list_history: { result: historyListing(many) },
    probe_runs: {
      result: probeEntriesAll(
        many.map((e) => e.run_id),
        probeSummary({ restored: 3 }),
      ),
    },
  });
  await gotoHistory(page);
  await expect(page.locator(".row")).toHaveCount(20);

  // 一次批量，零次单条——不论首屏有多少行。
  await expect.poll(async () => (await callsFor(page, "probe_runs")).length).toBe(1);
  await page.waitForTimeout(600);
  expect(await callsFor(page, "probe_runs")).toHaveLength(1);
  expect(await callsFor(page, "probe_run")).toHaveLength(0);

  // 批量请求的行数受窗口上限约束，不等于账本条数（成本与在看的条数成正比）。
  const call = await lastCall(page, "probe_runs");
  const requested = call?.args.runIds as string[];
  expect(requested.length).toBeLessThanOrEqual(12);
  expect(requested.length).toBeGreaterThan(0);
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

test("R8 同一行连点撤销只发一次 undo（in-flight 期间就要挡住）", async ({ page }) => {
  // 必须在**第一次 undo 仍在飞**的时候点第二下：撤销完成后按钮已消失，那时点不动
  // 什么都证明不了——护栏会压在"按钮消失了"这个没有 bug 会去碰的地方（跨模型评审发现）。
  // 故用 deferred 把 undo 悬停在途，连点两次，再放行。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
      undo: { deferred: "undo-inflight", result: restoreReport({ restored: ["/cache/a"] }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  // 按 class 定位而非按可及名：撤销进行中名字会变成「撤销中…」，用 /撤销这次清理/ 过滤
  // 会让 in-flight 期间的按钮"消失"，于是这条护栏压不到它要压的那个窗口。
  const btn = row.locator("button.undo");
  await btn.click();
  // 第一次已进入 invoke 并悬停；此刻按钮处于"撤销中…"且 disabled。
  await expect(btn).toBeDisabled();
  await expect(btn).toContainText("撤销中…");
  // 强制第二次触发（绕过 disabled 也不得二次发 IPC——护栏在 runUndo 里，不只在属性上）。
  await btn.dispatchEvent("click");
  expect(await callsFor(page, "undo")).toHaveLength(1);

  await releaseDeferred(page, "undo-inflight");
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
  // 首屏由 probe_runs 报「可放回 5」；单条 probe_run 的 sequence 按真实调用序排：
  // 展开强制重探(1) 仍报 5，撤销后重探(2) 才反映废纸篓已被清空的新事实。
  await installTauriMock(page, {
    ...defaultHandlers(),
    list_history: { result: historyListing(oneRestorableEntry()) },
    probe_runs: { result: probeEntriesAll(WINDOW_IDS, probeSummary({ restored: 5 })) },
    probe_run: {
      sequence: [
        { result: probeSummary({ restored: 5 }) },
        // 撤销后的重探：物理事实已变（废纸篓被清空）。
        { result: probeSummary({ skippedTrashMissing: 5 }) },
      ],
    },
    undo: { result: restoreReport({ skipped: ["/a", "/b", "/c", "/d", "/e"] }) },
  });
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("可放回 5 项");
  await row.getByRole("button", { name: /撤销这次清理/ }).click();

  // 不能只显示「放回 0 项」——那看起来像功能坏了。须说明与探测时的落差。
  await expect(row).toContainText("探测时可放回 5 项");
  await expect(row).toContainText("实际放回 0 项");
  await expect(row).toContainText("已重新探测");
  // 确实重探了（展开 1 次 + 撤销后 1 次）。
  await expect.poll(async () => (await callsFor(page, "probe_run")).length).toBe(2);
});

test("原址被占：说「仍在废纸篓、原位置已被占用」，不说成废纸篓已空", async ({ page }) => {
  // SkippedTargetOccupied 的判定发生在落点 inode 校验**通过之后**（restore.rs:149-154），
  // 即落点确实还在废纸篓。曾经这一档并进 gone，文案是「这些项已不在废纸篓」——一句
  // 物理上说反的话，会让用户放弃仍能手动取回的数据（跨模型评审发现）。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ skippedTargetOccupied: 5 }) },
    }),
  );
  await gotoHistory(page);
  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("原位置已被占用");
  await expandRow(page, 0);

  await expect(row).toContainText("仍在废纸篓");
  await expect(row).toContainText("原位置已存在同名项");
  // 极性锚点：绝不能出现「已不在废纸篓」这句相反的断言，也不该谎称已放回。
  await expect(row).not.toContainText("已不在废纸篓");
  await expect(row).not.toContainText("已放回原处");
  // 不提供撤销（restore 绝不覆盖原址），但要给手动取回的出口。
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
  await row.getByRole("button", { name: /可到废纸篓手动取回/ }).click();
  expect(await callsFor(page, "open_trash")).toHaveLength(1);
});

test("空撤销报告：不冒充「已放回 0 项」，保留重试与废纸篓出口", async ({ page }) => {
  // 本行来自某一时刻的快照，而账本可能已被更晚的清理改写：此时 undo 按契约回空报告。
  // 曾经把它当成完成结果写进 undoResult，于是渲染成「已放回 0 项」且撤销入口消失，
  // 用户既看不懂也没法重试（跨模型评审发现）。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
      undo: { result: emptyRestoreReport() },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  const btn = row.getByRole("button", { name: /撤销这次清理/ });
  await btn.click();

  await expect(row).toContainText("账本中已找不到这次清理的落点记录");
  // 极性锚点：空报告不是「放回了 0 项」这个已完成的结果。
  await expect(row).not.toContainText("已放回 0 项");
  // 仍可重试（按钮没被吞掉），且有 Finder 降级出口。
  await expect(btn).toBeVisible();
  await row.getByRole("button", { name: /可到废纸篓查看是否还在/ }).click();
  expect(await callsFor(page, "open_trash")).toHaveLength(1);
});

test("撤销后的重探不被在途旧探测挡住，旧结果不得覆盖新事实", async ({ page }) => {
  // 展开触发重探(1)；在它仍在飞时点撤销，撤销后又触发重探(2)。
  // 曾经 `if (probing) return` 会让重探(2)直接返回，随后重探(1)的旧结果写回，
  // 把已撤销的行重新显示成「可放回 5 项」——探测结论覆盖物理事实（跨模型评审发现）。
  await installTauriMock(page, {
    ...defaultHandlers(),
    list_history: { result: historyListing(oneRestorableEntry()) },
    probe_runs: { result: probeEntriesAll(WINDOW_IDS, probeSummary({ restored: 5 })) },
    probe_run: {
      sequence: [
        // 展开重探：悬停在途，直到撤销之后才放行——正是要压的那个窗口。
        { deferred: "probe-stale", result: probeSummary({ restored: 5 }) },
        // 撤销后重探：物理事实已变（文件已回到原处）。
        { result: probeSummary({ alreadyAtOriginal: 5 }) },
      ],
    },
    undo: { result: restoreReport({ restored: ["/a", "/b", "/c", "/d", "/e"] }) },
  });
  await gotoHistory(page);
  const row = page.locator(".row").nth(0);
  // 首屏批量探测已报可放回，故无需等展开的重探即可撤销。
  await expect(row).toContainText("可放回 5 项");
  await expandRow(page, 0);
  await row.getByRole("button", { name: /撤销这次清理/ }).click();
  await expect(row).toContainText("已放回 5 项");

  // 此刻放行那个陈旧的展开重探：它的「可放回 5」绝不能盖掉撤销后的事实。
  await releaseDeferred(page, "probe-stale");
  await expect(row).toContainText("已放回原处");
  await expect(row.locator(".status")).not.toContainText("可放回");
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
  // 「永久删除」这个词现在**必须**出现——R13 要求区分三类落点结果，而永久删除是其中一类，
  // 沉默会让「记录不等于能放回」少掉最重的那一档。所以旧判据「压根不出现这个词」已不可用，
  // 升级为语义约束：出现即须与「不可恢复」同句，且绝不与「可放回」同句。
  //
  // 这条约束抓住过一个真实缺陷：第一版文案把「永久删除」与「落点未捕获」并档写成
  // 「都只能在废纸篓里手动处理」——而永久删除的项根本不在废纸篓，那是在暗示它可以捞回来。
  const scopeText = (await page.locator(".scope").textContent()) ?? "";
  expect(scopeText).toContain("永久删除");
  expect(scopeText).toMatch(/永久删除[^。]*不可恢复/);
  expect(scopeText).not.toMatch(/永久删除[^。]*(可自动放回|可放回|手动放回)/);
  // 「彻底删除」这类未在产品里定义的强化词仍然一律不得出现。
  await expect(body).not.toContainText("彻底删除");
  // 无落点那行不得承诺放回。
  const noMapRow = page.locator(".row").nth(1);
  await expect(noMapRow).not.toContainText("即可放回");
  await expect(noMapRow).not.toContainText("可以放回");
});

test("探测失败时显式报错并可重试，不谎称已无法放回", async ({ page }) => {
  // 首屏批量探测失败（静默降级为"未探测"，不升级成整屏错误）；展开触发单条重探仍失败
  // → 显式报错；点重试成功。sequence 按单条命令的真实调用序排。
  await installTauriMock(page, {
    ...defaultHandlers(),
    list_history: { result: historyListing(oneRestorableEntry()) },
    probe_runs: { error: "批量探测线程异常" },
    probe_run: {
      sequence: [
        { error: "探测线程异常" },
        { result: probeSummary({ restored: 5 }) },
      ],
    },
  });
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

test("展开只追加一次单条重探，不因反应式自触发而放大", async ({ page }) => {
  // 回归护栏。曾经组件内的自动探测 $effect 读了 runProbe 自己会写的状态，构成自触发环——
  // 实测一行被探测 5 次。探测已上提到父组件批量进行，组件内只剩展开/撤销后的单条重探；
  // 这条用例守住"展开只加一次"这个不变量。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expect(page.locator(".row")).toHaveCount(1);

  // 首屏：一次批量，零次单条。
  await expect.poll(async () => (await callsFor(page, "probe_runs")).length).toBe(1);
  expect(await callsFor(page, "probe_run")).toHaveLength(0);

  // 展开：强制重探一次（折叠期间废纸篓可能已变），且**只有**一次。
  await expandRow(page, 0);
  await expect.poll(async () => (await callsFor(page, "probe_run")).length).toBe(1);
  await page.waitForTimeout(600);
  expect(await callsFor(page, "probe_run")).toHaveLength(1);
  expect(await callsFor(page, "probe_runs")).toHaveLength(1);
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

test("窗口外的行状态格不空白：明说尚未探测，且展开即探", async ({ page }) => {
  // 回归护栏。窗口上限 12 行，第 13 行起既无批量结果也非 in-flight，那一档曾从
  // 状态格的 {#if} 链尾漏出去、渲染成**空白**——用户看到一列什么都没有的格子（评审发现）。
  const many = Array.from({ length: 15 }, (_, i) =>
    historySummary(`w-${i}`, { timestamp: 1_700_000_000 - i * 3600, restorableTotal: 2 }),
  );
  await installTauriMock(page, {
    ...defaultHandlers(),
    list_history: { result: historyListing(many) },
    // 只回窗口内那批（前 12 条），第 13 行起没有结果。
    probe_runs: {
      result: probeEntriesAll(
        many.slice(0, 12).map((e) => e.run_id),
        probeSummary({ restored: 2 }),
      ),
    },
    probe_run: { result: probeSummary({ restored: 2 }) },
  });
  await gotoHistory(page);
  await expect(page.locator(".row")).toHaveCount(15);

  // 窗口内：已有结论。
  await expect(page.locator(".row").nth(0)).toContainText("可放回 2 项");

  // 窗口外：必须说出"尚未探测"，不得空白、也不得假称任何结论。
  const outside = page.locator(".row").nth(14);
  await expect(outside.locator(".status")).not.toHaveText("");
  await expect(outside).toContainText("展开可查看");
  await expect(outside).not.toContainText("可放回 2 项");
  await expect(outside).not.toContainText("已无法自动放回");
  await expect(outside).not.toContainText("已放回原处");

  // 展开即探，随后给出结论。
  await expandRow(page, 14);
  await expect(outside).toContainText("可放回 2 项");
});

test("撤销结果的跳过项逐项显示原因：已放回原处与废纸篓中已无此项不得同形", async ({ page }) => {
  // 回归护栏。skippedOutcomes 刻意把三种状态并成一档，只列路径这两者就长得一模一样——
  // 而它们物理上相反，正是本轮全部工作要分开的那两句话（评审发现）。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ restored: 5 }) },
      undo: {
        result: restoreReport({
          restored: ["/ok/a"],
          alreadyAtOriginal: ["/back/came-home"],
          skipped: ["/occupied/taken"],
        }),
      },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);
  await page.locator(".row").nth(0).getByRole("button", { name: /撤销这次清理/ }).click();

  const skips = page.locator(".row").nth(0).locator(".skips");
  await expect(skips).toContainText("/back/came-home");
  await expect(skips).toContainText("已放回原处");
  await expect(skips).toContainText("/occupied/taken");
  await expect(skips).toContainText("原位置已被占用");
  // 极性：两句话必须都在，且不是同一句。
  await expect(skips).not.toContainText("废纸篓中已无此项");
});

test("逐项探测失败不谎称已无法放回，且不提供撤销", async ({ page }) => {
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: { result: probeSummary({ failed: 5 }) },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("探测失败");
  await expect(row).toContainText("无法判断");
  // 极性锚点：不得把"没能判断成"说成"判断出没了"。
  await expect(row).not.toContainText("已无法自动放回");
  await expect(row).not.toContainText("已放回原处");
  await expect(row.getByRole("button", { name: /撤销这次清理/ })).toHaveCount(0);
});

test("探测失败给得出逐项原因，且样例被截断时显式披露", async ({ page }) => {
  // 后端把失败样例按 FAILURE_SAMPLE_LIMIT 截断并回 sample_truncated，但前端曾经
  // 一个字都不渲染——于是「N 项探测失败」是个无法诊断的死结，而那个截断标志
  // 披露给了空气（Codex 评审记入残余风险）。本仓对静默截断有明确先例要求。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: {
        result: probeSummary({
          failed: 25,
          failureSample: [
            { original: "/cache/a.db", reason: "跨卷 rename 失败" },
            { original: "/cache/b.db", reason: "权限不足" },
          ],
          sampleTruncated: true,
        }),
      },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  // 逐项原因可见（诊断价值全在这里）。
  await expect(row).toContainText("跨卷 rename 失败");
  await expect(row).toContainText("权限不足");
  await expect(row).toContainText("a.db");
  // 截断显式披露：总数与实际列出的条数都要说，不能只列 2 条让用户以为只失败了 2 项。
  await expect(row).toContainText("共 25 项");
  await expect(row).toContainText("仅列出前 2 项");
});

test("探测失败样例未截断时不虚报「仅列出前 N 项」", async ({ page }) => {
  // 极性锚点：披露文案只在真被截断时出现，否则是虚报（同 largeFileReport 的先例）。
  await installTauriMock(
    page,
    historyHandlers({
      list_history: { result: historyListing(oneRestorableEntry()) },
      probe_run: {
        result: probeSummary({
          failed: 1,
          failureSample: [{ original: "/cache/a.db", reason: "权限不足" }],
        }),
      },
    }),
  );
  await gotoHistory(page);
  await expandRow(page, 0);

  const row = page.locator(".row").nth(0);
  await expect(row).toContainText("权限不足");
  await expect(row).not.toContainText("仅列出前");
});
