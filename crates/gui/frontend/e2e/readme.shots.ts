import { test, expect, type Page } from "@playwright/test";
import { installTauriMock } from "./support/tauri-mock";
import {
  defaultHandlers,
  scanStream,
  scanResult,
  scanItem,
  dirNode,
  analyzeStream,
  analyzeCompleted,
  largeFileReport,
  nodeAttributions,
  FAKE_HOME,
} from "./support/fixtures";

// README 门面截图生成器。
//
// 为什么走 Playwright 而不是 screencapture：截图需要的是「界面长什么样」，而 e2e 装置里
// 已经有真实 Chromium 渲染真实 Svelte 组件、Tauri IPC 被 mock 拦截（见 playwright.config.ts）。
// 这条路完全不碰 macOS 的 TCC/录屏权限，故在任何环境都可复现——包括 CI 与无图形会话的机器。
// 曾误以为「拿不到录屏权限 ⇒ 截图只能由人工做」，那是把一条路的限制当成了唯一的路。
//
// 跑法：`pnpm shots`。产物落 docs/images/，末尾一条用例与 README 引用双向对账。
//
// 本文件是 *.shots.ts 而非 *.spec.ts，故不进 `pnpm e2e`（playwright.config 的 testMatch 按
// PW_SHOTS 在两种后缀间分流）——截图脚本随界面演进而失效属正常，不该让 CI 变红；
// 真正的行为断言在 *.spec.ts 里。代价要说清楚：本文件因此**无 CI 守护**，
// 界面改版后旧图会静默留在 README 里，只有人重跑 `pnpm shots` 才会发现。
// 已知取舍，不是遗漏——但下一个人若想加 CI 门禁，请连带解决「截图正确性无法机械判定」。
//
// 数据刻意用真实路径与真实量级：门面截图里出现 `/Library/Caches/a` 这类占位会让人怀疑
// 整个工具的成色，而这些数字本身就是产品叙事的一部分。clean 用例更进一步——分类、
// 安全档与 impact/recovery 必须逐字来自 clean_rules.toml（见该用例注释）。

const MB = 1024 * 1024;
const GB = 1024 * MB;
const OUT = "../../../docs/images";

// 产物清单：文件名 → README 里必须存在的引用。是本文件与 README 之间唯一的契约。
// 没有它时，改一个截图名字会同时留下孤儿 PNG 和 README 里的 404 图片，而 `pnpm shots`
// 照样绿——两侧都不报错（跨模型对抗评审指出）。收尾用例据此双向校验。
const SHOTS = [
  "gui-clean",
  "gui-clean-expanded",
  "gui-analyze-large-files",
  "gui-purge",
] as const;

// 模块加载时刻，即任何截图落盘之前。收尾对账用它区分「本轮产物」与「上一轮的陈旧图」。
const RUN_STARTED = Date.now();

// 视口 = Tauri 声明的默认窗口尺寸（crates/gui/tauri.conf.json: width 960 / height 680）。
// 曾写 1280×800 并注为「Tauri 窗口默认尺寸量级」——那是错的，实测配置是 960×680。
// 这不只是数字问题：门面图应当代表用户**首次打开时真正看到的窗口**，在更宽的视口下
// 换行、截断、底部操作区拥挤等真实布局问题都会被隐藏，README 就成了一张过于乐观的图。
// （跨模型对抗评审独立发现，本地五个评审者都漏了。）
test.use({ viewport: { width: 960, height: 680 } });

// 关动效是**正确性开关而非无障碍偏好**：相位切换走 lib/transition.ts 的
// `document.startViewTransition`，过渡期浏览器把旧帧作为伪元素覆盖层压在新 DOM 之上。
// 于是 DOM 与像素解耦——任何基于 DOM 的等待（按钮出现/消失）都会**正确地**立即满足，
// 而屏幕上仍是新旧叠加的撕裂帧：「扫描中…」与「重新扫描」并存、行文字双重描边
// （首版 5 张里坏了 3 张，且当时 3 条用例全绿）。这类缺陷等待条件治不了，只能消除过渡本身。
//
// 必须用 page.emulateMedia 而非 test.use({reducedMotion})：后者在本仓 Playwright 1.61
// 配置下不生效——实测页内 matchMedia 仍报 false（换成 emulateMedia 后才 true）。
// 生效后一次关掉三层动效：View Transition 走 transition.ts 的瞬切分支、tokens.css 把所有
// transition/animation 压到 0.001ms、骨架 shimmer 停转，每次运行产出同一帧。
test.beforeEach(async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
});

// 截图前的稳定判据：必须是**正向**的。
//
// 曾用 `取消按钮 detached` 表达「扫描已结束」，但 detached 对「尚未出现」同样成立——
// 判据在扫描开始前就满足，等于没等。凡以元素缺席为条件的等待都分不清「已结束」与
// 「未开始」，故一律断言只在目标相位存在的**正向证据**：results 相位特有的主行动按钮。
// 同类缺陷本轮在展开态判据上又犯了一次（见 clean 用例），可见这不是一次性失误而是易犯的形。
//
// 光有相位判据仍不够，还有一层动画：StreamingList 的 `animate:flip` 在完成期做一次体积降序
// settle，其 250ms 是 JS 侧传参，不受 prefers-reduced-motion 的 CSS 覆盖约束（那只压
// transition-duration/animation-duration）。按钮已可点时行还在飞，拍下来就是分类之间空出
// 一大片的半途布局——这一层由 shoot() 的 `animations: "disabled"` 兜住。
async function cleanSettled(page: Page) {
  await expect(page.getByRole("button", { name: /移入废纸篓 · 释放/ })).toBeEnabled();
}

/**
 * 截图统一出口：把动画快进到终态，并在落盘前核对两个**前提**。
 *
 * 为什么需要自检：本文件是一个断言 DOM、产出像素的机制，两者可以解耦——首版三条用例
 * 全绿、退出码 0，而 5 张产物里 3 张是扫描中的骨架屏。绿灯不代表图对。
 *
 * ① 关动效已生效。整个修复以它为地基，而 `test.use({reducedMotion})` 在本仓静默失效过
 *    （见文件开头），所以每次截图前实测页内 matchMedia，不相信「配置写了就一定生效」。
 *    已用攻击验证：注释掉 emulateMedia 后三条用例全部以此断言失败。
 * ② 不在扫描/分析途中。所有坏图的共同特征就是相位未落定，故直接断言进行态的证据缺席。
 *    这里用「缺席」是安全的——调用点已先用正向判据（cleanSettled / 重新分析可点）
 *    确认到达了终态相位，此处只是复核，不像早先那样拿缺席**代替**正向证据。
 *
 * 刻意**不做**的两件事，各有实测依据：
 * - 不做 PNG 体积下界。实测扫描态骨架屏与正常 results 态的 gui-clean.png 都是 50 KB，
 *   二者熵相近，体积区分不了好坏——那会是一道假护栏，比没有更糟。
 * - 不引入 toHaveScreenshot 像素基线。本文件的定位是「随界面演进而失效属正常」，
 *   基线会把每次正常改版都变成需人工批准的红灯。
 * 结论：能机械判定的是前提，不是「图好不好看」。后者仍需人眼过一遍——
 * 这条限制写在这里，免得下一个人误以为绿灯等于图对。
 */
async function shoot(page: Page, name: (typeof SHOTS)[number]) {
  expect(
    await page.evaluate(() => matchMedia("(prefers-reduced-motion: reduce)").matches),
    "关动效未生效——View Transition 会叠加旧帧，产出撕裂的门面图",
  ).toBe(true);
  await expect(
    page.getByRole("button", { name: "取消" }),
    `${name}: 仍在扫描/分析途中，会拍到骨架行与空分类`,
  ).toHaveCount(0);
  await page.screenshot({ path: `${OUT}/${name}.png`, animations: "disabled" });
}

test("shot: clean 决策面孔与展开后的审查面孔", async ({ page }) => {
  // 夹具必须**只用 clean_rules.toml 真实存在的分类、安全档与 impact/recovery 原文**。
  // README 紧挨这张图承诺「规则全部公开、你不必读代码就能审计它会动哪些文件」，
  // 门面图若出现规则表里不存在的分类（曾编过「Xcode 缓存」「IDE 缓存」）或不可能出现的
  // 安全档（clean 表全部 Safe，由 rules.rs 的 clean_rules_all_safe 契约钉死），
  // 就是拿截图伪证一个可审计性承诺——比图不好看严重得多。
  // 体积是唯一可自由编的维度：它取决于用户机器，不由规则表决定。
  const items = [
    scanItem(`${FAKE_HOME}/Library/Caches`, 12.8 * GB, {
      category: "系统缓存",
      impact: "应用缓存被清空，下次使用时自动重建；极少数应用可能在此存放非缓存数据",
      recovery: "无需操作，应用会按需自动重新生成",
    }),
    scanItem(`${FAKE_HOME}/Library/Logs`, 2.4 * GB, {
      category: "系统缓存",
      impact: "历史日志被删除，不影响应用运行，仅丢失过往诊断记录",
      recovery: "无需操作，应用会继续写入新日志",
    }),
    scanItem("/tmp", 340 * MB, {
      category: "系统缓存",
      impact: "临时文件被删除，正在运行的程序会按需重新生成",
      recovery: "无需操作，系统按需重建",
    }),
    scanItem(`${FAKE_HOME}/Library/Caches/Google/Chrome`, 3.1 * GB, {
      category: "浏览器缓存",
      impact: "网页缓存被清空，首次访问网站会重新下载资源、略慢几秒；不影响书签/密码/历史",
      recovery: "无需操作，浏览时自动重建",
    }),
    scanItem(`${FAKE_HOME}/Library/Caches/com.apple.Safari`, 1.9 * GB, {
      category: "浏览器缓存",
      impact: "网页缓存被清空，首次访问网站会重新下载资源、略慢几秒；不影响书签/密码/历史",
      recovery: "无需操作，浏览时自动重建",
    }),
  ];
  await installTauriMock(page, {
    ...defaultHandlers(),
    scan_clean: { events: scanStream(items), result: scanResult(items) },
  });
  await page.goto("/");

  // 必须等到**扫描完成**：scanning 相位会预置一批期待分类的骨架行（显示 0 B），
  // 底部按钮还是「取消」——半途截图会拍到空分类，门面上看起来像「什么都没扫到」。
  await cleanSettled(page);
  // 折叠态即决策面孔：分类名 + 体积 + 证据短句，答「值不值删」。
  await page.getByRole("button", { name: /系统缓存/ }).waitFor();
  await shoot(page, "gui-clean");

  // 展开换一副面孔答「它到底是什么」：完整路径 + impact/recovery 全文。
  await page.getByRole("button", { name: /系统缓存/ }).click();
  // 判据必须与展开态**互斥**：不能用「命令行等价」——它的渲染条件是
  // `hasItems && !scanning`（StreamingList.svelte:84），不含 expanded，故折叠态就已存在，
  // 点击前即满足，等于没等（评审两名独立评审者同时指出；与本文件开头记的 detached 缺陷同类）。
  // 完整路径只在 `expanded.has(cat.name) && !scanning` 分支内渲染（同文件 :146），是真正的展开证据。
  await page.getByText(`${FAKE_HOME}/Library/Caches`, { exact: true }).waitFor();
  await shoot(page, "gui-clean-expanded");
});

test("shot: analyze 树导航与大文件清单", async ({ page }) => {
  // 三个大文件必须作为叶子真实存在于树中：LargeFiles.svelte:62 用
  // `report.files.filter((f) => existsInTree(f.path))` 过滤——清单与树同源于后端那一棵树，
  // 列出树里不存在的路径会被静默滤掉（表现为「大文件 · 0 项」）。
  const XCODE_XIP = `${FAKE_HOME}/Downloads/Xcode_16.4.xip`;
  const RECORDING = `${FAKE_HOME}/Movies/screen-recording-2026-07.mov`;
  const DOCKER_RAW = `${FAKE_HOME}/Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw`;

  const tree = dirNode(FAKE_HOME, "tester", 186 * GB, {
    children: [
      dirNode(`${FAKE_HOME}/Library`, "Library", 94 * GB, {
        children: [
          dirNode(`${FAKE_HOME}/Library/Developer`, "Developer", 61 * GB),
          dirNode(`${FAKE_HOME}/Library/Caches`, "Caches", 22 * GB),
          dirNode(`${FAKE_HOME}/Library/Containers`, "Containers", 11 * GB, {
            children: [
              dirNode(DOCKER_RAW, "Docker.raw", 3.8 * GB, { is_file: true }),
            ],
          }),
        ],
      }),
      dirNode(`${FAKE_HOME}/code`, "code", 48 * GB, {
        children: [
          dirNode(`${FAKE_HOME}/code/monorepo`, "monorepo", 31 * GB),
          dirNode(`${FAKE_HOME}/code/experiments`, "experiments", 17 * GB),
        ],
      }),
      dirNode(`${FAKE_HOME}/Downloads`, "Downloads", 27 * GB, {
        children: [dirNode(XCODE_XIP, "Xcode_16.4.xip", 7.9 * GB, { is_file: true })],
      }),
      dirNode(`${FAKE_HOME}/Movies`, "Movies", 17 * GB, {
        children: [
          dirNode(RECORDING, "screen-recording-2026-07.mov", 4.3 * GB, { is_file: true }),
        ],
      }),
    ],
  });
  const bigFiles = [
    { path: XCODE_XIP, size: 7.9 * GB },
    { path: RECORDING, size: 4.3 * GB },
    { path: DOCKER_RAW, size: 3.8 * GB },
  ];
  await installTauriMock(page, {
    ...defaultHandlers(),
    analyze: { events: analyzeStream(412_338, 186 * GB), result: analyzeCompleted(tree) },
    large_files: { result: largeFileReport(bigFiles) },
    // 归因让清单显示「命中了哪条规则」而非一片「未识别」——Docker.raw 命中 Risky
    // 规则，正好在门面上展示「危险项会被标出来」这件事。
    attribute_nodes: {
      result: nodeAttributions(
        bigFiles.map((f) => f.path),
        { [DOCKER_RAW]: { category: "Docker", safety: "Risky" } },
      ),
    },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "分析" }).click();
  await page.getByRole("button", { name: "分析主目录" }).click();

  // analyze 的正向证据与 clean/purge 不同：ready 相位才渲染「重新分析」。
  // analyzing 期整屏是骨架行，只有顶部总量与底部「分析中 · N 个文件」，拍到就是一张空白屏。
  await expect(page.getByRole("button", { name: "重新分析" })).toBeEnabled();
  await page.getByRole("button", { name: "进入 Library" }).waitFor();

  // 只出「树 + 大文件清单」这一张：清单展开态是纯增量（同一棵树多一个区块），
  // 单独再出一张折叠态会让 README 里并排两张几乎一样的图。故不留未被引用的产物。
  // 大文件清单是惰性区块，展开后按体积降序列出跨层大文件。
  await page.getByRole("button", { name: /大文件/ }).click();
  // 归因是**第二个异步跳**：清单先渲染（路径 title 立即可见），随后 attribute_nodes 返回才把
  // 「未识别」换成命中的规则分类（LargeFiles.svelte:100-101）。等路径 title 只证明第一跳到了，
  // 而 README 的 alt 文案恰恰承诺了 Docker.raw 被标为危险项。
  // 故判据必须是归因标签自身：AttributionTag 命中时才渲染这个 title（AttributionTag.svelte:26）。
  //
  // 用 toBeInViewport 而非 toBeVisible：大文件区块在 Shell 的 overflow-y:auto 列表区底部，
  // visible 是渲染树属性、screenshot 拍的是视口，两者在滚动容器里解耦——960×680 余量很小，
  // 上方内容一长高，这一行就会静默滚出画面而判据仍成立（评审指出）。
  await expect(page.getByTitle(/归属清理分类：Docker/)).toBeInViewport();
  await shoot(page, "gui-analyze-large-files");
});

test("shot: purge 开发产物", async ({ page }) => {
  const workspace = `${FAKE_HOME}/code`;
  const items = [
    scanItem(`${workspace}/engine/target`, 9.6 * GB, {
      category: "Rust",
      safety: "Moderate",
      impact: "该项目的构建产物被清空，下次构建为全量冷编译",
      recovery: "在项目目录运行 cargo build",
    }),
    scanItem(`${workspace}/cli-tool/target`, 3.2 * GB, {
      category: "Rust",
      safety: "Moderate",
      impact: "该项目的构建产物被清空，下次构建为全量冷编译",
      recovery: "在项目目录运行 cargo build",
    }),
    scanItem(`${workspace}/monorepo/node_modules`, 2.7 * GB, {
      category: "Node.js",
      safety: "Moderate",
      impact: "该项目的依赖被清空，需重新安装",
      recovery: "在项目目录运行 npm/pnpm/yarn install",
    }),
    scanItem(`${workspace}/api-server/node_modules`, 1.4 * GB, {
      category: "Node.js",
      safety: "Moderate",
      impact: "该项目的依赖被清空，需重新安装",
      recovery: "在项目目录运行 npm/pnpm/yarn install",
    }),
    scanItem(`${workspace}/ios-app/Pods`, 780 * MB, {
      category: "CocoaPods",
      safety: "Moderate",
      impact: "该项目的 CocoaPods 依赖被清空，需重新安装",
      recovery: "在项目目录运行 pod install",
    }),
  ];
  await installTauriMock(page, {
    ...defaultHandlers(),
    "plugin:dialog|open": { result: workspace },
    scan_purge: { events: scanStream(items), result: scanResult(items) },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "开发清理" }).click();
  await page.getByRole("button", { name: "选择目录" }).click();
  // 必须等目录选择的异步结果落地再点扫描：onMount 已把 target 预填为 userHome
  // （Purge.svelte:308），而「开始扫描」的门槛只是 `disabled={!target}`（:395）——
  // 即预填值就足以让按钮可点。若在 dialog 的 await 回来前点下去，扫的是主目录而非
  // 这里选中的 workspace，图上的目标路径与等价命令就都是错的。
  // 判据取 idle 态目标横条逐字渲染的路径（:340），与相位正交。
  await expect(page.getByText(workspace, { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "开始扫描" }).click();

  // 同 clean：等到 results 相位稳定再截，避免拍到 scanning 骨架。
  await cleanSettled(page);
  await page.getByRole("button", { name: /Rust/ }).waitFor();
  await shoot(page, "gui-purge");
});

// 收尾对账：产物集合 ↔ SHOTS 清单 ↔ README 引用，三者必须完全一致，且必须是**本轮**产物。
//
// 拦的是一个两侧都不报错的缺口：改一个截图名字会同时留下孤儿 PNG 和 README 里的 404 图片，
// 而 `pnpm shots` 照样绿（跨模型对抗评审指出）。本轮就真实发生过一次——曾多出一张
// gui-analyze.png 无人引用，靠人工比对才发现。
//
// mtime 那道断言不是多余的：只比对文件名集合的话，图存在但**陈旧**（截图用例挂了、
// 或压根没重新生成）依然全绿——名字集合恒真。实测「删掉一张图」会被名字集合拦住，
// 但「图还在只是没更新」拦不住，故补上时间维度（评审指出）。
//
// 顺序契约写在文件内的 serial 模式里，而不是只靠 `pnpm shots` 传 `--workers=1`：
// 后者是调用方的事，直接 `npx playwright test` 就绕过了，而 config 里是 fullyParallel: true。
test.describe.configure({ mode: "serial" });

test("产物与 README 引用对账", async () => {
  const fs = await import("node:fs/promises");
  const path = await import("node:path");

  const onDisk = (await fs.readdir(OUT)).filter((f) => f.endsWith(".png")).sort();
  expect(onDisk, "docs/images 下的 PNG 与 SHOTS 清单不一致（有孤儿或缺失产物）").toEqual(
    SHOTS.map((n) => `${n}.png`).sort(),
  );

  for (const name of SHOTS) {
    const { mtimeMs } = await fs.stat(`${OUT}/${name}.png`);
    expect(
      mtimeMs,
      `${name}.png 不是本轮生成的——截图用例可能失败或被跳过，README 里是陈旧的图`,
    ).toBeGreaterThanOrEqual(RUN_STARTED);
  }

  const readme = await fs.readFile(path.resolve(OUT, "../../README.md"), "utf8");
  for (const name of SHOTS) {
    expect(readme, `README 未引用 docs/images/${name}.png——生成了没人看的图`).toContain(
      `docs/images/${name}.png`,
    );
  }
});
