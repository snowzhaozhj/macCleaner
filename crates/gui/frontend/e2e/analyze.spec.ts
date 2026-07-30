import { test, expect } from "@playwright/test";
import {
  callsFor,
  installTauriMock,
  lastCall,
  releaseDeferred,
} from "./support/tauri-mock";
import {
  defaultHandlers,
  analyzeStream,
  dirNode,
  cleanStream,
  cleanReport,
  pathSafety,
  nodeAttributions,
  largeFileReport,
  FAKE_HOME,
} from "./support/fixtures";

// U5 Analyze 流 E2E（R3 / SC5）。主干：分析→树渲染→标记→分级回查→删除；含 Risky type-to-confirm。

const MB = 1024 * 1024;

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
    analyze: { events: analyzeStream(1234, 500 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 500 * MB, skipped), result: sampleTree() },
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
        { events: analyzeStream(10, 500 * MB, ["/Users/tester/Library/Mail"]), result: sampleTree() },
        { events: analyzeStream(10, 500 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
    large_files: { result: largeFileReport(LARGE_FILES) },
  });

  // ready 相位已渲染完树（行内 ⚠ 高亮依赖前端常量而非后端回传阈值，故此刻已生效）。
  await expect(page.getByRole("checkbox", { name: "/Users/tester/big.zip" })).toBeVisible();
  expect(await callsFor(page, "large_files")).toHaveLength(0);
});

test("大文件清单只读：点击行不产生标记、不触发分级回查", async ({ page }) => {
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
        { events: analyzeStream(10, 800 * MB), result: sampleTree() },
        { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
        { events: analyzeStream(10, 800 * MB), result: sampleTree() },
        { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
    large_files: { result: largeFileReport(LARGE_FILES) },
    classify_marked: { result: pathSafety([target]) },
    delete_marked: {
      events: cleanStream([target], 300 * MB),
      result: cleanReport([target], 300 * MB),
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
    // 首次展开成功，删除后的重取失败。
    large_files: {
      sequence: [{ result: largeFileReport(LARGE_FILES) }, { error: "清单后端挂了" }],
    },
    classify_marked: { result: pathSafety([target]) },
    delete_marked: {
      events: cleanStream([target], 300 * MB),
      result: cleanReport([target], 300 * MB),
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
    classify_marked: { result: pathSafety([target]) }, // Safe
    delete_marked: { events: cleanStream([target], 100 * MB), result: cleanReport([target], 100 * MB) },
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

test("标记已知 Risky 项：规则证据可见→强制 type-to-confirm，删除携带口令", async ({ page }) => {
  const target = "/Users/tester/Library/Developer/Xcode/Archives";
  await gotoAnalyzeReady(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
    classify_marked: { result: pathSafety([target], [target]) }, // Risky
    delete_marked: { events: cleanStream([target], 100 * MB), result: cleanReport([target], 100 * MB) },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: tree },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
    classify_marked: {
      sequence: [
        { result: pathSafety([target]) },
        { result: pathSafety([target]) },
      ],
    },
    delete_marked: {
      events: cleanStream([target], 100 * MB),
      result: cleanReport([target], 100 * MB),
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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
    analyze: { events: analyzeStream(10, 800 * MB), result: sampleTree() },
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

