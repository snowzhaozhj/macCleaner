/**
 * clean_rules 的已知分类，作为 StreamingList 预印占位行 / SummaryHeader 图例的顺序（KTD2）。
 *
 * **必须与 `crates/core/src/clean_rules.toml` 的 category 集合一致**：漏掉某分类会导致其行在
 * 扫描中途才插入（行新增＝跳变，破坏防跳变）。`categories.test.ts` 直接读取该 TOML 做 parity
 * 断言——新增品类时测试会红，提示同步此处（取代仅靠注释的弱守卫，async-UI review P3）。
 */
export const KNOWN_CATEGORIES = ["系统缓存", "浏览器缓存"] as const;

/**
 * purge_rules 的已知分类（按规则表出现顺序），作用同上：Purge 路由的预印占位行 / 图例顺序。
 * **必须与 `crates/core/src/purge_rules.toml` 的 category 集合一致**——parity 断言见
 * `categories.test.ts`，多/少一个分类即红。
 */
export const KNOWN_PURGE_CATEGORIES = [
  "Node.js",
  "Rust",
  "Python",
  "Build Output",
  "Gradle",
  "Xcode",
  "CocoaPods",
  "Docker",
  "Java",
  "Homebrew",
  "Go",
  "Android",
  "JetBrains",
] as const;

/**
 * 应用本体的分类名，镜像 `mc_core::models::CATEGORY_APP_BUNDLE`（三面卸载共用，R9/KTD5）。
 *
 * 与上面两组不同，它不是"预印占位行的顺序"，而是一个**跨 IPC 的读取锚点**：卸载审查结果里
 * 哪一项是应用本体、撤销回执里本体有没有回到原址（R30）、删除成功后该不该把这个应用从列表
 * 剔除，三件事都以它定位。**Parity 断言见 `categories.test.ts`**（直接读 `core/src/models.rs`
 * 的常量定义比对），因为光靠注释的弱守卫在这里代价更高：字面量一旦漂移，前端会静默退化。
 *
 * 漂移时的退化方向是刻意选过的、两边都 fail-safe：定位不到本体 → 删除后不剪掉该应用
 * （宁可留一个已卸载的应用在列表里，也不误藏一个仍在装的），撤销回执 → 不对本体是否回位
 * 下任何结论（说"无法确认"而不是猜）。
 */
export const CATEGORY_APP_BUNDLE = "应用本体";

/**
 * 磁盘分析器手选删除项的分类名，镜像 `mc_core::models::CATEGORY_ANALYZER_SELECTION`
 * （三条分析器删除路径共用：TUI 两条 + GUI 一条，R8/KTD3）。
 *
 * 它**陈述来源**（这批路径由用户在磁盘分析器里手选），不陈述性质——那些路径是什么东西，
 * 是这个标签不知道的事。账本行刻意不含任何路径，各行全靠分类构成承载「这次删了什么」，
 * 故这个标签是用户回看历史时唯一能读到的来源线索。
 *
 * 前端目前不按它做行为分支（分析器删除的回执不提供就地撤销，无需定位某一项），
 * 镜像在此的作用是**让漂移可被发现**：它与 `CATEGORY_APP_BUNDLE` 一起纳入
 * `categories.test.ts` 的 parity 断言，后端改了字面量而前端没跟就会红。
 */
export const CATEGORY_ANALYZER_SELECTION = "磁盘分析器选中项";
