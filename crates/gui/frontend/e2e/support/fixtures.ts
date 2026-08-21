/**
 * E2E 夹具（U2 / R2 / R3）。事件流与命令响应工厂，类型逐字复用 `ipc.ts` 导出（KTD4）——
 * 夹具形状漂移即 TS 报错。含 `defaultHandlers()`：被测流程启动即触发的命令默认值
 * （check_fda authorized 是 U4/U5 到达主界面的前置；path 插件供 Analyze 的 userHome）。
 */
import type {
  ProgressEvent,
  AnalyzeEntry,
  AnalyzeEvent,
  AnalyzeOutcome,
  ScanResult,
  ScanItem,
  CategoryGroup,
  CategorySummary,
  CleanReport,
  CleanResponse,
  HistoryListing,
  HistorySummary,
  ProbeEntry,
  OverlappingRun,
  ProbeFailure,
  ProbeSummary,
  RestoreReport,
  RestoreStatus,
  DirNode,
  FdaStatus,
  SafetyLevel,
  PathSafety,
  NodeAttribution,
  LargeFileReport,
  AppInfo,
} from "../../src/lib/ipc";
import type { Handlers, HandlerSpec } from "./tauri-mock";

// ---- 单项 / 分组构造 ----

export function scanItem(
  path: string,
  size: number,
  opts: Partial<Pick<ScanItem, "category" | "safety" | "selected" | "impact" | "recovery">> = {},
): ScanItem {
  const safety: SafetyLevel = opts.safety ?? "Safe";
  return {
    path,
    size,
    safety,
    category: opts.category ?? "系统缓存",
    // 安全模型不变量：Risky 永不预选；其余默认预选（对齐 upsertFound 语义）。
    selected: opts.selected ?? safety !== "Risky",
    impact: opts.impact ?? "占用磁盘空间",
    recovery: opts.recovery ?? "下次使用时自动重建",
  };
}

export function scanResult(items: ScanItem[], skipped: string[] = []): ScanResult {
  const byCat = new Map<string, ScanItem[]>();
  for (const it of items) {
    const arr = byCat.get(it.category) ?? [];
    arr.push(it);
    byCat.set(it.category, arr);
  }
  const categories: CategoryGroup[] = [...byCat.entries()].map(([name, its]) => ({
    name,
    items: its,
    total_size: its.reduce((s, i) => s + i.size, 0),
    file_count: its.length,
  }));
  return {
    categories,
    total_size: items.reduce((s, i) => s + i.size, 0),
    file_count: items.length,
    skipped_no_permission: skipped,
  };
}

/** 从一批 ScanItem 生成一条真实形状的扫描事件流：Scanning → N×Found → CategoryDone → Complete。 */
export function scanStream(items: ScanItem[], opts: { error?: string } = {}): ProgressEvent[] {
  const events: ProgressEvent[] = [{ Scanning: { path: "/" } }];
  for (const it of items) {
    events.push({
      Found: {
        category: it.category,
        path: it.path,
        size: it.size,
        safety: it.safety,
        impact: it.impact,
        recovery: it.recovery,
        preselect: it.safety !== "Risky",
      },
    });
  }
  const byCat = new Map<string, ScanItem[]>();
  for (const it of items) byCat.set(it.category, [...(byCat.get(it.category) ?? []), it]);
  for (const [name, its] of byCat) {
    events.push({ CategoryDone: { category: name, total_size: its.reduce((s, i) => s + i.size, 0), count: its.length } });
  }
  if (opts.error) events.push({ Error: opts.error });
  events.push("Complete");
  return events;
}

/** clean/delete 的流：N×CleaningFile → CleaningDone。 */
export function cleanStream(paths: string[], freed: number, deleted?: string[]): ProgressEvent[] {
  const events: ProgressEvent[] = paths.map((p) => ({ CleaningFile: { path: p } }));
  events.push({ CleaningDone: { freed, count: (deleted ?? paths).length, deleted_paths: deleted ?? paths } });
  return events;
}

/**
 * 一份清理报告。
 *
 * 成功项**默认带废纸篓落点映射**（`trashed_to` + `trashed_ino` 成对），因为真实后端在移
 * 废纸篓成功且捕获成功时就是这样——默认值必须是常态，否则每个既有 spec 都在无意中测一条
 * 边缘路径。`noLanding` 显式列出「删成功但落点未捕获」的项（并发进程往废纸篓丢东西造成差集
 * 歧义、读不到 `~/.Trash`、stat 失败），分析器删除的提示要按这批项的多少改变措辞（R13）。
 */
export function cleanReport(
  paths: string[],
  sizePer: number,
  opts: { fail?: string[]; noLanding?: string[] } = {},
): CleanReport {
  const fail = new Set(opts.fail ?? []);
  const noLanding = new Set(opts.noLanding ?? []);
  const cleaned = paths.map((p) => {
    const success = !fail.has(p);
    // 落点与 inode 必须成对：缺一即视为未捕获（核心层语义），故夹具也只能成对给。
    const landed = success && !noLanding.has(p);
    return {
      path: p,
      size: sizePer,
      success,
      error: success ? null : "权限不足",
      trashed_to: landed ? `/Trash/${p}` : null,
      trashed_ino: landed ? 4242 : null,
    };
  });
  const success = cleaned.filter((c) => c.success);
  return {
    cleaned,
    total_freed: success.reduce((s, c) => s + c.size, 0),
    success_count: success.length,
    failure_count: cleaned.length - success.length,
  };
}

/**
 * clean/purge 命令响应（report + run_id）。默认给一个非空 run_id 使回执/toast 呈现「撤销清理」；
 * 传 `runId: null` 模拟无成功项/写账本失败 → 前端退回 Finder 手动放回。
 */
export function cleanResponse(
  paths: string[],
  sizePer: number,
  opts: { fail?: string[]; noLanding?: string[]; runId?: string | null } = {},
): CleanResponse {
  return {
    report: cleanReport(paths, sizePer, { fail: opts.fail, noLanding: opts.noLanding }),
    run_id: "runId" in opts ? (opts.runId ?? null) : "run-e2e-1",
  };
}

/**
 * 一次撤销的报告（RestoreReport）。按 status 组装 outcomes；前端从 outcomes 派生计数。
 * `restored` 放回、`skipped` 原址占用跳过、`alreadyAtOriginal` 已在原处（inode 证明）、
 * `failed` 放回失败。
 *
 * `alreadyAtOriginal` 与 `skipped` 必须能分别构造：二者在界面上是物理相反的两句话
 * （「已放回原处」vs「原位置已被占用」），共用一个参数就测不出措辞被互换。
 */
export function restoreReport(opts: {
  restored?: string[];
  skipped?: string[];
  alreadyAtOriginal?: string[];
  failed?: string[];
} = {}): RestoreReport {
  const mk = (paths: string[], status: RestoreStatus, error: string | null = null) =>
    paths.map((p) => ({ original: p, trashed_to: `/Trash/${p}`, status, error }));
  return {
    outcomes: [
      ...mk(opts.restored ?? [], "restored"),
      ...mk(opts.skipped ?? [], "skipped_target_occupied"),
      ...mk(opts.alreadyAtOriginal ?? [], "already_at_original"),
      ...mk(opts.failed ?? [], "failed", "跨卷 rename 失败"),
    ],
    dry_run: false,
  };
}

/** 空撤销报告（run_id 未命中/无落点）——前端据此退回 Finder 手动放回。 */
export function emptyRestoreReport(): RestoreReport {
  return { outcomes: [], dry_run: false };
}

// ---- 清理历史（账本回看 + 按需探测）----

const FAKE_LEDGER = "/Users/tester/.local/state/maccleaner/history.jsonl";

/**
 * 一条历史摘要。`freed` 默认由 `categories` 之和派生——**夹具内部的算术关系必须自洽**，
 * 否则「列表合计 == 各行之和」这类对账断言会结构性失效（本仓踩过示意计数与夹具内容不符的坑）。
 * 需要造不自洽的数据（测对账断言本身能红）时显式传 `freed`。
 */
export function historySummary(
  runId: string,
  opts: {
    timestamp?: number;
    command?: string;
    categories?: CategorySummary[];
    count?: number;
    freed?: number;
    restorableTotal?: number;
  } = {},
): HistorySummary {
  const categories = opts.categories ?? [{ name: "系统缓存", size: 1_000_000, count: 3 }];
  const derivedFreed = categories.reduce((s, c) => s + c.size, 0);
  const derivedCount = categories.reduce((s, c) => s + c.count, 0);
  return {
    run_id: runId,
    timestamp: opts.timestamp ?? 1_700_000_000,
    command: opts.command ?? "clean",
    freed: opts.freed ?? derivedFreed,
    count: opts.count ?? derivedCount,
    categories,
    // 默认「有落点」：多数用例关心的是可撤销那条路径；无落点用例显式传 0。
    restorable_total: opts.restorableTotal ?? derivedCount,
  };
}

/**
 * 历史列表返回体。`totalMatched` 省略时等于 entries 长度（未截断）；显式传更大的值即模拟截断，
 * 用于断言 UI 是否诚实披露「共 M 次」（同 `largeFileReport` 的先例）。
 */
export function historyListing(
  entries: HistorySummary[],
  opts: { totalMatched?: number; skippedLines?: number; ledgerPath?: string } = {},
): HistoryListing {
  return {
    entries,
    total_matched: opts.totalMatched ?? entries.length,
    skipped_lines: opts.skippedLines ?? 0,
    ledger_path: opts.ledgerPath ?? FAKE_LEDGER,
  };
}

/**
 * 一次探测的投影结果。默认「全部可放回」；各档显式传数字即可造出三种界面状态：
 * `restored > 0` → 可撤销；`alreadyAtOriginal > 0` 且 `restored === 0` → 已放回原处；
 * 两者皆 0 → 废纸篓中已无这些项。
 *
 * `totalProbed` 默认为五类计数之和——**恒等对账必须在夹具里就成立**。
 */
export function probeSummary(
  opts: {
    restored?: number;
    alreadyAtOriginal?: number;
    skippedTargetOccupied?: number;
    skippedTrashMissing?: number;
    failed?: number;
    totalProbed?: number;
    failureSample?: ProbeFailure[];
    sampleTruncated?: boolean;
    overlappingLaterRuns?: OverlappingRun[];
  } = {},
): ProbeSummary {
  const restored = opts.restored ?? 0;
  const alreadyAtOriginal = opts.alreadyAtOriginal ?? 0;
  const skippedTargetOccupied = opts.skippedTargetOccupied ?? 0;
  const skippedTrashMissing = opts.skippedTrashMissing ?? 0;
  const failed = opts.failed ?? 0;
  const sum =
    restored + alreadyAtOriginal + skippedTargetOccupied + skippedTrashMissing + failed;
  return {
    restored,
    already_at_original: alreadyAtOriginal,
    skipped_target_occupied: skippedTargetOccupied,
    skipped_trash_missing: skippedTrashMissing,
    failed,
    total_probed: opts.totalProbed ?? sum,
    failure_sample: opts.failureSample ?? [],
    sample_truncated: opts.sampleTruncated ?? false,
    overlapping_later_runs: opts.overlappingLaterRuns ?? [],
  };
}

/** 空探测摘要（run_id 未命中 / 无落点映射）。 */
export function emptyProbeSummary(): ProbeSummary {
  return probeSummary();
}

/**
 * 批量探测结果：把「run_id → 摘要」映射成后端的 `ProbeEntry[]` 形状。
 * 未列出的 run_id 不出现在结果里（后端对未命中回全零摘要，此处由调用方显式给）。
 */
export function probeEntries(byRunId: Record<string, ProbeSummary>): ProbeEntry[] {
  return Object.entries(byRunId).map(([run_id, summary]) => ({ run_id, summary }));
}

/** 所有传入 run_id 共用同一份摘要的批量结果（多数用例只关心"窗口都探到了什么"）。 */
export function probeEntriesAll(runIds: string[], summary: ProbeSummary): ProbeEntry[] {
  return runIds.map((run_id) => ({ run_id, summary }));
}

// ---- Uninstall 应用 ----

/** 构造一条已安装应用信息（move 7 第二段 / plan 021）。 */
export function appInfo(
  name: string,
  size: number,
  opts: Partial<Pick<AppInfo, "bundle_id" | "path" | "version">> = {},
): AppInfo {
  return {
    name,
    // 用 in 判断而非 ??：显式传 bundle_id: null（无 Info.plist 应用）不应被默认值覆盖。
    bundle_id: "bundle_id" in opts ? (opts.bundle_id ?? null) : `com.example.${name.toLowerCase()}`,
    path: opts.path ?? `/Applications/${name}.app`,
    size,
    version: opts.version ?? "1.0.0",
  };
}

// ---- Analyze 树 ----

export function dirNode(
  path: string,
  name: string,
  size: number,
  opts: { is_file?: boolean; children?: DirNode[] } = {},
): DirNode {
  return { path, name, size, is_file: opts.is_file ?? false, children: opts.children ?? [] };
}

/** analyze 流：Progress → Finished。 */
export function analyzeStream(fileCount: number, totalSize: number, skipped: string[] = []): AnalyzeEvent[] {
  return [
    ...skipped.map((path) => ({ SkippedNoPermission: { path } }) as AnalyzeEvent),
    { Progress: { file_count: fileCount, total_size: totalSize } },
    "Finished",
  ];
}

/** 一条 analyze entry（批量流的构件）。 */
export function analyzeEntry(
  path: string,
  size: number,
  isFile = true,
): AnalyzeEntry {
  return { name: path.slice(path.lastIndexOf("/") + 1), path, size, is_file: isFile };
}

/** 一批 entry 事件。批量是后端的实际推送形状（逐条 Entry 是 TUI 的）。 */
export function entryBatch(entries: AnalyzeEntry[]): AnalyzeEvent {
  return { EntryBatch: { entries } };
}

/**
 * `analyze` 的完成结果。取消用 `analyzeCancelled()`——两者在**形状**上可判别，
 * 前端不匹配错误文案。
 */
export function analyzeCompleted(tree: DirNode): AnalyzeOutcome {
  return { completed: true, tree };
}

/** `analyze` 的取消结果：无权威树，前端进 partial 相位。 */
export function analyzeCancelled(): AnalyzeOutcome {
  return { completed: false, tree: null };
}

// ---- FDA ----

export function fdaAuthorized(): FdaStatus {
  return { authorized: true, probes: [{ path: "/Library/Caches", status: { status: "readable" } }] };
}

export function fdaUnauthorized(): FdaStatus {
  return {
    authorized: false,
    probes: [
      { path: "/Library/Caches", status: { status: "no_permission" } },
      { path: "~/Library/Caches", status: { status: "readable" } },
    ],
  };
}

export function pathSafety(
  paths: string[],
  risky: string[] = [],
  evidenceByPath: Record<string, Pick<PathSafety, "impact" | "recovery">> = {},
): PathSafety[] {
  const riskySet = new Set(risky);
  return paths.map((path) => {
    const safety = (riskySet.has(path) ? "Risky" : "Safe") as SafetyLevel;
    const fallback =
      safety === "Risky"
        ? {
            impact: "归档含已发布 App 的 dSYM，删除后无法再符号化线上崩溃日志",
            recovery: "不可恢复（除非保留了对应构建的 dSYM 备份）",
          }
        : {
            impact: "应用缓存被清空，下次使用时自动重建",
            recovery: "无需操作，应用会按需自动重新生成",
          };
    return { path, safety, ...(evidenceByPath[path] ?? fallback) };
  });
}

const FAKE_HOME = "/Users/tester";

/**
 * Analyze 只读归因夹具（U2）。默认所有路径「未识别」（category/safety 皆 null）；
 * 命中项经 `hits` 覆盖为 { category, safety }。顺序与输入路径一致（后端契约）。
 */
/**
 * 大文件清单报告。`totalMatched` 省略时等于 files 长度（未截断）；显式传更大的值即模拟截断，
 * 用于断言 UI 是否诚实披露「共 M 项」。
 */
export function largeFileReport(
  files: { path: string; size: number }[],
  totalMatched?: number,
  threshold = 100 * 1024 * 1024,
): LargeFileReport {
  return {
    files,
    total_matched: totalMatched ?? files.length,
    threshold,
  };
}

export function nodeAttributions(
  paths: string[],
  hits: Record<string, { category: string; safety: SafetyLevel }> = {},
): NodeAttribution[] {
  return paths.map((path) => {
    const hit = hits[path];
    return {
      path,
      category: hit?.category ?? null,
      safety: hit?.safety ?? null,
    };
  });
}

/**
 * 被测流程启动即触发的命令默认值。测试用 `{ ...defaultHandlers(), <cmd>: <spec> }` 覆盖需要的项。
 * - check_fda authorized：App 挂载即调，决定能否进主界面（U4/U5 前置）。
 * - plugin:path|resolve_directory：Analyze 的 userHome() → homeDir() 走此插件命令（feasibility review）。
 * - cancel_scan/open_trash/open_fda_settings：无副作用默认，避免未注册 reject。
 */
export function defaultHandlers(): Handlers {
  return {
    check_fda: { result: fdaAuthorized() },
    scan_clean: { events: scanStream([]), result: scanResult([]) },
    clean: { events: [], result: cleanResponse([], 0, { runId: null }) },
    scan_purge: { events: scanStream([]), result: scanResult([]) },
    purge: { events: [], result: cleanResponse([], 0, { runId: null }) },
    undo: { result: emptyRestoreReport() },
    // Uninstall（plan 021）：进入 tab 即调 scan_uninstall；resolve_leftovers 选应用时触发。
    // uninstall 回 CleanResponse（U6）；默认 run_id 为 null，即「无可撤销目标」——既有 spec 不因
    // 多出一个撤销按钮而失配，需要撤销路径的用例显式给 runId。
    scan_uninstall: { result: [] as AppInfo[] },
    resolve_leftovers: { result: scanResult([]) },
    uninstall: { events: [], result: cleanResponse([], 0, { runId: null }) },
    // 原生目录选择器默认「取消」（resolve null）——选择成功的用例自行覆盖为目录路径。
    "plugin:dialog|open": { result: null },
    analyze: {
      events: analyzeStream(0, 0),
      result: analyzeCompleted(dirNode(FAKE_HOME, "tester", 0)),
    },
    // 定向取消：默认报告「确有分析可取消」。
    cancel_analyze: { result: true },
    classify_marked: { result: [] as PathSafety[] },
    // 归因默认空（全部「未识别」）：只读认知辅助，进入 ready 层即触发，不影响任何删除断言。
    attribute_nodes: { result: [] as NodeAttribution[] },
    // 大文件清单默认空：区块惰性加载（展开才调），默认值只为避免未注册 reject。
    large_files: { result: largeFileReport([]) },
    // delete_marked 与 clean/purge/orphans/uninstall 同形回 CleanResponse（U7/KTD6）。默认
    // run_id 为 null（无成功项即无账本行），既有 spec 不因多出一句提示而失配。
    delete_marked: { events: [], result: cleanResponse([], 0, { runId: null }) },
    cancel_scan: { result: null },
    open_trash: { result: null },
    open_fda_settings: { result: null },
    reveal_in_finder: { result: null },
    // 历史面 onMount 即发 list_history：任何顺手切到该 tab 的既有 spec 都会撞未注册 reject，
    // 故与 undo 同源地给一个空默认（mock 对未注册命令直接 throw，见 tauri-mock.ts）。
    list_history: { result: historyListing([]) },
    probe_run: { result: emptyProbeSummary() },
    probe_runs: { result: [] as ProbeEntry[] },
    "plugin:path|resolve_directory": { result: FAKE_HOME },
  };
}

export { FAKE_HOME };
// ScanItem 供各 spec 标注夹具工厂的返回类型（orphans.spec.ts 的 orphanItems() 即用它）。
// 曾漏掉这行：e2e/ 当时不在 tsconfig include 里，故 pnpm check 看不到这处坏导入。
export type { HandlerSpec, Handlers, ScanItem };
