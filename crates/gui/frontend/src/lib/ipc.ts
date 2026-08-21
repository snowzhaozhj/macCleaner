/**
 * 后端命令契约集中封装。类型逐字对齐 mc-core serde 外部标签形状。
 * 每个命令一个薄 async 函数；流式命令创建 Channel 并挂 onmessage 回调。
 */
import { invoke, Channel } from "@tauri-apps/api/core";
import { homeDir } from "@tauri-apps/api/path";

// ---- 数据形状（serde 外部标签，逐字如下）----

export type SafetyLevel = "Safe" | "Moderate" | "Risky";

export type ProgressEvent =
  | { Scanning: { path: string } }
  | {
      Found: {
        category: string;
        path: string;
        size: number;
        safety: SafetyLevel;
        impact: string;
        recovery: string;
        preselect: boolean;
      };
    }
  | { CategoryDone: { category: string; total_size: number; count: number } }
  | { RuleProgress: { current: number; total: number; name: string } }
  | { SkippedNoPermission: { path: string } }
  | "Complete"
  | { Error: string }
  | { CleaningFile: { path: string } }
  | { CleaningDone: { freed: number; count: number; deleted_paths: string[] } };

/** 一条 analyze entry。批量推送（EntryBatch）用它承载每一项。 */
export type AnalyzeEntry = {
  name: string;
  path: string;
  size: number;
  is_file: boolean;
};

export type AnalyzeEvent =
  | { Entry: { name: string; path: string; size: number; is_file: boolean } }
  | { EntryBatch: { entries: AnalyzeEntry[] } }
  | { Progress: { file_count: number; total_size: number } }
  | { SkippedNoPermission: { path: string } }
  | "Finished";

export type DirNode = {
  path: string;
  name: string;
  size: number;
  children: DirNode[];
  is_file: boolean;
};

/**
 * `analyze` 的结构化结果。取消与失败在**形状**上可判别，前端不匹配错误文案：
 * completed=false 表示被取消（tree 为 null、权威槽未写入、半截树不得据以删除），
 * 真实失败才 reject。
 */
export type AnalyzeOutcome = {
  completed: boolean;
  tree: DirNode | null;
};

export type ScanItem = {
  path: string;
  size: number;
  safety: SafetyLevel;
  category: string;
  selected: boolean;
  impact: string;
  recovery: string;
};

export type CategoryGroup = {
  name: string;
  items: ScanItem[];
  total_size: number;
  file_count: number;
};

export type ScanResult = {
  categories: CategoryGroup[];
  total_size: number;
  file_count: number;
  // 因 Full Disk Access 缺失被跳过的路径（#23）。仅同步族扫描（orphans/uninstall）填充；
  // 流式族（clean/purge/analyze）恒空——它们的跳过走事件流。可选：兼容旧后端返回。
  skipped_no_permission?: string[];
};

/**
 * 一条清理结果。逐字对齐 mc-core `CleanedItem`。
 *
 * `trashed_to` / `trashed_ino` 是**落点映射**：移废纸篓且捕获成功时成对存在，否则双双为
 * null/缺席。捕获会失败——后端在「差集歧义（并发进程同时往废纸篓丢东西）、读不到 `~/.Trash`、
 * stat 落点失败」三种情形下诚实返回 None（见 `core/src/cleaner.rs` 的 `pick_new_trash_entry`）。
 * 永久删除恒无落点，但 GUI 无永久删除路径。
 *
 * 前端只用它数「有多少项真的能从历史页放回」（R13）：账本的放回引擎以落点路径 + inode 定位
 * 废纸篓里那个文件，没有映射就一定无法自动放回。**两字段都可选**，兼容不带它们的旧后端 JSON。
 */
export type CleanedItem = {
  path: string;
  size: number;
  success: boolean;
  error: string | null;
  trashed_to?: string | null;
  trashed_ino?: number | null;
};

export type CleanReport = {
  cleaned: CleanedItem[];
  total_freed: number;
  success_count: number;
  failure_count: number;
};

/**
 * 一项是否带**完整的**落点映射（`CleanedItem` 的伴生判据）。
 *
 * 路径与 inode **必须成对**，缺一即视为未捕获——核心层就是这么定的（inode 用来校验废纸篓里
 * 那个名字仍是当初删的那个文件；macOS 清空废纸篓后会复用名字，仅凭路径会误恢复无关同名文件）。
 * 只看 `trashed_to` 会把一个后端明确表示「捕获未完成」的项算成可放回。
 *
 * 放在 ipc.ts 而不是某个消费面里：这是**同一条判据**被多处消费（分析器删除的提示文案、卸载
 * 回执要不要给撤销入口），不是两个形状相似的东西。它曾是 `analyzer-delete-notice.ts` 的私有
 * 函数，于是卸载路由只好去看 `run_id` 是否为空——那条件放行了「账本有行、却一项落点都没记下」
 * 这个后端会真实产生的组合，按钮出现、点下去只拿到空恢复报告。判据一处实现是那个洞的根治。
 */
export function hasTrashLanding(item: CleanedItem): boolean {
  return (
    item.trashed_to !== null &&
    item.trashed_to !== undefined &&
    item.trashed_ino !== null &&
    item.trashed_ino !== undefined
  );
}

/**
 * 一份报告里**删除成功且带完整落点映射**的项数——即「有多少项真的可能从账本放回」的上限。
 *
 * 两个条件都必要：失败项从未离开原址（没有放回可谈），未捕获落点的项在废纸篓里但账本没有
 * 映射（只能手动放回）。`report` 为 null（命令层 reject，连报告都没拿到）时计 0，不编造。
 *
 * **它不等于「此刻还能放回」**：账本里的映射对已被清空的废纸篓恒为真，那要另经探测
 * （`probeRun`）。它只回答一个无需探测即可断言的事实——`=== 0` 时一定放不回来。
 */
export function trashLandingCount(report: CleanReport | null): number {
  return (report?.cleaned ?? []).filter((c) => c.success && hasTrashLanding(c)).length;
}

/**
 * clean/purge 命令的响应：清理报告 + 本次账本条目 run_id（供回执一键撤销精确命中）。
 * `run_id` 为 null 表示无可撤销目标（无成功项或写账本失败）——前端据此不显示「撤销清理」，
 * 退回「在访达中恢复」手动路径。
 */
export type CleanResponse = {
  report: CleanReport;
  run_id: string | null;
};

/**
 * 单项恢复状态。逐字对齐 mc-core `RestoreStatus`（serde snake_case）。
 * skipped_* 与 already_at_original 表示安全跳过（原文件未受影响），与 failed 语义不同、视觉应分列。
 *
 * `already_at_original` 与 `skipped_trash_missing` **物理上相反**：前者是"文件已回到原处"
 * （由 inode 身份比对证明），后者是"文件确已消失"。合并渲染即误导用户，措辞不得互换。
 */
export type RestoreStatus =
  | "restored"
  | "skipped_target_occupied"
  | "skipped_trash_missing"
  | "already_at_original"
  | "failed";

export type RestoreOutcome = {
  original: string;
  trashed_to: string;
  status: RestoreStatus;
  error: string | null;
};

/**
 * 一次撤销的汇总报告。逐字对齐 mc-core `RestoreReport`——**只序列化 outcomes + dry_run**；
 * `restored_count`/`skipped_count`/`failed_count` 在 Rust 侧是方法而非字段，不过 IPC，
 * 故前端须自行按 status 从 outcomes 派生计数（见 `countRestore`）。
 */
export type RestoreReport = {
  outcomes: RestoreOutcome[];
  dry_run: boolean;
};

/**
 * 从 RestoreReport.outcomes 派生各类计数（Rust 的计数方法不过 IPC）。
 *
 * **对每个已知状态显式分支，不留 `else` 兜底**。曾经的实现是"restored / failed 各一支，
 * 其余一律 skipped"——于是 core 加 `already_at_original` 时它被默默归入跳过，编译不报错、
 * 测试不变红，一个物理上相反的事实被无声吞掉。故未识别的状态计入 `unknown` 并由界面如实披露：
 * 宁可说"有 N 项状态无法识别"，也不假称它们被安全跳过了。
 *
 * `alreadyAtOriginal` 是 `skipped` 的**子集**（与 Rust `skipped_count` 同口径：它不是失败，
 * 本次也确实没放回任何东西），单列出来供界面把"已回到原处"与"确已消失"分开表述。
 */
export function countRestore(report: RestoreReport): {
  restored: number;
  skipped: number;
  alreadyAtOriginal: number;
  failed: number;
  unknown: number;
} {
  let restored = 0;
  let skipped = 0;
  let alreadyAtOriginal = 0;
  let failed = 0;
  let unknown = 0;
  for (const o of report.outcomes) {
    switch (o.status) {
      case "restored":
        restored += 1;
        break;
      case "failed":
        failed += 1;
        break;
      case "skipped_target_occupied":
      case "skipped_trash_missing":
        skipped += 1;
        break;
      case "already_at_original":
        alreadyAtOriginal += 1;
        skipped += 1;
        break;
      default:
        unknown += 1;
        break;
    }
  }
  return { restored, skipped, alreadyAtOriginal, failed, unknown };
}

/** 一次撤销里"安全跳过"的逐项结果（含已在原处），供界面与 failed 分列渲染。 */
export function skippedOutcomes(report: RestoreReport): RestoreOutcome[] {
  return report.outcomes.filter(
    (o) =>
      o.status === "skipped_target_occupied" ||
      o.status === "skipped_trash_missing" ||
      o.status === "already_at_original",
  );
}

/**
 * 一次撤销里放回失败的逐项结果。
 *
 * 与 `skippedOutcomes` 成对：两者合起来是 `RestoreStatus` 在前端的**唯一**归类点。
 * 曾经这一侧在 `CleanReceipt` 与 `HistoryRow` 里各自内联匹配 `"failed"` 字面量——
 * 正是 `countRestore` 改写要堵的那个洞（状态判定散落在多个消费面）在另一侧的残留。
 */
export function failedOutcomes(report: RestoreReport): RestoreOutcome[] {
  return report.outcomes.filter((o) => o.status === "failed");
}

/**
 * 逐项跳过原因的文案。**每个消费面都必须逐项显示它。**
 *
 * `skippedOutcomes` 刻意把三种状态并成一档（它们都属"原文件未受影响"），但
 * `already_at_original`（东西回来了）与 `skipped_trash_missing`（东西没了）在物理上相反。
 * 只列路径不列原因，这两者在界面上就长得一模一样——正是本轮所有工作要分开的那两句话。
 *
 * 提到共享模块是因为它曾内联在 `CleanReceipt` 里、且两侧都无测试；Rust 那边的孪生
 * （`cli/src/commands/undo.rs` 的 `skip_reason`）早就为此拆成了纯函数并带极性断言。
 */
export function skipLabel(status: RestoreStatus): string {
  switch (status) {
    case "skipped_target_occupied":
      return "原位置已被占用（原文件未受影响）";
    case "already_at_original":
      return "已放回原处";
    case "skipped_trash_missing":
      // 说出后果而不止于物理事实，且不用「无法**自动**放回」——后者暗示还有手动路径，
      // 而落点没了之后访达也救不了。这句话的严重性随内容类型变化：对缓存无所谓（本来要
      // 重建），对分析器删掉的一份视频就是永久数据丢失通告，故按最重的那种写。
      // 与 Rust 侧孪生（`cli/src/commands/undo.rs` 的 `skip_reason`）逐字对齐。
      return "废纸篓中已无此项，无法再放回";
    default:
      // 不假称"已安全跳过"：状态无法识别时如实说不知道（对齐 countRestore 的 unknown 口径）。
      return "状态无法识别";
  }
}

/**
 * 已安装应用信息。字段用 snake_case——mc-core 的 AppInfo 无 #[serde(rename_all)]，
 * Tauri 返回即 snake_case（与本文件其它返回体一致）。写成 bundleId 会运行时 undefined、
 * 导致每个应用都落入「未能解析残留」分支，核心功能静默失效。
 */
export type AppInfo = {
  name: string;
  bundle_id: string | null;
  path: string;
  size: number;
  version: string | null;
};

export type PathStatus =
  | { status: "readable" }
  | { status: "no_permission" }
  | { status: "missing" }
  | { status: "error"; detail: string };

export type ProbeResult = { path: string; status: PathStatus };

export type FdaStatus = { authorized: boolean; probes: ProbeResult[] };

// ---- 命令封装 ----

/** 流式扫描系统/浏览器缓存。onEvent 收到 Found/CategoryDone/… 事件，resolve 时返回最终 ScanResult。 */
export function scanClean(onEvent: (e: ProgressEvent) => void): Promise<ScanResult> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<ScanResult>("scan_clean", { onEvent: channel });
}

/**
 * 删除选中/确认路径（恒移废纸篓）。
 * `confirmToken`：含 Risky 项时须传用户输入的确认口令，后端会二次校验（防绕过 type-to-confirm）。
 * 纯非 Risky 删除传空串即可。
 */
export function clean(
  paths: string[],
  confirmToken: string,
  onEvent: (e: ProgressEvent) => void,
): Promise<CleanResponse> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<CleanResponse>("clean", { paths, confirmToken, onEvent: channel });
}

/**
 * 流式扫描 `path` 下的开发产物（node_modules/target/DerivedData…）。
 * 事件与 scanClean 同形（Found/Complete/…），resolve 时返回最终 ScanResult；
 * 结果存入后端独立的 last_purge 槽，与 clean 扫描互不串扰（KTD2）。
 */
export function scanPurge(
  path: string,
  onEvent: (e: ProgressEvent) => void,
): Promise<ScanResult> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<ScanResult>("scan_purge", { path, onEvent: channel });
}

/**
 * 删除 purge 扫描出的选中路径（恒移废纸篓）。
 * `confirmToken`：含 Risky 项时须传用户输入的确认口令，后端二次校验（防绕过 type-to-confirm）。
 * 纯非 Risky 删除传空串即可。
 */
export function purge(
  paths: string[],
  confirmToken: string,
  onEvent: (e: ProgressEvent) => void,
): Promise<CleanResponse> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<CleanResponse>("purge", { paths, confirmToken, onEvent: channel });
}

/**
 * 阶段一：列出已安装应用（同步返回，含 bundle_id）。
 * 无流式事件——后端对每个 .app 递归算体积，前端调用期呈加载态。
 */
export function scanUninstall(): Promise<AppInfo[]> {
  return invoke<AppInfo[]>("scan_uninstall");
}

/**
 * 阶段二：对选定应用解析残留，与 app bundle 合成一份 ScanResult 存入后端 last_uninstall 槽。
 * 入参键用 camelCase（Tauri 映射到 Rust snake_case 形参）。bundleId 为 null 时只含 app bundle。
 */
export function resolveLeftovers(
  appPath: string,
  bundleId: string | null,
  appSize: number,
): Promise<ScanResult> {
  return invoke<ScanResult>("resolve_leftovers", { appPath, bundleId, appSize });
}

/**
 * 阶段三：删除卸载审查出的选中路径（恒移废纸篓）。
 * `confirmToken`：含 Risky 项时须传确认口令，后端二次校验（防绕过 type-to-confirm）。
 *
 * 返回 `CleanResponse` 而非裸 `CleanReport`（KTD6，与 clean/purge/orphans 同形）：
 * `run_id` 是本次账本条目的撤销锚点，为 null 即「无可撤销目标」——无成功项或写账本失败。
 * 这两种情形共用一个空值是**刻意接受的歧义**：对用户的后果相同（没有一键撤销，退回访达手动放回），
 * 不为区分它们再加一种响应态。
 */
export function uninstall(
  paths: string[],
  confirmToken: string,
  onEvent: (e: ProgressEvent) => void,
): Promise<CleanResponse> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<CleanResponse>("uninstall", { paths, confirmToken, onEvent: channel });
}

/**
 * 反向卸载：同步扫描 `~/Library` 找父 App 已不存在的孤儿残留，存入后端 last_orphans 槽。
 * 无流式事件——核心一次性返回全量快照，前端调用期呈加载态（同 scanUninstall）。
 * 孤儿一律不预选（核心 scan_orphans 保证），前端 selected 映射即天然全未勾。
 */
export function scanOrphans(): Promise<ScanResult> {
  return invoke<ScanResult>("scan_orphans");
}

/**
 * 删除孤儿扫描出的选中路径（恒移废纸篓）。
 * `confirmToken`：含 Risky 项时须传确认口令，后端二次校验（孤儿实际不产 Risky，纵深防御）。
 * 纯非 Risky 删除传空串即可。
 */
export function cleanOrphans(
  paths: string[],
  confirmToken: string,
  onEvent: (e: ProgressEvent) => void,
): Promise<CleanResponse> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<CleanResponse>("clean_orphans", { paths, confirmToken, onEvent: channel });
}

/** 协作式取消（scan_clean / scan_purge / clean / analyze / uninstall 通用）。 */
export function cancelScan(): Promise<void> {
  return invoke("cancel_scan");
}

/**
 * 流式分析目录树。onEvent 收到 EntryBatch/Progress/SkippedNoPermission/Finished。
 * resolve 的 `AnalyzeOutcome` 是相位判定的**唯一**凭据：`Finished` 事件只表示遍历收尾，
 * 不代表权威树已就位（提交失败时 Finished 已发出而 promise 仍 reject）。
 */
export function analyze(
  root: string,
  onEvent: (e: AnalyzeEvent) => void,
): Promise<AnalyzeOutcome> {
  const channel = new Channel<AnalyzeEvent>();
  channel.onmessage = onEvent;
  return invoke<AnalyzeOutcome>("analyze", { root, onEvent: channel });
}

/**
 * 定向取消当前分析，返回是否确有分析可取消。
 *
 * 与 `cancelScan` 的区别是寻址：后者对「最近启动的那个操作」置位，而 analyzing 期任何命令
 * 都会顶掉那个槽，使取消落到别人身上、analyze 反而取消不掉。分析中一律用本函数。
 */
export function cancelAnalyze(): Promise<boolean> {
  return invoke<boolean>("cancel_analyze");
}

/** 一条标记路径的删除分级与证据（未知路径由后端保守归为 Risky）。 */
export type PathSafety = {
  path: string;
  safety: SafetyLevel;
  impact: string;
  recovery: string;
};

/**
 * 为标记路径集回查删除分级与证据（不删除）。前端据此展示真实后果，
 * 并对含 Risky（包括未知路径）的删除要求 type-to-confirm。
 */
export function classifyMarked(paths: string[]): Promise<PathSafety[]> {
  return invoke<PathSafety[]>("classify_marked", { paths });
}

/**
 * 一个 Analyze 树节点的只读归因：命中内置清理规则时携带分类名与安全等级，未命中则
 * 两者皆 null（呈现「未识别」）。独立于 PathSafety——归因回答「这属于哪一类清理」，
 * 删除证据回答「删了有什么后果」，语义正交且「未识别」必须能诚实表达为 null。
 */
export type NodeAttribution = {
  path: string;
  category: string | null;
  safety: SafetyLevel | null;
};

/**
 * 为当前可见层节点批量查询只读归因（分类 + 安全等级）。**纯只读**：不写标记、不影响
 * 预选、不参与删除授权——删除仍独立走 classifyMarked → deleteMarked 的 fail-closed
 * 重分类。归因只信内置规则，用户叠加规则不能把路径显示为可清理归类。
 */
export function attributeNodes(paths: string[]): Promise<NodeAttribution[]> {
  return invoke<NodeAttribution[]>("attribute_nodes", { paths });
}

/** 一个超阈值大文件（只含路径与字节数——不含任何安全/预选语义）。 */
export type LargeFile = {
  path: string;
  size: number;
};

/**
 * 跨层大文件清单。`total_matched` 是**未截断**的真实命中数：
 * `total_matched > files.length` 即被 limit 截断，UI 必须显式披露，杜绝静默截断。
 * `threshold` 由后端回传，供文案渲染（行内高亮的阈值另有静态守卫，见 LARGE_FILE）。
 */
export type LargeFileReport = {
  files: LargeFile[];
  total_matched: number;
  threshold: number;
};

/**
 * 查询上次分析的跨层大文件清单。**纯只读**：不写标记、不影响预选、不参与删除授权。
 * 后端从 last_analyze 权威树 + core 收集器取数，与 CLI/TUI 同一语义源。
 */
export function largeFiles(limit: number): Promise<LargeFileReport> {
  return invoke<LargeFileReport>("large_files", { limit });
}

// ---- 清理历史（账本回看 + 按需探测）----

/** 一次清理里某个分类的回收小结（后端 `CategorySummary` 的投影）。 */
export type CategorySummary = {
  name: string;
  size: number;
  count: number;
};

/**
 * 一次清理在历史列表里的摘要。**故意不含路径清单**——一次 clean 可产生上万条路径，
 * 整本回传约 27 MiB，而列表一个字段都用不到（后端 `HistorySummary`）。
 *
 * `command` 是展示串（`"clean"` / `"purge"` / `"orphans"`）而非联合类型：后端新增命令类型时
 * 界面照常显示，不会因前端不认识这个值而炸。
 *
 * `restorable_total` 只说明**清理当时**捕获到了落点，**不说明此刻还能放回**——那要
 * `probeRun` 探测（账本里的映射对已清空的废纸篓恒为真）。但 `=== 0` 是个无需探测即可断言
 * 的事实：没有映射就一定无法自动放回。
 */
export type HistorySummary = {
  run_id: string;
  timestamp: number;
  command: string;
  freed: number;
  count: number;
  categories: CategorySummary[];
  restorable_total: number;
};

/**
 * 历史列表返回体。`total_matched > entries.length` 即被 limit 截断，UI 必须显式披露
 * （同 `LargeFileReport` 的先例）；`skipped_lines > 0` 表示账本里有无法解析的行，也须如实告知。
 */
export type HistoryListing = {
  entries: HistorySummary[];
  total_matched: number;
  skipped_lines: number;
  ledger_path: string;
};

/** 探测中失败的一项（只有原址，无落点——落点路径不出 IPC）。 */
export type ProbeFailure = {
  original: string;
  reason: string;
};

/**
 * 与某条清理存在原址重叠的**更晚**一次清理。撤销较早那条会占住原址，
 * 使这一条再也无法自动放回（`restore` 绝不覆盖原址）——界面须在展开时提示此后果。
 */
export type OverlappingRun = {
  run_id: string;
  timestamp: number;
  overlapping_count: number;
};

/**
 * 一次只读探测的投影结果（后端 `ProbeSummary`）。逐项完整路径不出 IPC，只有
 * `failure_sample` 带原址且有条数上限。
 *
 * `already_at_original` 与 `skipped_trash_missing` **物理上相反**：前者由 inode 身份比对
 * 证明"文件已回到原处"，后者是"文件确已消失"。界面必须分开表述。
 */
export type ProbeSummary = {
  restored: number;
  already_at_original: number;
  skipped_target_occupied: number;
  skipped_trash_missing: number;
  failed: number;
  total_probed: number;
  failure_sample: ProbeFailure[];
  sample_truncated: boolean;
  overlapping_later_runs: OverlappingRun[];
};

/**
 * 读清理账本，倒序返回最新 `limit` 条摘要。**不做任何文件系统探测**——
 * 故打开历史面的成本与落点状态无关，"此刻能否放回"另经 `probeRun` 按需取得。
 */
export function listHistory(limit: number): Promise<HistoryListing> {
  return invoke<HistoryListing>("list_history", { limit });
}

/**
 * 只读探测某次清理此刻是否仍可放回（`restore(dry_run=true)`，**不移动任何文件**）。
 *
 * 与真实放回走完全相同的判定，故不存在第二套"能不能放回"的实现。撤销仍走 `undo(runId)`。
 */
export function probeRun(runId: string): Promise<ProbeSummary> {
  return invoke<ProbeSummary>("probe_run", { runId });
}

/** 一条批量探测结果（带 `run_id` 锚点，前端按行对号入座，不依赖返回顺序）。 */
export type ProbeEntry = {
  run_id: string;
  summary: ProbeSummary;
};

/**
 * 批量只读探测一批 `run_id`（可视窗口）。**不移动任何文件**。
 *
 * 与逐行各发一次 `probeRun` 的差别在**账本被解析几次**：这里一次，那里 N 次——每次都要
 * 反序列化每条记录的两份完整路径清单，首屏 12 行即 12 次全量解析且并发跑，峰值内存是
 * 账本体积的 12 倍。判定逻辑与单条版在后端共用同一个函数，不是第二套实现。
 */
export function probeRuns(runIds: string[]): Promise<ProbeEntry[]> {
  return invoke<ProbeEntry[]>("probe_runs", { runIds });
}

/**
 * 删除 analyze 中标记的路径（恒移废纸篓）。
 * `confirmToken`：含 Risky 项时须传用户输入的确认口令，后端二次校验（防绕过 type-to-confirm）。
 * `confirmedRiskyPaths`：确认框中实际展示为 Risky 的路径；后端拒绝确认后才升级的危险项。
 *
 * 返回 `CleanResponse` 而非裸 `CleanReport`（KTD6，与 clean/purge/orphans/uninstall 同形）：
 * `run_id` 是本次账本条目的锚点，为 null 即「历史页没有这次记录」——无成功项或写账本失败，
 * 这两种情形共用一个空值是**刻意接受的歧义**（对用户的后果相同：退回废纸篓手动放回）。
 *
 * 但**用途与其余四条路径不同**：分析器删除的回执不提供就地撤销，`run_id` 只用来判断提示里
 * 能不能说「可在历史页放回」。理由见 `analyzer-delete-notice.ts` 与后端 `delete_marked` 的
 * 文档注释——那是一道缓存一致性闸门，不是 UI 取舍。
 */
export function deleteMarked(
  paths: string[],
  confirmToken: string,
  confirmedRiskyPaths: string[],
  onEvent: (e: ProgressEvent) => void,
): Promise<CleanResponse> {
  const channel = new Channel<ProgressEvent>();
  channel.onmessage = onEvent;
  return invoke<CleanResponse>("delete_marked", {
    paths,
    confirmToken,
    confirmedRiskyPaths,
    onEvent: channel,
  });
}

/** 检查完全磁盘访问权限（FDA）。 */
export function checkFda(): Promise<FdaStatus> {
  return invoke<FdaStatus>("check_fda");
}

/** 跳转系统设置 FDA 面板。 */
export function openFdaSettings(): Promise<void> {
  return invoke("open_fda_settings");
}

/** 在 Finder 中打开系统废纸篓（U5「在访达中恢复」——用 Finder 原生「放回原处」恢复）。 */
export function openTrash(): Promise<void> {
  return invoke("open_trash");
}

/**
 * 撤销 `runId` 那次清理：按回执自身 run_id 精确命中账本条目，从废纸篓确定性放回原处。
 * 恒实际执行（非预览）。命中无落点/run_id 不存在 → 返回空报告（outcomes 为空），
 * 调用方据此退回「在访达中恢复」手动降级。
 */
export function undo(runId: string): Promise<RestoreReport> {
  return invoke<RestoreReport>("undo", { runId });
}

/**
 * 在 Finder 中定位并选中某路径（move 6 审查面孔）。只读揭示，不删除/移动。
 * 后端 `open -R`；路径不存在会 reject（前端据此优雅提示，不静默）。
 */
export function revealInFinder(path: string): Promise<void> {
  return invoke("reveal_in_finder", { path });
}

/** 用户主目录（Analyze MVP 默认根）。 */
export function userHome(): Promise<string> {
  return homeDir();
}
