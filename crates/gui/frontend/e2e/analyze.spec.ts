import { test, expect } from "@playwright/test";
import {
  callsFor,
  emitTo,
  gate,
  installTauriMock,
  lastCall,
  releaseDeferred,
  releaseGate,
  releaseGateThenDeferred,
  type EventGate,
} from "./support/tauri-mock";
import type { AnalyzeEvent } from "../src/lib/ipc";
import {
  defaultHandlers,
  analyzeStream,
  analyzeCancelled,
  analyzeCompleted,
  analyzeEntry,
  entryBatch,
  dirNode,
  cleanStream,
  cleanResponse,
  pathSafety,
  nodeAttributions,
  largeFileReport,
  FAKE_HOME,
} from "./support/fixtures";

// U5 Analyze 流 E2E（R3 / SC5）。主干：分析→树渲染→标记→分级回查→删除；含 Risky type-to-confirm。

const MB = 1024 * 1024;

// 关动效：相位切换走 withViewTransition，开启动效时旧帧作为伪元素压在新 DOM 上，
// 「相位切换后立刻断言」会读到过渡中的中间状态；analyzing 期的实时重排还会持续触发
// animate:flip。必须用 page.emulateMedia——`test.use({ reducedMotion })` 在本仓
// Playwright 下静默失效（配置写了不等于生效）。
test.beforeEach(async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  // 断言它真生效，而不是相信调用成功。
  const reduced = await page.evaluate(
    () => matchMedia("(prefers-reduced-motion: reduce)").matches,
  );
  expect(reduced, "reducedMotion 须真正生效，否则过渡会污染相位断言").toBe(true);
});

function sampleTree() {
  return dirNode(FAKE_HOME, "tester", 800 * MB, {
    children: [
      dirNode("/Users/tester/Movies", "Movies", 300 * MB, {
        children: [dirNode("/Users/tester/Movies/x.mov", "x.mov", 300 * MB, { is_file: true })],
      }),
      dirNode("/Users/tester/big.zip", "big.zip", 200 * MB, { is_file: true }),
      // 深层大文件（4 层）：清单与树同源于后端那一棵树，故清单里列出的路径必须真在树里
      // ——跳转与「已删项过滤」都按这条链解析，fixture 若造一个树里没有的路径就测不到真东西。
      dirNode("/Users/tester/Library/Containers", "Containers", 900 * MB, {
        children: [
          dirNode("/Users/tester/Library/Containers/app", "app", 900 * MB, {
            children: [
              dirNode("/Users/tester/Library/Containers/app/Data", "Data", 900 * MB, {
                children: [
                  dirNode(
                    "/Users/tester/Library/Containers/app/Data/store.db",
                    "store.db",
                    900 * MB,
                    { is_file: true },
                  ),
                ],
              }),
            ],
          }),
        ],
      }),
      dirNode("/Users/tester/Library/Caches", "Caches", 100 * MB),
      dirNode("/Users/tester/Library/Developer/Xcode/Archives", "Archives", 100 * MB),
      dirNode("/Users/tester/Documents", "Documents", 100 * MB),
    ],
  });
}

async function gotoAnalyzeReady(page: import("@playwright/test").Page, handlers = defaultHandlers()) {
  await installTauriMock(page, handlers);
  await page.goto("/");
  // 切到分析 tab（需先经 check_fda authorized 到主界面）。
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
}

test("分析：userHome→analyze 以主目录为根，树按体积降序渲染", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(1234, 500 * MB), result: analyzeCompleted(sampleTree()) },
  });

  // 树渲染：两个子节点可见。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();

  // analyze 以 userHome() 返回的假主目录为根。
  const call = await lastCall(page, "analyze");
  expect(call?.args.root).toBe(FAKE_HOME);
  expect(call?.args.onEvent).toBe("[Channel]");
});

// #23 权限跳过展示（五入口对齐）：analyze 事件流含 SkippedNoPermission 时，ready 相位
// 出现「因权限跳过 N 项」折叠区并可展开列出路径（analyze 走流式 AnalyzeEvent 累积）。
test("权限跳过展示：analyze 流含 SkippedNoPermission 时 ready 相位可展开列出", async ({ page }) => {
  const skipped = ["/Users/tester/Library/Mail", "/Users/tester/Library/Containers"];
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 500 * MB, skipped), result: analyzeCompleted(sampleTree()) },
  });

  const toggle = page.getByRole("button", { name: /因权限跳过 2 项/ });
  await expect(toggle).toBeVisible();
  await toggle.click();
  await expect(page.getByText("/Users/tester/Library/Mail")).toBeVisible();
  await expect(page.getByText("/Users/tester/Library/Containers")).toBeVisible();
});

test("权限跳过状态隔离：重新分析无跳过项时旧提示消失", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: {
      sequence: [
        { events: analyzeStream(10, 500 * MB, ["/Users/tester/Library/Mail"]), result: analyzeCompleted(sampleTree()) },
        { events: analyzeStream(10, 500 * MB), result: analyzeCompleted(sampleTree()) },
      ],
    },
  });

  await expect(page.getByRole("button", { name: /因权限跳过 1 项/ })).toBeVisible();
  await page.getByRole("button", { name: "重新分析" }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  await expect(page.getByText(/因权限跳过/)).toHaveCount(0);
});

// ===== 大文件清单区块（跨层只读）=====

const LARGE_FILES = [
  { path: "/Users/tester/Library/Containers/app/Data/store.db", size: 900 * MB },
  { path: "/Users/tester/Movies/x.mov", size: 300 * MB },
];

test("大文件清单：展开后按体积降序渲染，命中显示归因、未命中显示未识别", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
    attribute_nodes: {
      result: nodeAttributions(LARGE_FILES.map((f) => f.path), {
        "/Users/tester/Movies/x.mov": { category: "影片", safety: "Risky" },
      }),
    },
  });

  const toggle = page.getByRole("button", { name: /大文件/ });
  await toggle.click();

  await expect(page.getByTitle(LARGE_FILES[0].path)).toBeVisible();
  await expect(page.getByTitle(LARGE_FILES[1].path)).toBeVisible();
  // 命中项显示分类名；未命中项显示中性「未识别」。
  await expect(page.getByText("影片")).toBeVisible();
  await expect(page.getByText("未识别").first()).toBeVisible();

  const call = await lastCall(page, "large_files");
  expect(call?.args.limit).toBe(200);
});

test("大文件清单：未展开时不调 large_files（惰性），行内高亮不依赖它", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  // ready 相位已渲染完树（行内 ⚠ 高亮依赖前端常量而非后端回传阈值，故此刻已生效）。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();
  expect(await callsFor(page, "large_files")).toHaveLength(0);
});

test("大文件清单只读：点击行不产生标记、不触发分级回查", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  const row = page.getByTitle(LARGE_FILES[0].path);
  await expect(row).toBeVisible();
  await row.click();

  // 清单里没有复选框，点击也不该借道任何标记路径：标记计数仍为 0、删除按钮仍禁用、
  // 且未发起任何分级回查（分级回查是删除授权链的第一步）。
  await expect(page.getByText(/已标记 0 项/)).toBeVisible();
  await expect(page.getByRole("button", { name: "删除标记" })).toBeDisabled();
  expect(await callsFor(page, "classify_marked")).toHaveLength(0);
});

test("大文件清单：截断时披露真实总数，未截断时不显示", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES, 57) },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  await expect(
    page.getByRole("button", { name: /共 57 项（显示最大 2）/ }),
  ).toBeVisible();
});

test("大文件清单：归因查询失败只降级为「未识别」，不隐藏清单", async ({ page }) => {
  // 归因是只读认知辅助，失败不该把已经拿到的清单顶掉（评审 P2）。
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
    attribute_nodes: { error: "归因后端挂了" },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  await expect(page.getByTitle(LARGE_FILES[0].path)).toBeVisible();
  await expect(page.getByText("未识别").first()).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

test("大文件清单：重新分析后区块重置，不残留上次分析的清单", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: {
      sequence: [
        { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
        { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
      ],
    },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  await expect(page.getByTitle(LARGE_FILES[0].path)).toBeVisible();

  await page.getByRole("button", { name: "重新分析" }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  // 区块回到折叠态：上次的清单不得残留（依赖组件在扫描相位卸载）。
  await expect(page.getByTitle(LARGE_FILES[0].path)).toHaveCount(0);
  await expect(page.getByRole("button", { name: /大文件.*展开/ })).toBeVisible();
});

test("大文件清单：空清单显示中性空态而非错误", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport([]) },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  await expect(page.getByText(/未发现超过 .* 的文件/)).toBeVisible();
  await expect(page.getByRole("alert")).toHaveCount(0);
});

// ===== 从清单跳转到树中所在层（U6/U7，只读导航）=====

/** 深层大文件：/Users/tester/Library/Containers/app/Data/store.db（清单首项）。 */
const DEEP_BIG = LARGE_FILES[0].path;

async function openLargeFiles(page: import("@playwright/test").Page) {
  await page.getByRole("button", { name: /大文件/ }).click();
  await expect(page.getByTestId(`jump-${DEEP_BIG}`)).toBeVisible();
}

test("清单跳转：面包屑走到目标所在层，目标行获得高亮", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await openLargeFiles(page);
  await page.getByTestId(`jump-${DEEP_BIG}`).click();

  // 导航切到 Data 层：目标行出现在树里（此前它在 4 层之下，根层看不到）。
  const targetRow = page.locator(`[data-node-path="${DEEP_BIG}"]`);
  await expect(targetRow).toBeVisible();
  await expect(targetRow).toHaveClass(/jumped/);
  // 面包屑走到目标所在层（Data 是当前层，故它出现在面包屑上）。
  await expect(page.getByRole("button", { name: "Data", exact: true })).toBeVisible();
});

test("清单跳转：区块保持展开，来源行标出「当前」", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await openLargeFiles(page);
  await page.getByTestId(`jump-${DEEP_BIG}`).click();

  // 清单是可反复取用的待办队列（KD1）：跳完不折叠，取回成本为零。
  await expect(page.getByTestId(`jump-${DEEP_BIG}`)).toBeVisible();
  // 来源行标记让连续处理看得出进度（R9）。
  await expect(page.getByTestId("jump-current")).toHaveCount(1);
});

test("清单跳转：目标不在前端树中的行被过滤掉，不给出会失败的入口", async ({ page }) => {
  // R13 与 KTD7 在 GUI 上叠在了一起：过滤（U7）与跳转失败提示（U6）用的是**同一个**判据
  // （`existsInTree`），故被过滤掉的行根本不会渲染出跳转按钮——失败提示因此是防御性兜底
  // （props 契约变化 / 未来出现第二种失效原因时才可见），不是稳态可达路径。
  // 这里锚定用户实际看到的行为：会失败的入口压根不出现，比"点了才告诉你不行"更强。
  const ghost = "/Users/tester/Ghost/gone.bin";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: {
      result: largeFileReport([{ path: ghost, size: 900 * MB }, LARGE_FILES[0]]),
    },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  // 树里真实存在的那一项照常可跳；树里没有的 ghost 行不出现。
  await expect(page.getByTestId(`jump-${DEEP_BIG}`)).toBeVisible();
  await expect(page.getByTestId(`jump-${ghost}`)).toHaveCount(0);
  await expect(page.getByText(ghost)).toHaveCount(0);
  // 导航一字不改：仍在根层，没有任何行被高亮。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  await expect(page.locator("li.node.jumped")).toHaveCount(0);
});

test("清单跳转：目标已在当前层时只高亮，不改变层级", async ({ page }) => {
  // big.zip 是根的直接子项：跳它应留在根层（祖先链为空）。
  const rootLevelBig = "/Users/tester/big.zip";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport([{ path: rootLevelBig, size: 200 * MB }]) },
  });

  await page.getByRole("button", { name: /大文件/ }).click();
  await page.getByTestId(`jump-${rootLevelBig}`).click();

  const targetRow = page.locator(`[data-node-path="${rootLevelBig}"]`);
  await expect(targetRow).toHaveClass(/jumped/);
  // 仍在根层：同层的 Movies 依然可见，面包屑没有多出层级。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  await expect(page.getByTestId("jump-error")).toHaveCount(0);
});

test("清单跳转：再次导航后高亮消失", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await openLargeFiles(page);
  await page.getByTestId(`jump-${DEEP_BIG}`).click();
  await expect(page.locator("li.node.jumped")).toHaveCount(1);

  // 点面包屑回根层：用户已离开落点，高亮再留着就是误导（KTD5）。
  await page.getByRole("button", { name: "tester", exact: true }).click();
  await expect(page.locator("li.node.jumped")).toHaveCount(0);
  await expect(page.getByTestId("jump-current")).toHaveCount(0);
});

test("清单跳转：重新分析后落点高亮与「当前」标记都不残留", async ({ page }) => {
  // 评审发现：startAnalyze 的重置块曾漏清 jumpedPath，上一轮的落点高亮会跨轮次残留，
  // 指向一棵已经不存在的树里的路径。修法是让它走唯一的换层入口（goToLevel）。
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: {
      sequence: [
        { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
        { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
      ],
    },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await openLargeFiles(page);
  await page.getByTestId(`jump-${DEEP_BIG}`).click();
  await expect(page.locator("li.node.jumped")).toHaveCount(1);

  await page.getByRole("button", { name: "重新分析" }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  await expect(page.locator("li.node.jumped")).toHaveCount(0);
  await expect(page.getByTestId("jump-current")).toHaveCount(0);
});

test("清单跳转只读：跳转不写标记、不触发分级回查", async ({ page }) => {
  // 跳转是本轮唯一新增的清单控件，只读边界不得因它松动（R5/R15）。
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  await openLargeFiles(page);
  await page.getByTestId(`jump-${DEEP_BIG}`).click();

  await expect(page.getByText(/已标记 0 项/)).toBeVisible();
  await expect(page.getByRole("button", { name: "删除标记" })).toBeDisabled();
  expect(await callsFor(page, "classify_marked")).toHaveLength(0);
  // 清单**区块内**仍无复选框（控件层护栏，R15）。注意不能对整页断言：跳转后目标在树里
  // 就该有复选框——那正是跳转的目的（把它送到可标记位置），断言整页反而会否掉正确行为。
  await expect(
    page.getByRole("list", { name: "大文件清单" }).getByRole("checkbox"),
  ).toHaveCount(0);
});

test("删除后清单不再列出已删项，条目数随之减少", async ({ page }) => {
  // 后端 last_analyze 槽删除后不回剪，故重取仍带着已删文件；前端按自己的树过滤（KTD7）。
  const target = "/Users/tester/Movies/x.mov";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    large_files: { result: largeFileReport(LARGE_FILES) },
    classify_marked: { result: pathSafety([target]) },
    delete_marked: {
      events: cleanStream([target], 300 * MB),
      result: cleanResponse([target], 300 * MB),
    },
  });

  await openLargeFiles(page);
  // 两项都在（x.mov 在 Movies 层，store.db 在深层）。
  await expect(page.getByRole("button", { name: /· 2 项/ })).toBeVisible();

  // 进 Movies 层标记 x.mov 并删除。
  await page.getByRole("button", { name: "进入 Movies" }).click();
  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  // 清单重取后按前端树过滤：已删的 x.mov 不再出现，计数从 2 降到 1。
  await expect(page.getByRole("button", { name: /· 1 项/ })).toBeVisible();
  await expect(page.getByTestId(`jump-${target}`)).toHaveCount(0);
  await expect(page.getByTestId(`jump-${DEEP_BIG}`)).toBeVisible();
});

test("删除后清单重取失败：沿用错误分支，不把已展示的清单顶掉", async ({ page }) => {
  const target = "/Users/tester/Movies/x.mov";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    // 首次展开成功，删除后的重取失败。
    large_files: {
      sequence: [{ result: largeFileReport(LARGE_FILES) }, { error: "清单后端挂了" }],
    },
    classify_marked: { result: pathSafety([target]) },
    delete_marked: {
      events: cleanStream([target], 300 * MB),
      result: cleanResponse([target], 300 * MB),
    },
  });

  await openLargeFiles(page);
  await page.getByRole("button", { name: "进入 Movies" }).click();
  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  // 报错，但上一次拿到的清单仍在（失败不该让用户白丢一屏信息）。
  await expect(page.getByText(/大文件查询失败/)).toBeVisible();
  await expect(page.getByTestId(`jump-${DEEP_BIG}`)).toBeVisible();
});

test("标记已知 Safe 项→分级与证据回查→删除：参数精确且无需口令", async ({ page }) => {
  const target = "/Users/tester/Library/Caches";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([target]) }, // Safe
    delete_marked: { events: cleanStream([target], 100 * MB), result: cleanResponse([target], 100 * MB) },
  });

  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();

  // 分级回查携标记路径。
  const classify = await lastCall(page, "classify_marked");
  expect(classify?.args.paths).toEqual([target]);

  // Safe：确认模态无 type-to-confirm，删除按钮直接可点。
  const dialog = page.getByRole("dialog");
  const deleteBtn = dialog.getByRole("button", { name: "删除" });
  await expect(deleteBtn).toBeEnabled();
  await expect(dialog).toContainText("应用缓存被清空，下次使用时自动重建");
  await expect(dialog).toContainText("无需操作，应用会按需自动重新生成");
  await deleteBtn.click();

  const del = await lastCall(page, "delete_marked");
  expect(del?.args.paths).toEqual([target]);
  expect(del?.args.confirmToken).toBe("");
  expect(del?.args.confirmedRiskyPaths).toEqual([]);
  expect(del?.args.onEvent).toBe("[Channel]");
});

// ---- 删除后的事实提示（U7 / R6 R13 R21 / AE2 AE11）----
//
// 这三条覆盖落点映射的三种实际结果。**不能只测「有提示」**：一句笼统的「可在历史页放回」
// 对未捕获落点的项就是一句数据恢复承诺，而那种提示同样会让「有提示」的断言变绿。
// 故每条都断言措辞按本批实际结果限定，并成对断言当场**没有**就地撤销入口。

const CACHES = "/Users/tester/Library/Caches";
const BIG_ZIP = "/Users/tester/big.zip";

test("U7 全部捕获到落点：提示指向历史页并给出可放回项数，当场无撤销按钮", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([CACHES]) },
    delete_marked: {
      events: cleanStream([CACHES], 100 * MB),
      // 默认 runId 非空 + 成功项默认带落点映射 → 这一批全部可从历史页放回。
      result: cleanResponse([CACHES], 100 * MB),
    },
  });

  await page.getByRole("checkbox", { name: CACHES }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  const notice = page.getByTestId("delete-notice");
  await expect(notice).toContainText("可在「历史」页");
  await expect(notice).toContainText("1 项");
  // 不声称文件已被永久删除（GUI 恒走废纸篓），也不声称跨界面视图会同步（R15）。
  await expect(notice).not.toContainText("永久删除");
  await expect(notice).not.toContainText("同步");
  // **不提供就地撤销**：切 tab 会销毁分析路由并丢弃已剪的树，就地撤销必然与它背离（R21）。
  // 提示旁只保留开访达的既有出口。
  await expect(page.getByRole("button", { name: "撤销清理" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "在访达中恢复" })).toBeVisible();
});

test("U7 部分未捕获落点：只对捕获到的那些承诺放回，其余指向废纸篓手动处理", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([CACHES, BIG_ZIP]) },
    delete_marked: {
      events: cleanStream([CACHES, BIG_ZIP], 300 * MB),
      // big.zip 删成功但落点未捕获（并发进程往废纸篓丢东西造成差集歧义等）。
      result: cleanResponse([CACHES, BIG_ZIP], 150 * MB, { noLanding: [BIG_ZIP] }),
    },
  });

  await page.getByRole("checkbox", { name: CACHES }).check();
  await page.getByRole("checkbox", { name: BIG_ZIP }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  const notice = page.getByTestId("delete-notice");
  // 逐项限定：1 项可从历史页放回，另 1 项只能去废纸篓。
  await expect(notice).toContainText("1 项可在「历史」页放回原址");
  await expect(notice).toContainText("另 1 项未能记下废纸篓落点");
  await expect(notice).toContainText("废纸篓里手动放回");
  // 极性锚点：**不得**把全批 2 项都说成可放回——那正是这条护栏要拦的笼统承诺。
  await expect(notice).not.toContainText("这 2 项放回原址");
  await expect(page.getByRole("button", { name: "撤销清理" })).toHaveCount(0);
});

test("U7 未记入账本（run_id 为空）：不承诺历史页可放回，指向废纸篓", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([CACHES]) },
    delete_marked: {
      events: cleanStream([CACHES], 100 * MB),
      // 落点捕获成功但 run_id 为空（写账本失败）：有落点 ≠ 可放回，没有账本行就没有记录可命中。
      result: cleanResponse([CACHES], 100 * MB, { runId: null }),
    },
  });

  await page.getByRole("checkbox", { name: CACHES }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  const notice = page.getByTestId("delete-notice");
  await expect(notice).toContainText("未记入清理历史");
  await expect(notice).toContainText("废纸篓里手动放回");
  await expect(notice).not.toContainText("可在「历史」页");
  await expect(page.getByRole("button", { name: "撤销清理" })).toHaveCount(0);
});

test("评审 #3 删除失败：不残留上一次的放回结论（提示是关于当前状态的结论，toast 只是既成事实）", async ({ page }) => {
  // 上一次删除成功留下「可在历史页放回 N 项」，本次删除 reject（命令层失败、零成功项）。
  // 赋值语句在 `deleted.length > 0` 分支里根本不会执行，故这句提示必须在 runDelete 开头就清掉，
  // 否则它挂在屏上被读成本次的结论——而本次一项都没删掉。
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([CACHES, BIG_ZIP]) }, // 两轮都是 Safe，无 type-to-confirm
    delete_marked: {
      sequence: [
        { events: cleanStream([CACHES], 100 * MB), result: cleanResponse([CACHES], 100 * MB) },
        { error: "删除失败：目标被占用" },
      ],
    },
  });

  // 第一轮：成功，留下指向历史页的提示。
  await page.getByRole("checkbox", { name: CACHES }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();
  await expect(page.getByTestId("delete-notice")).toContainText("可在「历史」页");

  // 第二轮：命令层 reject。
  await page.getByRole("checkbox", { name: BIG_ZIP }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  // 先等错误落地——它证明这一轮确实跑完了，否则「提示消失」可能只是断言跑得比删除快。
  await expect(page.getByRole("alert")).toContainText("删除失败：目标被占用");
  // 那句放回结论必须已经消失。
  await expect(page.getByTestId("delete-notice")).toHaveCount(0);
  // 而 toast 仍在：它说的是「已移到废纸篓 N 项」——一件已经发生的事，本次失败不改变其真假。
  // 这条同时是防假绿的锚点：若 toast 已被 6s 计时器收走，提示的缺席就不能证明任何东西。
  await expect(page.getByText(/已移到废纸篓 · 释放/)).toBeVisible();
});

test("标记已知 Risky 项：规则证据可见→强制 type-to-confirm，删除携带口令", async ({ page }) => {  const target = "/Users/tester/Library/Developer/Xcode/Archives";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([target], [target]) }, // Risky
    delete_marked: { events: cleanStream([target], 100 * MB), result: cleanResponse([target], 100 * MB) },
  });

  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();

  const dialog = page.getByRole("dialog");
  const deleteBtn = dialog.getByRole("button", { name: "删除" });
  await expect(deleteBtn).toBeDisabled();
  await expect(dialog).toContainText("dSYM");
  await expect(dialog).toContainText("不可恢复");

  await dialog.getByRole("textbox").fill("delete");
  await expect(deleteBtn).toBeEnabled();
  await deleteBtn.click();

  const del = await lastCall(page, "delete_marked");
  expect(del?.args.confirmToken).toBe("delete");
  expect(del?.args.confirmedRiskyPaths).toEqual([target]);
  expect(del?.args.paths).toEqual([target]);
});

test("标记未知路径：后端保守分为 Risky，确认框展示后果并要求口令", async ({ page }) => {
  const target = "/Users/tester/Documents";
  const impact = "此路径未匹配任何已知清理规则，删除可能造成不可再生的用户数据或应用状态丢失";
  const recovery = "若仍在废纸篓可移回原处；清空废纸篓后，数据可能无法恢复";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      result: pathSafety([target], [target], { [target]: { impact, recovery } }),
    },
  });

  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();

  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("button", { name: "删除" })).toBeDisabled();
  await expect(dialog).toContainText(impact);
  await expect(dialog).toContainText(recovery);
});

test("分级结果漏回路径：前端仍 fail-closed 为 Risky，不能直接删除", async ({ page }) => {
  const target = "/Users/tester/Documents";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: [] },
  });

  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();

  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("button", { name: "删除" })).toBeDisabled();
  await expect(dialog).toContainText("无法确认此路径是否可安全删除");
  await expect(dialog).toContainText("若仍在废纸篓，可移回原处");
});

test("Tab 切换 clean↔analyze 不串状态", async ({ page }) => {
  await installTauriMock(page, defaultHandlers());
  await page.goto("/");
  await expect(page.getByText("可安全释放")).toBeVisible();
  await page.getByRole("button", { name: "分析" }).click();
  await expect(page.getByRole("button", { name: "分析主目录" })).toBeVisible();
  await page.getByRole("button", { name: "清理", exact: true }).click();
  await expect(page.getByText("可安全释放")).toBeVisible();
});

test("审查多开、三手势独立，折叠重开复用单路径证据", async ({ page }) => {
  const movies = "/Users/tester/Movies";
  const archive = "/Users/tester/big.zip";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      sequence: [
        { result: pathSafety([movies]) },
        { result: pathSafety([archive], [archive]) },
      ],
    },
  });

  const moviesReview = page.getByRole("button", { name: `审查 ${movies}` });
  const archiveReview = page.getByRole("button", { name: `审查 ${archive}` });
  await moviesReview.click();
  await archiveReview.click();
  await expect(moviesReview).toHaveAttribute("aria-expanded", "true");
  await expect(archiveReview).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByText(movies, { exact: true })).toBeVisible();
  await expect(page.getByText(archive, { exact: true })).toBeVisible();
  expect((await callsFor(page, "classify_marked")).map((c) => c.args.paths)).toEqual([
    [movies],
    [archive],
  ]);

  // 审查不标记、不进入；checkbox 与进入仍是独立手势。
  await expect(page.getByRole("checkbox", { name: movies })).not.toBeChecked();
  await page.getByRole("checkbox", { name: movies }).check();
  await expect(moviesReview).toHaveAttribute("aria-expanded", "true");
  await moviesReview.click();
  await moviesReview.click();
  await expect(page.getByText("应用缓存被清空，下次使用时自动重建").first()).toBeVisible();
  expect(await callsFor(page, "classify_marked")).toHaveLength(2);
});

test("加载中折叠后保留结果缓存，重开不重复请求", async ({ page }) => {
  const target = "/Users/tester/big.zip";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      deferred: "folded-review",
      result: pathSafety([target], [target]),
    },
  });

  const review = page.getByRole("button", { name: `审查 ${target}` });
  await review.click();
  await expect(page.getByRole("status", { name: `正在查询 ${target} 的删除安全证据` })).toBeVisible();
  await review.click();
  await releaseDeferred(page, "folded-review");
  await review.click();
  await expect(page.getByText("不可恢复（除非保留了对应构建的 dSYM 备份）")).toBeVisible();
  expect(await callsFor(page, "classify_marked")).toHaveLength(1);
});

test("导航卸载旧同路径实例，旧返回不污染新实例", async ({ page }) => {
  const repeated = "/Users/tester/Movies/repeated";
  const tree = dirNode(FAKE_HOME, "tester", 800 * MB, {
    children: [
      dirNode("/Users/tester/Movies", "Movies", 400 * MB, {
        children: [dirNode(repeated, "repeated", 200 * MB, { is_file: true })],
      }),
      dirNode(repeated, "repeated", 200 * MB, { is_file: true }),
    ],
  });
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(tree) },
    classify_marked: {
      sequence: [
        {
          deferred: "old-instance",
          result: pathSafety([repeated], [repeated], {
            [repeated]: { impact: "旧实例证据", recovery: "旧实例恢复" },
          }),
        },
        {
          deferred: "new-instance",
          result: pathSafety([repeated], [], {
            [repeated]: { impact: "新实例证据", recovery: "新实例恢复" },
          }),
        },
      ],
    },
  });

  await page.getByRole("button", { name: `审查 ${repeated}` }).click();
  await page.getByRole("button", { name: "进入 Movies" }).click();
  await page.getByRole("button", { name: `审查 ${repeated}` }).click();
  await releaseDeferred(page, "new-instance");
  await expect(page.getByText("新实例证据")).toBeVisible();
  await releaseDeferred(page, "old-instance");
  await expect(page.getByText("新实例证据")).toBeVisible();
  await expect(page.getByText("旧实例证据")).toHaveCount(0);
});

test("审查失败 fail-closed，可重试且乱序只接受最后请求", async ({ page }) => {
  const target = "/Users/tester/Documents";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      sequence: [
        { error: "分类服务暂不可用" },
        {
          deferred: "retry-old",
          result: pathSafety([target], [target], {
            [target]: { impact: "较旧重试证据", recovery: "较旧恢复" },
          }),
        },
        {
          deferred: "retry-new",
          result: pathSafety([target], [], {
            [target]: { impact: "最后重试证据", recovery: "最后恢复" },
          }),
        },
      ],
    },
  });

  await page.getByRole("button", { name: `审查 ${target}` }).click();
  const alert = page.getByRole("alert").filter({ hasText: target });
  await expect(alert).toContainText("分类服务暂不可用");
  await expect(page.getByText("分类服务不可用", { exact: false })).toBeVisible();
  await expect(page.getByText("未匹配内置清理规则", { exact: true })).toHaveCount(0);
  const retry = page.getByRole("button", { name: `重新查询 ${target}` });
  await retry.click();
  await expect(retry).toBeDisabled();
  // 用户态禁用可阻止重复提交；合成事件覆盖请求令牌的乱序防御。
  await retry.evaluate((button) => button.dispatchEvent(new MouseEvent("click", { bubbles: true })));
  await releaseDeferred(page, "retry-new");
  await expect(page.getByText("最后重试证据")).toBeVisible();
  await releaseDeferred(page, "retry-old");
  await expect(page.getByText("最后重试证据")).toBeVisible();
  await expect(page.getByText("较旧重试证据")).toHaveCount(0);
});

test("空集、漏回与成功未知路径保持各自的 fail-closed 证据边界", async ({ page }) => {
  const empty = "/Users/tester/Documents";
  const missing = "/Users/tester/big.zip";
  const unknown = "/Users/tester/Movies";
  const impact = "此路径未匹配任何已知清理规则，删除可能造成用户数据丢失";
  const recovery = "请先核对内容；若仍在废纸篓可移回原处";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      sequence: [
        { result: [] },
        { result: pathSafety(["/Users/tester/other"]) },
        {
          result: pathSafety([unknown], [unknown], {
            [unknown]: { impact, recovery },
          }),
        },
      ],
    },
  });

  for (const target of [empty, missing]) {
    await page.getByRole("button", { name: `审查 ${target}` }).click();
    const panel = page.getByRole("region", { name: `${target} 的删除审查` });
    await expect(panel.getByTitle("安全等级：危险")).toBeVisible();
    await expect(panel.getByRole("alert")).toContainText("分类结果未包含目标路径");
    await expect(panel.getByRole("button", { name: `重新查询 ${target}` })).toBeVisible();
    await expect(panel.getByText("未匹配内置清理规则", { exact: true })).toHaveCount(0);
  }

  await page.getByRole("button", { name: `审查 ${unknown}` }).click();
  const unknownPanel = page.getByRole("region", { name: `${unknown} 的删除审查` });
  await expect(unknownPanel.getByTitle("安全等级：危险")).toBeVisible();
  await expect(unknownPanel.getByText(impact, { exact: true })).toBeVisible();
  await expect(unknownPanel.getByText(recovery, { exact: true })).toBeVisible();
  await expect(unknownPanel.getByText("未匹配内置清理规则", { exact: true })).toBeVisible();
  await expect(unknownPanel.getByRole("alert")).toHaveCount(0);
});

test("CLI 随当前目录审查层显示；Finder 失败保留审查和标记", async ({ page }) => {
  const target = "/Users/tester/Movies";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([target]) },
    reveal_in_finder: { error: "路径不存在" },
  });

  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(0);
  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: `审查 ${target}` }).click();
  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(1);
  await expect(page.getByText("maccleaner analyze '/Users/tester'", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: `在 Finder 中显示 ${target}` }).click();
  await expect(page.getByRole("alert").filter({ hasText: target })).toContainText("路径不存在");
  await expect(page.getByRole("checkbox", { name: target })).toBeChecked();
  await expect(page.getByRole("button", { name: `审查 ${target}` })).toHaveAttribute("aria-expanded", "true");
  expect((await lastCall(page, "reveal_in_finder"))?.args.path).toBe(target);

  await page.getByRole("button", { name: "进入 Movies" }).click();
  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(0);
  await expect(page.getByRole("checkbox", { name: target, exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "tester", exact: true }).click();
  await expect(page.getByRole("checkbox", { name: target, exact: true })).toBeChecked();
  await page.getByRole("button", { name: `审查 ${target}` }).click();
  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(1);
  await page.getByRole("button", { name: "重新分析" }).click();
  await expect(page.getByRole("checkbox", { name: target, exact: true })).not.toBeChecked();
  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(0);
});

test("Finder 乱序响应只保留最后一次动作结果", async ({ page }) => {
  const target = "/Users/tester/Movies";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([target]) },
    reveal_in_finder: {
      sequence: [
        { deferred: "finder-old", error: "较旧 Finder 失败" },
        { deferred: "finder-new", result: null },
      ],
    },
  });

  await page.getByRole("button", { name: `审查 ${target}` }).click();
  const finder = page.getByRole("button", { name: `在 Finder 中显示 ${target}` });
  await finder.click();
  await expect(finder).toBeDisabled();
  await finder.evaluate((button) => button.dispatchEvent(new MouseEvent("click", { bubbles: true })));
  await releaseDeferred(page, "finder-new");
  await expect(finder).toBeEnabled();
  await releaseDeferred(page, "finder-old");
  await expect(page.getByRole("alert").filter({ hasText: target })).toHaveCount(0);
  expect(await callsFor(page, "reveal_in_finder")).toHaveLength(2);
});

test("删除已展开节点后清理审查面孔与 CLI 提示", async ({ page }) => {
  const target = "/Users/tester/Library/Caches";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      sequence: [
        { result: pathSafety([target]) },
        { result: pathSafety([target]) },
      ],
    },
    delete_marked: {
      events: cleanStream([target], 100 * MB),
      result: cleanResponse([target], 100 * MB),
    },
  });

  await page.getByRole("button", { name: `审查 ${target}` }).click();
  await page.getByRole("checkbox", { name: target }).check();
  await expect(page.getByRole("region", { name: `${target} 的删除审查` })).toBeVisible();
  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(1);
  await page.getByRole("button", { name: "删除标记" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "删除" }).click();

  await expect(page.getByRole("checkbox", { name: target })).toHaveCount(0);
  await expect(page.getByRole("region", { name: `${target} 的删除审查` })).toHaveCount(0);
  await expect(page.getByText("在命令行继续分析此目录")).toHaveCount(0);
});

test("审查证据不授权删除，确认前再次分类并采用升级后的 Risky", async ({ page }) => {
  const target = "/Users/tester/Library/Caches";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: {
      sequence: [
        { result: pathSafety([target]) },
        { result: pathSafety([target], [target]) },
      ],
    },
  });

  await page.getByRole("button", { name: `审查 ${target}` }).click();
  await expect(page.getByTitle("安全等级：安全")).toBeVisible();
  await page.getByRole("checkbox", { name: target }).check();
  await page.getByRole("button", { name: "删除标记" }).click();
  await expect(page.getByRole("dialog").getByRole("button", { name: "删除" })).toBeDisabled();
  expect((await callsFor(page, "classify_marked")).map((c) => c.args.paths)).toEqual([
    [target],
    [target],
  ]);
});

test("720×520 审查态无横向滚动且控件可见", async ({ page }) => {
  await page.setViewportSize({ width: 720, height: 520 });
  const target = "/Users/tester/Movies";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    classify_marked: { result: pathSafety([target]) },
  });
  await page.getByRole("button", { name: `审查 ${target}` }).click();
  const row = page.getByRole("listitem").filter({ has: page.getByRole("checkbox", { name: target }) });
  const enter = row.getByRole("button", { name: "进入 Movies" });
  const size = row.getByText("300 MiB", { exact: true });
  await expect(enter).toBeVisible();
  await expect(enter).toBeEnabled();
  await expect(size).toBeVisible();
  await expect(row.getByRole("button", { name: `审查 ${target}` })).toBeVisible();
  await expect(page.getByRole("button", { name: `在 Finder 中显示 ${target}` })).toBeVisible();
  for (const control of [enter, size]) {
    const box = await control.boundingBox();
    expect(box).not.toBeNull();
    expect(box!.x + box!.width).toBeLessThanOrEqual(720);
  }
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
});

// U2 归因（R3 / R5）：浏览态只读标注命中分类 + 安全标记；未识别中性；不改标记/预选/删除授权。

test("归因：命中规则的目录行显示分类名与安全字形", async ({ page }) => {
  const caches = "/Users/tester/Library/Caches";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    attribute_nodes: {
      result: nodeAttributions([caches], { [caches]: { category: "系统缓存", safety: "Safe" } }),
    },
  });

  const row = page.getByRole("listitem").filter({ has: page.getByRole("checkbox", { name: caches }) });
  // 命中：分类名可见 + 安全三通道 title（●/安全）。
  await expect(row.getByText("系统缓存", { exact: true })).toBeVisible();
  await expect(row.getByTitle(/归属清理分类：系统缓存/)).toBeVisible();
});

test("归因：未识别目录显示中性「未识别」，不含可删暗示", async ({ page }) => {
  const documents = "/Users/tester/Documents";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    // 归因返回该路径为 None（category/safety 皆 null）。
    attribute_nodes: { result: nodeAttributions([documents]) },
  });

  const row = page.getByRole("listitem").filter({ has: page.getByRole("checkbox", { name: documents }) });
  await expect(row.getByText("未识别", { exact: true })).toBeVisible();
  // 中性态绝不出现「可安全删除」类暗示。
  await expect(row.getByText(/可安全删除|安全删除/)).toHaveCount(0);
});

test("归因只读：标注出现不改变勾选、不预选、不触发删除授权", async ({ page }) => {
  const caches = "/Users/tester/Library/Caches";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: analyzeCompleted(sampleTree()) },
    attribute_nodes: {
      result: nodeAttributions([caches], { [caches]: { category: "系统缓存", safety: "Safe" } }),
    },
  });

  // 归因标注渲染后，该行 checkbox 仍未勾选（归因不预选、不自动标记）。
  await expect(page.getByText("系统缓存", { exact: true })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: caches })).not.toBeChecked();
  // 未标记任何项 → 删除按钮禁用；归因从不代替确认流程。
  await expect(page.getByRole("button", { name: "删除标记" })).toBeDisabled();
  // 未打开确认框前，classify_marked（删除授权回查）不应被归因触发。
  expect(await callsFor(page, "classify_marked")).toHaveLength(0);
});


// ---- analyzing 期的实时导航（U5）----
//
// 判据纪律：analyzing 态的正向判据必须**只在该相位存在**。用事件门停在确定的文件计数上，
// 断言底部进度行含该计数——不能用「某行可见」或「取消按钮存在」，两者与 analyzing 都不互斥
// （行在 ready 也可见）。「它能不能绿着骗我」是每条断言前要问的那句。

/** 停在中途的事件流：先推两批 entry + 一个确定计数的 Progress，然后停在门 `mid`。 */
function liveStream(): (AnalyzeEvent | EventGate)[] {
  return [
    entryBatch([
      analyzeEntry("/Users/tester/Movies", 0, false),
      analyzeEntry("/Users/tester/Movies/x.mov", 300 * MB),
      analyzeEntry("/Users/tester/big.zip", 200 * MB),
    ]),
    { Progress: { file_count: 2, total_size: 500 * MB } },
    gate("mid"),
    entryBatch([
      analyzeEntry("/Users/tester/Documents", 0, false),
      analyzeEntry("/Users/tester/Documents/late.bin", 700 * MB),
    ]),
    { Progress: { file_count: 3, total_size: 1200 * MB } },
    "Finished",
  ];
}

async function gotoAnalyzeLive(
  page: import("@playwright/test").Page,
  extra: Record<string, unknown> = {},
) {
  await installTauriMock(page, {
    ...defaultHandlers(),
    // deferred 让 promise 悬挂在 analyzing 相位；事件门控制流推到哪。
    analyze: {
      events: liveStream(),
      deferred: "run1",
      result: analyzeCompleted(sampleTree()),
    },
    ...extra,
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  // 正向判据：「分析中 · 」这个前缀只在 analyzing 相位渲染（partial 是「已取消 · 结果
  // 不完整」，ready 是「已标记 …」，见 Analyze.svelte 的 actions 分支）。判据强度来自
  // 前缀互斥，不是计数大小——故计数须与 entry 之和自洽，否则会触发恒等对账告警。
  await expect(page.getByText(/分析中 · 2 个文件/)).toBeVisible();
  // 对账无告警：夹具的 Progress 与已交付 entry 恒等，护栏不该误报（R15 的反向判据）。
  await expect(page.getByRole("status")).toHaveCount(0);
}

test("analyzing 期：已发现的层实时渲染，可下钻并回溯", async ({ page }) => {
  await gotoAnalyzeLive(page);

  // 建树中的顶层已可见并按体积降序（x.mov 所在的 Movies 300MB 在 big.zip 200MB 之前）。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies" })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();

  // 下钻：analyzing 期可进入已发现的目录。
  await page.getByRole("button", { name: "进入 Movies" }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies/x.mov" })).toBeVisible();
  // 仍在 analyzing（进度行的计数未变），证明下钻没有等到分析结束。
  await expect(page.getByText(/分析中 · 2 个文件/)).toBeVisible();

  // 面包屑回溯：没有它，下钻就是单向门。
  await page.getByRole("button", { name: "tester", exact: true }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();
});

test("analyzing 期进入尚无子项的目录显示「正在填充」，不说成空目录", async ({ page }) => {
  // live 态下「子项尚未到达」与「空目录」不可区分，说成空目录是错误的确定性表述（R5）。
  // fixture 让 Documents 的目录 entry 先到、子项停在门后，正好构成这个状态。
  const documents = "/Users/tester/Documents";
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [
        entryBatch([analyzeEntry(documents, 0, false)]),
        { Progress: { file_count: 0, total_size: 0 } },
        gate("children"),
        entryBatch([analyzeEntry(`${documents}/late.bin`, 700 * MB)]),
        { Progress: { file_count: 1, total_size: 700 * MB } },
        "Finished",
      ],
      deferred: "run1",
      result: analyzeCompleted(sampleTree()),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 0 个文件/)).toBeVisible();

  // 下钻进去：此刻该层还没有任何子项。
  await page.getByRole("button", { name: "进入 Documents" }).click();
  await expect(page.getByText("正在填充这一层……")).toBeVisible();

  // 子项到达后填充提示消失，真实行出现。
  await releaseGate(page, "children");
  await expect(page.getByRole("checkbox", { name: `${documents}/late.bin` })).toBeVisible();
  await expect(page.getByText("正在填充这一层……")).toHaveCount(0);
});

test("analyzing 期不读后端权威槽：不调 large_files 也不调 attribute_nodes", async ({ page }) => {
  // 断言**调用次数为 0**，而不是「区块不出现」：defaultHandlers 给这两个命令的默认结果都是空，
  // 「命令被调了但返回空」时「区块不出现」同样成立——那是一条恒绿的假判据。
  // 这两个命令是 Analyze 独占的（别的 tab 不调），故可断言绝对值 0。
  await gotoAnalyzeLive(page);

  expect(await callsFor(page, "large_files")).toHaveLength(0);
  expect(await callsFor(page, "attribute_nodes")).toHaveLength(0);
  // 反向复核：清单区块也确实没渲染（正向判据之后的复核才安全）。
  await expect(page.getByRole("button", { name: /大文件/ })).toHaveCount(0);
});

test("analyzing 期标记后体积继续增长，确认框显示增长后的大小", async ({ page }) => {
  // 若实现存的是标记时刻的 size 快照，这条会显示 300MB 而非增长后的值。fixture 必须让
  // 被标记目录在标记**之后**继续增长，否则错误实现也能通过。
  const documents = "/Users/tester/Documents";
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [
        entryBatch([
          analyzeEntry(documents, 0, false),
          analyzeEntry(`${documents}/a.bin`, 100 * MB),
        ]),
        { Progress: { file_count: 1, total_size: 100 * MB } },
        gate("grow"),
        entryBatch([analyzeEntry(`${documents}/b.bin`, 900 * MB)]),
        { Progress: { file_count: 2, total_size: 1000 * MB } },
        "Finished",
      ],
      deferred: "run1",
      result: analyzeCompleted(sampleTree()),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();

  // 标记 Documents（此刻 100MB）。
  await page.getByRole("checkbox", { name: documents }).check();
  await expect(page.getByText(/已标记 1 项 · 100(\.0)? MiB/)).toBeVisible();

  // 放行第二批：Documents 增长到 1000MB。汇总须跟着涨。
  await releaseGate(page, "grow");
  await expect(page.getByText(/已标记 1 项 · 1000 MiB/)).toBeVisible();
});

test("跳过项被上报后从树摘除并撤销其标记", async ({ page }) => {
  // 分两段断言：先证明标记**成功**（已标记 1 项），再证明撤销（回到 0 项）。合成一条就
  // 分不清「守住了」与「压根没开放标记」。
  const mail = "/Users/tester/Library/Mail";
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [
        entryBatch([
          // 中间层 Library 必须一起到达：livetree 按路径定位父，父未到达时该项停在暂存里
          // （这正是暂存逻辑该有的行为）。
          analyzeEntry("/Users/tester/Library", 0, false),
          analyzeEntry(mail, 0, false),
          analyzeEntry(`${mail}/partial.mbox`, 320 * MB),
        ]),
        { Progress: { file_count: 1, total_size: 320 * MB } },
        gate("skip"),
        { SkippedNoPermission: { path: mail } },
        { Progress: { file_count: 0, total_size: 0 } },
        "Finished",
      ],
      deferred: "run1",
      result: analyzeCompleted(sampleTree()),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();

  // Mail 在 Library 层之下：先下钻（顶层显示的是 Library）。
  await page.getByRole("button", { name: "进入 Library" }).click();
  // 第一段：标记成功。
  await page.getByRole("checkbox", { name: mail }).check();
  await expect(page.getByText(/已标记 1 项/)).toBeVisible();

  // 第二段：skip 到达 → 该路径从树摘除、标记撤销、权限区出现。
  await releaseGate(page, "skip");
  await expect(page.getByText(/已标记 1 项/)).toHaveCount(0);
  await expect(page.getByRole("checkbox", { name: mail })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /因权限跳过 1 项/ })).toBeVisible();
});

test("取消后进 partial：半截树可浏览，标记项仍无法删除", async ({ page }) => {
  // 三道一起断言：按钮 disabled + 命令面板无「删除标记」+ 未发出 classify_marked。
  // 只断言按钮 disabled 有风险——marked 为空时它本来就 disabled。
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [
        entryBatch([
          analyzeEntry("/Users/tester/big.zip", 200 * MB),
        ]),
        { Progress: { file_count: 1, total_size: 200 * MB } },
      ],
      deferred: "run1",
      // 取消：completed=false、无树。前端据**形状**判定，不匹配文案。
      result: analyzeCancelled(),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();

  // 标记一项后取消。
  await page.getByRole("checkbox", { name: "/Users/tester/big.zip" }).check();
  await expect(page.getByText(/已标记 1 项/)).toBeVisible();
  await page.getByRole("button", { name: "取消" }).click();
  await releaseDeferred(page, "run1");

  // partial：进度行换成「已取消 · 结果不完整」。
  await expect(page.getByText(/已取消 · 结果不完整/)).toBeVisible();
  // 半截树仍可浏览。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();
  // 三道删除禁用判据。
  await expect(page.getByRole("button", { name: "删除标记" })).toHaveCount(0);
  await page.keyboard.press("Meta+k");
  await expect(page.getByPlaceholder(/搜索|命令/)).toBeVisible();
  await expect(page.getByText("删除标记", { exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");
  expect(await callsFor(page, "classify_marked")).toHaveLength(0);
});

test("取消走定向取消命令，不走通用 cancel_scan", async ({ page }) => {
  // cancel_scan 对「最近启动的那个操作」置位，analyzing 期任何命令都会顶掉那个槽，
  // 使这一下取消落到别人身上（KTD8/R16）。
  //
  // 断言的是**这一次点击引起的增量**，不是 cancel_scan 的全程计数：切到分析 tab 时
  // Clean 组件会清理它自己的扫描（调一次 cancel_scan），那与本判据无关。
  await gotoAnalyzeLive(page);
  const scanCancelsBefore = (await callsFor(page, "cancel_scan")).length;

  await page.getByRole("button", { name: "取消" }).click();

  expect(await callsFor(page, "cancel_analyze")).toHaveLength(1);
  expect(await callsFor(page, "cancel_scan")).toHaveLength(scanCancelsBefore);
});

test("根不可读时回 idle 并报错，不显示为「分析完成 0 B」", async ({ page }) => {
  // 流式后前端自行合成根节点，故 tree 恒非空——旧的 `if (tree) setPhase("ready")` 分流
  // 会让这条路径显示成「分析完成」。相位须由 promise 的失败决定（R13）。
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [{ Progress: { file_count: 0, total_size: 0 } }],
      error: "分析根目录无访问权限",
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();

  await expect(page.getByRole("alert")).toContainText("分析根目录无访问权限");
  // 回 idle：起始按钮重新出现，且不显示已完成的层数据。
  await expect(page.getByRole("button", { name: "分析主目录" })).toBeVisible();
});

test("finalize 用权威树替换增量树，且不把导航重置到根", async ({ page }) => {
  // 权威树与事件流构造的树**有意不同**：权威树含一个只在 result 里出现的兄弟节点。
  // 不这样构造，「用权威树替换」与「压根没替换」都会通过，rAF 覆写权威树的缺陷也测不出。
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [
        entryBatch([
          analyzeEntry("/Users/tester/Movies", 0, false),
          analyzeEntry("/Users/tester/Movies/x.mov", 300 * MB),
        ]),
        { Progress: { file_count: 1, total_size: 300 * MB } },
        gate("done"),
        "Finished",
      ],
      deferred: "run1",
      result: analyzeCompleted(sampleTree()),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();

  // 先下钻到 Movies 层。
  await page.getByRole("button", { name: "进入 Movies" }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies/x.mov" })).toBeVisible();

  // 让分析完成。
  await releaseGate(page, "done");
  await releaseDeferred(page, "run1");
  await expect(page.getByRole("button", { name: "重新分析" })).toBeVisible();

  // 导航未回到根：仍在 Movies 层（R14——GUI 用绝对路径做坐标，finalize 不会让它失效）。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/Movies/x.mov" })).toBeVisible();
  // 回到根后能看到**只在权威树里**存在的兄弟节点，证明替换真的发生了。
  await page.getByRole("button", { name: "tester", exact: true }).click();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();
});

test("上一轮的迟到 entry 批不进入本轮的树", async ({ page }) => {
  // 留存 channel 句柄向**第一次** analyze 调用推事件，是测这条竞态的唯一途径。
  //
  // 关键：第二轮必须仍在 **analyzing** 相位（此时 `live` 非 null），否则 resolve 后
  // `live` 已置 null，那道守卫就独自兜住了污染，`runId` 令牌成为冗余——测试会绿，
  // 但它验的不是自己声称的那道护栏。第二轮用 deferred 悬挂以停在 analyzing。
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      sequence: [
        {
          events: [
            entryBatch([analyzeEntry("/Users/tester/round1.bin", 111 * MB)]),
            { Progress: { file_count: 1, total_size: 111 * MB } },
          ],
          deferred: "run1",
          result: analyzeCancelled(),
        },
        {
          events: [
            entryBatch([analyzeEntry("/Users/tester/round2.bin", 222 * MB)]),
            { Progress: { file_count: 1, total_size: 222 * MB } },
          ],
          deferred: "run2",
          result: analyzeCompleted(sampleTree()),
        },
      ],
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();

  // 取消第一轮并开第二轮；第二轮停在 analyzing（live 非 null）。
  await page.getByRole("button", { name: "取消" }).click();
  await releaseDeferred(page, "run1");
  await expect(page.getByText(/已取消 · 结果不完整/)).toBeVisible();
  await page.getByRole("button", { name: "重新分析" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/round2.bin" })).toBeVisible();

  // 向第一轮的 channel（invocation 0）推一条迟到批次。此刻 live 非 null，故拦住它的
  // 只能是轮次令牌——这条断言因此真正压迫那道护栏。
  //
  // 变异验证记录：`runId` 令牌在两处（事件 handler 与 commitPending），是纵深防御。
  // 只破坏其中一处时本测试仍绿（另一处兜住了）；两处都破坏才变红。故它压迫的是这对
  // 守卫的**合集**，不是单独任一处——改动其中一处时不要以为本测试会替你兜住。
  await emitTo(page, "analyze", 0, [
    entryBatch([analyzeEntry("/Users/tester/ghost.bin", 999 * MB)]),
  ]);
  await expect(page.getByRole("checkbox", { name: "/Users/tester/ghost.bin" })).toHaveCount(0);
  await expect(page.getByRole("checkbox", { name: "/Users/tester/round2.bin" })).toBeVisible();
});

test("事件门在门名不存在时抛错，不静默通过", async ({ page }) => {
  // 护栏自身的测试：releaseGate 静默 no-op 会让测试靠时序侥幸通过。
  await gotoAnalyzeLive(page);
  await expect(releaseGate(page, "nonexistent")).rejects.toThrow(/Event gate is not waiting/);
});

test("同批驱动原语在门名或 deferred 不存在时抛错，不静默通过", async ({ page }) => {
  // 与上一条同理，但覆盖 releaseGateThenDeferred 的**两道**入参校验。它是「取消保尾批」
  // 那条测试唯一的施压装置（见 :1358），一旦某道校验退化成静默 no-op，那条测试会退回
  // 假绿而没有任何信号——护栏之护栏因此必须覆盖两个参数，不能只测门。
  await gotoAnalyzeLive(page);
  await expect(releaseGateThenDeferred(page, "nonexistent", "run1")).rejects.toThrow(
    /Event gate is not waiting/,
  );
  // 门存在但 deferred 不存在：门已被投递后才发现 deferred 缺失，仍须抛错而非吞掉。
  await expect(releaseGateThenDeferred(page, "mid", "nonexistent")).rejects.toThrow(
    /Deferred mock is not waiting/,
  );
});

test("丢批时对账告警出现，且以恒等而非容差判定", async ({ page }) => {
  // R15/KTD4：Progress 是在线对账探针，判据是恒等。原实现只查「前端超过后端」，
  // 于是**丢批**（前端偏小）永久静默——而那正是批量推送最需要被发现的失效模式（评审 #1）。
  // 后端已改为发 Progress 前先 flush 当前批，故两边覆盖同一批 entry，可严格相等比较。
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      // 后端声称 2 个文件 300 MiB，却只交付 1 个 100 MiB 的 entry：模拟一整批丢失。
      events: [
        entryBatch([analyzeEntry("/Users/tester/a.bin", 100 * MB)]),
        { Progress: { file_count: 2, total_size: 300 * MB } },
      ],
      deferred: "hold",
      result: analyzeCompleted(sampleTree()),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 2 个文件/)).toBeVisible();

  // 告警须指出双方数字，让用户知道以完成后的权威结果为准（不阻断浏览）。
  const warn = page.getByRole("status");
  await expect(warn).toContainText("实时树与后端统计不一致");
  await expect(warn).toContainText("本地 1 个文件");
  await expect(warn).toContainText("后端 2 个文件");
  // 告警不是错误：浏览继续可用，已交付的那一行仍在。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/a.bin" })).toBeVisible();
});

test("取消时已送达但未跨帧提交的批次仍并入 partial 树", async ({ page }) => {
  // 评审 #4：取消分支原先无条件 stopPendingCommits()，把已经送达、只是还没等到下一帧的
  // 批次直接丢掉——partial 树因此比实际扫描进度更残缺，用户在这些行上的标记一并消失。
  //
  // 构造：entry 批与取消 resolve 落在同一轮，且不给页面额外交互机会去跑掉那一帧。
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      events: [
        entryBatch([analyzeEntry("/Users/tester/first.bin", 100 * MB)]),
        { Progress: { file_count: 1, total_size: 100 * MB } },
        gate("tail"),
        entryBatch([analyzeEntry("/Users/tester/tail.bin", 400 * MB)]),
      ],
      deferred: "run1",
      result: analyzeCancelled(),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  await expect(page.getByText(/分析中 · 1 个文件/)).toBeVisible();

  // 放行尾批并在**同一批微任务内**结束分析：两者分成两次 evaluate 会让 rAF 抢先提交，
  // 那样撤销实现后测试依旧绿（本仓亲历的假绿），护栏就没被压迫到。
  await releaseGateThenDeferred(page, "tail", "run1");
  await expect(page.getByText(/已取消 · 结果不完整/)).toBeVisible();

  // 两行都必须在 partial 树里——尾批不得因为「还没到下一帧」被丢弃。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/first.bin" })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: "/Users/tester/tail.bin" })).toBeVisible();
});

test("上一轮的归因标签不贴在本轮 analyzing 期的行上", async ({ page }) => {
  // 本轮引入的可见缺陷（评审 #6）：归因 effect 只在 ready 取数，但行现在 analyzing 期就渲染，
  // 而 startAnalyze 原先不清 attributionByPath——第二轮建树期同名路径会顶着上一轮的分类标签。
  //
  // 判据纪律：必须先断言第二轮**确有行**再断言标签，否则「层是空的」也会让「看不到系统缓存」
  // 成立——最初写这条时正是踩了那个恒绿陷阱（行数为 0 而测试通过）。
  const caches = "/Users/tester/Caches";
  const tree = dirNode(FAKE_HOME, "tester", 300 * MB, {
    children: [dirNode(caches, "Caches", 300 * MB)],
  });
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: {
      sequence: [
        {
          events: [
            entryBatch([analyzeEntry(caches, 0, false)]),
            { Progress: { file_count: 0, total_size: 0 } },
            "Finished",
          ],
          result: analyzeCompleted(tree),
        },
        {
          events: [
            entryBatch([analyzeEntry(caches, 0, false)]),
            { Progress: { file_count: 0, total_size: 0 } },
          ],
          deferred: "run2",
          result: analyzeCompleted(tree),
        },
      ],
    },
    attribute_nodes: {
      result: nodeAttributions([caches], {
        [caches]: { category: "系统缓存", safety: "Safe" },
      }),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();
  // 第一轮 ready：归因确实拿到并渲染（先证明标签会出现，否则第二轮的缺席不说明问题）。
  await expect(page.getByText("系统缓存")).toBeVisible();

  await page.getByRole("button", { name: "重新分析" }).click();
  await expect(page.getByText(/分析中 · 0 个文件/)).toBeVisible();
  // 行确实在（压迫护栏的前置条件），但标签必须已回落为中性「未识别」。
  await expect(page.getByRole("checkbox", { name: caches })).toBeVisible();
  await expect(page.getByText("系统缓存")).toHaveCount(0);
  await expect(page.locator(".attribution")).toHaveText("未识别");
});
