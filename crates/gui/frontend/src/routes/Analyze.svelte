<script lang="ts">
  import { tick } from "svelte";
  import { flip } from "svelte/animate";
  import {
    analyze,
    classifyMarked,
    attributeNodes,
    deleteMarked,
    cancelAnalyze,
    openTrash,
    userHome,
    type DirNode,
    type PathSafety,
    type NodeAttribution,
    type AnalyzeEntry,
    type CleanReport,
  } from "../lib/ipc";
  import { analyzeCommand, formatBytes, dirSegments } from "../lib/format";
  import { ancestorPathsTo } from "../lib/navpath";
  import { LiveTree } from "../lib/livetree";
  import { withViewTransition } from "../lib/transition";
  import { nextToast, dismissToast, type ToastState } from "../lib/toast";
  import { analyzerDeleteNotice } from "../lib/analyzer-delete-notice";
  import Shell from "../lib/Shell.svelte";
  import SummaryHeader from "../lib/SummaryHeader.svelte";
  import UndoToast from "../lib/UndoToast.svelte";
  import ConfirmDelete from "../lib/ConfirmDelete.svelte";
  import CopyButton from "../lib/CopyButton.svelte";
  import AnalyzeReviewRow from "../lib/AnalyzeReviewRow.svelte";
  import AttributionTag from "../lib/AttributionTag.svelte";
  import SkippedNoPermission from "../lib/SkippedNoPermission.svelte";
  import LargeFiles from "../lib/LargeFiles.svelte";
  import type { ConfirmItem } from "../lib/ConfirmDelete.svelte";
  import type { Command } from "../lib/palette";
  import { registerRouteCommands } from "../lib/palette-registry.svelte";

  /**
   * `partial` 是被取消后的相位：半截树可浏览，但删除禁用。
   *
   * 取消时后端不 finalize、不写权威槽（`analyze.rs` 返回 `completed: false`），而
   * `delete_marked` 从该槽收路径——第二轮以上分析被取消时槽里还留着**上一轮的树**，
   * 在它上面 `collect_marked` 会真的删掉东西，删除范围与用户屏上所见不是一回事。
   * 故取消须是一个独立相位，而不是 `ready` 加一个布尔标志：后者会让删除守卫读两个字段，
   * 是护栏分散的开端（KTD6）。
   */
  type Phase = "idle" | "analyzing" | "partial" | "ready" | "deleting";

  let phase = $state<Phase>("idle");
  /**
   * 当前树。用 `$state.raw` 而非 `$state`：`analyze ~` 可达百万节点，`$state` 的深代理
   * 成本随被触碰的节点数永久累积（`sources` Map 只增不减），全量遍历一层就把该层所有
   * 子节点代理化。raw 不代理，更新靠下面的 `treeVersion` 信号（KTD2）。
   */
  let tree = $state.raw<DirNode | null>(null);
  /**
   * 树内容的变更信号。`$state.raw` 只在整体重新赋值时触发更新，而增量建树是原地改对象，
   * 故派生量须显式读这个计数器才会重算。节流做在**信号侧**（rAF 里才 ++）——读侧的
   * 惰性只保证「无人读时不算」，不等于按帧节流。
   */
  let treeVersion = $state(0);
  /** analyzing 期的增量建树器；resolve/取消后置 null，使迟到的 rAF 提交成为 no-op。 */
  let live: LiveTree | null = null;
  /**
   * 本轮分析的令牌。事件与 resolve 的 handler 首行校验它，上一轮的迟到批次成为 no-op。
   *
   * 后端已在取消后丢弃事件，但那只覆盖「取消之后才产生」的事件；已入队的批次与
   * 前端侧的 rAF 回调仍需这道令牌（与 `slot.rs` 的代次守卫同一思路）。
   */
  let runId = 0;
  let navPaths = $state<string[]>([]); // 从根向下逐层的绝对路径（不含根）
  /**
   * 待删路径集合。**只存路径，不存 size**：live 态目录仍在增长，若存标记时刻的快照值，
   * 汇总与确认框会系统性低报（标记时 200 MiB、实删 40 GB）。size 一律在用时从当前树重取
   * （R8，与 TUI 在按 `x` 时才 `collect_marked` 取当下 size 同理）。
   */
  let marked = $state<Set<string>>(new Set());
  // 当前可见层的只读归因缓存（path → 归因）。进层时按可见节点一次性批量查询，逐层复用，
  // 不逐节点发 IPC；纯认知辅助，不参与标记/预选/删除授权（R5）。
  let attributionByPath = $state<Map<string, NodeAttribution>>(new Map());
  // 归因请求代次。声明在此而非 effect 旁：`startAnalyze` 要在新轮次开始时递增它作废
  // 上一轮挂起的响应，而 `let` 有 TDZ——声明晚于使用点会在运行时抛错。
  let attributionRequestToken = 0;
  let expanded = $state<Set<string>>(new Set()); // 仅当前导航层；证据缓存由 keyed 行组件独占
  let initializedReviews = $state<Set<string>>(new Set()); // 首次展开后才挂载，折叠时保留证据缓存
  let fileCount = $state(0);
  let totalSize = $state(0);
  let error = $state<string | null>(null);
  /** 前后端树对账不一致时的可见告警（KTD4 的 fail-closed 出口）。 */
  let reconcileWarning = $state<string | null>(null);
  let skipped = $state<string[]>([]);
  let confirmItems = $state<ConfirmItem[] | null>(null);
  let deletingPath = $state("");
  let toast = $state<ToastState>(null);
  /**
   * 删除完成后那条**只陈述事实**的提示文本（U7 / R13 R21），随 toast 一同呈现与消失。
   *
   * 与 toast 分开存：`toast.ts` 的单实例状态被五条路由共用，只有分析器这一条需要这句话，
   * 把它塞进共享状态会让另外四条路由背上一个永远为 null 的字段。
   *
   * 这里**没有**、也不该有就地撤销入口。理由不是"界面上放不下"，而是缓存一致性——
   * 详见 `analyzer-delete-notice.ts` 的模块注释与后端 `delete_marked` 的文档注释。
   */
  let deleteNotice = $state<string | null>(null);
  /**
   * 上次从大文件清单跳转的目标路径（KTD5）。
   *
   * GUI 没有光标概念，"定位"靠给目标行加持久高亮 + 把它滚进视野。持久而非一闪而过：
   * 用户跳过来是要**处理**这一项（勾选/审查），高亮得一直标着它是谁。下一次导航
   * （`enter` / `gotoTrail`）即清除——那时用户已离开这个落点，高亮就成了误导。
   */
  let jumpedPath = $state<string | null>(null);
  /** 删除完成后 +1，触发展开中的大文件清单重取（U7）。 */
  let largeFilesReloadToken = $state(0);

  const analyzing = $derived(phase === "analyzing");
  /** 是否可浏览层数据。取消后的半截树仍可看，只是不能删。 */
  const browsable = $derived(
    phase === "analyzing" || phase === "partial" || phase === "ready",
  );
  /**
   * 后端 `last_analyze` 权威槽是否持有**本轮**的完整树。
   *
   * 一切读该槽的能力（大文件清单、删除）都以此为前提。analyzing 与 partial 期它是空的或
   * 留着上一轮的树；`deleting` 期它仍是本轮的树，故清单必须继续挂载——删除期卸载会丢掉
   * 展开态与已取的清单，删完回 ready 时组件重新挂载为折叠态。
   * 做成派生量而非各处枚举相位：同一事实在两处枚举必然漂移。
   */
  const hasAuthoritativeTree = $derived(phase === "ready" || phase === "deleting");
  /**
   * 是否可发起删除。**单一判据**，被按钮、Cmd+K 命令与 `openConfirm` 的函数体守卫共同引用。
   *
   * 「哪些相位可删」这条事实会出现在多处（按钮 disabled、命令可见性、后端前置校验、e2e 断言、
   * 文案），各处写一遍必然漂移——同一事实在 N 处表达就会在 N 处漂。删除的前提与清单同源：
   * 权威槽须持有本轮树；再排除已在删除中的相位（R9/KTD7）。
   */
  const canDelete = $derived(
    hasAuthoritativeTree && phase !== "deleting" && marked.size > 0,
  );

  // ---- Cmd+K 命令面板路由动作命令（U4）。Analyze 是「浏览+逐项标记」模型：删除命令用
  // 「删除标记」而非「移入废纸篓」（R6 词汇一致）。openConfirm 先 classifyMarked 回查安全分级、
  // 失败保守归 Risky（fail-closed）——命令层引它即继承该保护，绝不绕过 ConfirmDelete（KTD3）。
  // enter/gotoTrail 需入参（哪个节点/哪层）→ 出范围（KTD5）。----
  const paletteCommands = $derived<Command[]>([
    ...(phase === "idle" || phase === "ready" || phase === "partial"
      ? [{ id: "analyze.start", title: phase === "idle" ? "分析主目录" : "重新分析", keywords: ["analyze", "scan", "fenxi", "saomiao"], run: startAnalyze }]
      : []),
    ...(phase === "analyzing"
      ? [{ id: "analyze.cancel", title: "取消", keywords: ["cancel", "quxiao"], run: cancel }]
      : []),
    // 与按钮共用 canDelete；真正的守卫在 openConfirm 函数体内，不靠这里的可见性。
    ...(canDelete
      ? [{ id: "analyze.deleteMarked", title: "删除标记", keywords: ["delete", "marked", "shanchu", "biaoji"], run: openConfirm }]
      : []),
  ]);
  registerRouteCommands(() => paletteCommands);

  /**
   * 当前所在节点：按 navPaths 从 tree 走下去。
   *
   * 读 `treeVersion` 建立对增量变更的依赖——`tree` 是 `$state.raw`，原地插入不触发更新。
   * 任一层解析不到即返回 `null`，**不回落到能到的最深层**：那与 `navpath.ts` 刻意选择的
   * 「宁可失败不落错层」（KD7/KTD8）判据相反，而 live 态下中间层被剪除（跳过项撤销、
   * finalize 换权威树）是真实会发生的，静默落到别的层会让用户以为屏上就是原来那处。
   */
  const currentNode = $derived.by(() => {
    treeVersion;
    if (!tree) return null;
    let node = tree;
    for (const p of navPaths) {
      const next = node.children.find((c) => c.path === p);
      if (!next) return null;
      node = next;
    }
    return node;
  });

  // 显示序：当前层按 size 降序（DESIGN.md §6.0 分析器行）。
  // 唯一的显示序构造点，产出副本、不改动树——底层 children 恒为发现顺序。
  const sortedChildren = $derived.by(() => {
    treeVersion;
    if (!currentNode) return [];
    return [...currentNode.children].sort((a, b) => b.size - a.size);
  });
  const maxChildSize = $derived(
    sortedChildren.length > 0 ? sortedChildren[0].size : 0,
  );

  /**
   * 首屏主数字：恒为**当前层**总占用。
   *
   * 曾是「扫描期取全局累加总量、就绪后取当前层」——一旦 analyzing 期开放下钻，那个分支
   * 就会让 header 显示全局总量而面包屑显示本层大小，同屏两个互相矛盾的「占用」（R6）。
   * 全局总量与文件数改由底部进度行承载。
   */
  const headerAmount = $derived(currentNode?.size ?? 0);
  // move 5 空间地理分区（R4/R5）：分段横条呈现**当前层** top 消费者。analyzing 期同样呈现——
  // 否则下钻后地理分区空白，与「边扫边可导航」矛盾。
  const levelSegments = $derived(
    currentNode ? dirSegments(currentNode.children) : [],
  );

  // 面包屑：根 + 每层 { name, paths }（点击回溯到该层）
  const trail = $derived.by(() => {
    treeVersion;
    const out: { name: string; paths: string[] }[] = [];
    if (!tree) return out;
    out.push({ name: tree.name || tree.path, paths: [] });
    let node = tree;
    const acc: string[] = [];
    for (const p of navPaths) {
      const next = node.children.find((c) => c.path === p);
      if (!next) break;
      acc.push(p);
      out.push({ name: next.name, paths: [...acc] });
      node = next;
    }
    return out;
  });

  /**
   * 标记项及其**当下**大小。size 从当前树重取而非用标记时刻的快照（R8）。
   *
   * 读 `treeVersion` 以随增量变更重算；路径已不在树中（被跳过项撤销漏掉的残留）时以 0 计，
   * 而不是沿用一个陈旧数字。
   */
  const markedItems = $derived.by(() => {
    treeVersion;
    return [...marked].map((path) => ({
      path,
      size: live?.nodeAt(path)?.size ?? sizeInTree(path) ?? 0,
    }));
  });
  const markedSize = $derived(markedItems.reduce((s, i) => s + i.size, 0));

  function setPhase(p: Phase) {
    withViewTransition(() => {
      phase = p;
    });
  }

  /** 按路径在给定树中查节点（权威树替换后 `live` 已为 null，标记汇总仍需读 size）。 */
  function nodeInTree(root: DirNode | null, path: string): DirNode | null {
    if (!root) return null;
    if (root.path === path) return root;
    const ancestors = ancestorPathsTo(root, path);
    if (ancestors === null) return null;
    let node = root;
    for (const p of ancestors) {
      const next = node.children.find((c) => c.path === p);
      if (!next) return null;
      node = next;
    }
    return node.children.find((c) => c.path === path) ?? null;
  }

  function pathInTree(root: DirNode | null, path: string): boolean {
    return nodeInTree(root, path) !== null;
  }

  function sizeInTree(path: string): number | null {
    return nodeInTree(tree, path)?.size ?? null;
  }

  /** rAF 批处理：待并入的 entry 批，攒到下一帧统一提交（KTD2）。 */
  let rafId = 0;
  let pendingBatches: AnalyzeEntry[][] = [];

  /** 取消挂起的 rAF 并清空缓冲。resolve/取消/重新分析时必调，否则迟到的回调会覆写权威树。 */
  function stopPendingCommits() {
    if (rafId !== 0) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
    pendingBatches = [];
  }

  /** 立即并入已排队的批次（不等 rAF）。返回是否真的并入了内容。 */
  function flushPendingNow(id: number): boolean {
    if (id !== runId || !live) return false;
    if (pendingBatches.length === 0) return false;
    const batches = pendingBatches;
    pendingBatches = [];
    if (rafId !== 0) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
    for (const batch of batches) live.integrateBatch(batch);
    treeVersion += 1;
    return true;
  }

  function commitPending(id: number) {
    rafId = 0;
    const batches = pendingBatches;
    pendingBatches = [];
    // 轮次与建树器守卫：resolve/取消后 `live` 已置 null、树已换成权威树，迟到的批次一律丢弃。
    //
    // 这里**不读 `phase`**：`setPhase` 走 `withViewTransition`，有 View Transitions API 时
    // update 回调是异步执行的，而事件在 invoke 返回前同步投递——那一刻 phase 还是旧值，
    // 拿它当守卫会把整轮批次全丢掉（首批 entry 永不上屏）。`live` 与 `runId` 是同步赋值的，
    // 它们才是这道守卫的正确依据。
    if (id !== runId || !live) return;
    for (const batch of batches) live.integrateBatch(batch);
    treeVersion += 1;
  }

  function scheduleCommit(id: number) {
    if (rafId !== 0) return;
    rafId = requestAnimationFrame(() => commitPending(id));
  }

  async function startAnalyze() {
    runId += 1;
    const id = runId;
    stopPendingCommits();
    live = null;
    tree = null;
    treeVersion += 1;
    marked = new Set();
    // 换层三件套（含清落点高亮）走唯一入口：重新分析等于回到根层，若在这里手写重置就会
    // 漏掉 jumpedPath——上一轮的落点高亮会跨轮次残留，指向一个属于旧树的路径。
    goToLevel([]);
    fileCount = 0;
    totalSize = 0;
    error = null;
    reconcileWarning = null;
    skipped = [];
    // 归因缓存按轮次失效：行在 analyzing 期即渲染，而归因 effect 只在 ready 相位取数，
    // 若不在这里清空，上一轮的分类标签会贴在本轮同名路径的行上（评审 #6）。同时递增
    // token，使上一轮挂起的 attribute_nodes 响应回来后不再写入本轮缓存。
    attributionByPath = new Map();
    attributionRequestToken += 1;
    setPhase("analyzing");
    try {
      const root = await userHome();
      // 根节点必须前端合成：两个遍历引擎都跳过根 entry 自身。
      const building = new LiveTree(root);
      live = building;
      tree = building.root;
      treeVersion += 1;

      const outcome = await analyze(root, (e) => {
        // 轮次守卫：上一轮的迟到事件不得写进本轮的树。
        if (id !== runId) return;
        if (typeof e === "string") {
          // "Finished" 只表示遍历收尾，**不改相位**——权威树是否就位由 promise 决定
          // （提交失败时 Finished 已发出而 promise 仍 reject，R11）。
          return;
        }
        if ("EntryBatch" in e) {
          pendingBatches.push(e.EntryBatch.entries);
          scheduleCommit(id);
        } else if ("Entry" in e) {
          // 单条形状：后端目前只发批量，但事件类型三面共享，显式消费以免生产方改形状时静默丢数据。
          pendingBatches.push([e.Entry]);
          scheduleCommit(id);
        } else if ("Progress" in e) {
          fileCount = e.Progress.file_count;
          totalSize = e.Progress.total_size;
          // 先并入已排队批次再对账：后端在发 Progress 前已 flush 当前批，事件按 channel
          // 顺序到达，故此刻两边覆盖同一批 entry，可以做严格恒等比较（评审 #1）。
          flushPendingNow(id);
          reconcile(building, e.Progress.file_count, e.Progress.total_size);
        } else if ("SkippedNoPermission" in e) {
          handleSkipped(building, e.SkippedNoPermission.path);
        }
      });

      if (id !== runId) return; // 已被新一轮取代

      if (!outcome.completed || !outcome.tree) {
        // 取消：半截树留着可浏览，但删除禁用（权威槽无本轮树）。这里判的是**返回形状**，
        // 不是错误文案——文案匹配会在任何措辞改动后把取消误判为错误（KTD11）。
        //
        // 先把已送达但还没跨帧提交的批次并进来再收尾：那些 entry 后端确实交付过，直接
        // 丢弃会让 partial 树比实际扫描进度更残缺，连带抹掉用户在这些行上的标记（评审 #4）。
        flushPendingNow(id);
        stopPendingCommits();
        live = null;
        setPhase("partial");
        return;
      }
      // 自然完成：权威树即将整体替换增量树，未提交批次无保留价值。
      stopPendingCommits();
      live = null;
      adoptAuthoritativeTree(outcome.tree);
      setPhase("ready");
    } catch (err) {
      if (id !== runId) return;
      stopPendingCommits();
      live = null;
      // 真实失败（根不可读、线程异常、槽提交失败）：回 idle 并报错，不把半截树呈现为
      // 「分析完成」。此前这里用 `if (tree)` 分流，流式后 tree 恒非空（根由前端合成），
      // 那道分流会让根不可读显示成「分析完成 0 B」。
      tree = null;
      treeVersion += 1;
      error = String(err);
      setPhase("idle");
    }
  }

  /**
   * 用后端权威树替换增量树，并按它清洗标记集。
   *
   * 权威树是 `prune_skipped` 之后的版本，可能比增量树少一些路径（跳过项）。不在权威树中的
   * 标记必须撤销，否则删除端 `collect_marked` 找不到它们、`Engine::clean(&[])` 静默无事发生。
   * `navPaths` 保留不重置——GUI 用绝对路径做坐标，finalize 不会让它失效（R14）。
   */
  function adoptAuthoritativeTree(authoritative: DirNode) {
    tree = authoritative;
    treeVersion += 1;
    const survivors = new Set<string>();
    for (const path of marked) {
      if (pathInTree(authoritative, path)) survivors.add(path);
    }
    if (survivors.size !== marked.size) marked = survivors;
  }

  /**
   * 在线对账：前端增量树的根 size 与文件数须与 `Progress` 携带的后端权威值**恒等**。
   *
   * 两边都是同一批 entry 的整数和，不该有误差——设容差就等于承认批聚合丢了东西（KTD4）。
   * 不等即 fail-closed 记一条可见告警，而不是静默保留一棵已知有偏差的树。
   */
  function reconcile(building: LiveTree, backendFiles: number, backendSize: number) {
    if (reconcileWarning) return; // 已报过，不重复刷
    // 严格恒等，双向都查：后端在发 Progress 前 flush 了当前批，调用方也已并入排队批次，
    // 故此刻两边覆盖同一批 entry。只查「前端超过后端」会让**丢批**（前端偏小）永久静默，
    // 而那正是批量推送最需要被发现的失效模式（评审 #1 / R15：不设容差）。
    if (building.files !== backendFiles || building.root.size !== backendSize) {
      reconcileWarning =
        `实时树与后端统计不一致（本地 ${building.files} 个文件/${formatBytes(building.root.size)}，` +
        `后端 ${backendFiles} 个文件/${formatBytes(backendSize)}）：将以扫描完成后的权威结果为准。`;
    }
  }

  /**
   * 权限不足的目录：从增量树摘除并撤销其标记（R10）。
   *
   * 时序缺口是本轮引入的：walker 先交付目录 entry、随后读取失败才发 skip，中间那个窗口里
   * 用户能看到并标记一个即将被判 skipped 的不完整目录。后端 `prune_skipped` 在写权威槽前
   * 会剪掉它，但前端若不同步撤销标记，用户会确认一次删除然后什么都没发生。
   */
  function handleSkipped(building: LiveTree, path: string) {
    skipped = [...skipped, path];
    const removed = building.markSkipped(path);
    if (removed.length > 0) {
      const next = new Set(marked);
      let changed = false;
      for (const gone of removed) {
        if (next.delete(gone)) changed = true;
      }
      if (changed) marked = next;
      treeVersion += 1;
    }
  }

  function cancel() {
    // cancelAnalyze 而非 cancelScan：后者对「最近启动的那个操作」置位，而 analyzing 期
    // 任何命令都会顶掉那个槽，使这一下取消落到别人身上（KTD8/R16）。
    void cancelAnalyze();
  }

  /**
   * 换层这一动作本身：清掉属于旧层的展开态与审查挂载，落下新的 `navPaths`，并按本次
   * 是否为跳转设置落点高亮。
   *
   * 三个入口（`enter` 下钻 / `gotoTrail` 面包屑 / `jumpToPath` 清单跳转）共用它。收敛的
   * 要点在 `jumpedPath`：KTD5 要求"下一次导航即清除高亮"，而这条约束只有落在**所有**换层
   * 入口上才成立——各写一遍就迟早漏掉一个，留下指向已离开层的幽灵高亮。
   */
  function goToLevel(paths: string[], jumped: string | null = null) {
    expanded = new Set();
    initializedReviews = new Set();
    navPaths = paths;
    jumpedPath = jumped;
  }

  /**
   * 能否下钻。判据是「非文件」而**不是**「非文件且有子项」。
   *
   * live 态下「子项尚未到达」与「空目录」不可区分，用后者会让下钻箭头随批次闪烁出现与消失。
   * 进入一个还没有子项的层由渲染侧显示「正在填充」（R5）。
   *
   * 单一判据，被 `enter()` 与行上的箭头按钮共同引用：这条事实分两处写就会漂——本轮
   * 正是先改了 `enter()` 忘了模板，箭头一直是禁用的。
   */
  function canEnterNode(node: DirNode): boolean {
    return !node.is_file;
  }

  function enter(node: DirNode) {
    if (!canEnterNode(node)) return;
    goToLevel([...navPaths, node.path]);
  }

  function gotoTrail(paths: string[]) {
    goToLevel(paths);
  }

  /**
   * 从大文件清单跳到目标文件所在层（U6）：导航切到该层、目标行持久高亮并滚入视野。
   *
   * 返回 `false` 表示目标已不在**前端**树中（前端删除只剪自己那份树，而清单读后端权威槽，
   * 后端不回剪，故这不是理论风险）。此时导航状态一字不改，由清单行内提示原因（KD7/KTD8）：
   * 落在一个不是目标的层比不动更危险。
   *
   * **纯只读**：不写 marked、不参与预选、不触碰任何删除授权状态（R5）。
   */
  function jumpToPath(path: string): boolean {
    const ancestors = ancestorPathsTo(tree, path);
    if (ancestors === null) return false;
    goToLevel(ancestors, path);
    // 滚入视野：等 Svelte 把新层渲染出来后再找目标行（此刻它还不在 DOM 里）。
    void scrollJumpTargetIntoView(path);
    return true;
  }

  async function scrollJumpTargetIntoView(path: string) {
    await tick();
    document
      .querySelector(`[data-node-path="${CSS.escape(path)}"]`)
      ?.scrollIntoView({ block: "center", behavior: "smooth" });
  }

  function toggleReview(path: string) {
    const next = new Set(expanded);
    if (next.has(path)) next.delete(path);
    else {
      next.add(path);
      initializedReviews = new Set(initializedReviews).add(path);
    }
    expanded = next;
  }

  function wasDeleted(path: string, deleted: string[]): boolean {
    return deleted.some((deletedPath) => path === deletedPath || path.startsWith(`${deletedPath}/`));
  }

  function reviewPanelId(path: string): string {
    return `analyze-review-${encodeURIComponent(path)}`;
  }

  /**
   * 切换标记。只记路径——size 在用时从当前树重取（R8）。
   *
   * 标记不是导航动作，故不动 `navPaths`、不清 `jumpedPath`。标记后复核该路径仍在树中：
   * 跳过项撤销与权威树替换都会让一个刚标记的路径悬空。
   */
  function toggleMark(node: DirNode) {
    const next = new Set(marked);
    if (next.has(node.path)) next.delete(node.path);
    else if (pathInTree(tree, node.path) || live?.nodeAt(node.path)) next.add(node.path);
    marked = next;
  }

  async function openConfirm() {
    // 守卫在**函数体内**，不靠按钮/命令的渲染条件：palette 注册的 Cmd+K 命令是第二个入口，
    // 只在渲染层挡住一个入口，另一个就会漏（KTD7）。analyzing/partial 相位权威槽内没有
    // 本轮树，删除会作用在陈旧树上——比失败更糟。
    if (!canDelete) return;
    // 分析器项无规则元数据：打开确认弹窗前按路径回查安全分级与证据。未匹配规则的
    // 用户文档也会保守归为 Risky，避免任意路径绕过 type-to-confirm。
    const items = markedItems;
    const fallback: Omit<PathSafety, "path"> = {
      safety: "Risky",
      impact: "无法确认此路径是否可安全删除，可能包含不可再生的用户数据或应用状态",
      recovery: "请先核对路径内容；若仍在废纸篓，可移回原处",
    };
    let evidenceByPath = new Map<string, Omit<PathSafety, "path">>();
    try {
      const classified = await classifyMarked(items.map((i) => i.path));
      evidenceByPath = new Map(
        classified.map(({ path, ...evidence }) => [path, evidence]),
      );
    } catch (err) {
      // 回查失败降级：保守地把全部项按 Risky 呈现（强制 type-to-confirm），不静默放行。
      error = `安全分级查询失败：${String(err)}`;
    }
    confirmItems = items.map((i) => {
      // 后端漏回某条路径时同样不能默认 Safe；用本地保守证据兜底。
      const evidence = evidenceByPath.get(i.path) ?? fallback;
      return {
        path: i.path,
        size: i.size,
        safety: evidence.safety,
        impact: evidence.impact,
        recovery: evidence.recovery,
      };
    });
  }

  /**
   * 路径是否仍在**前端**树中（U7 给大文件清单的过滤判据）。
   *
   * 清单读后端权威树，而删除只剪前端这份——两者会分叉。据此过滤即让"清单里有、树里没了"
   * 的情形在展示前就消掉，也让跳转的失败率不因删除而升高。
   */
  function existsInTree(path: string): boolean {
    return ancestorPathsTo(tree, path) !== null;
  }

  // 原地剪树：移除 deleted 路径的节点并沿链回减各祖先 size（不重新 analyze）
  function pruneTree(node: DirNode, deleted: Set<string>): number {
    let removed = 0;
    const kept: DirNode[] = [];
    for (const c of node.children) {
      if (deleted.has(c.path)) {
        removed += c.size;
      } else {
        kept.push(c);
      }
    }
    node.children = kept;
    for (const c of node.children) {
      removed += pruneTree(c, deleted);
    }
    node.size -= removed;
    return removed;
  }

  async function runDelete(token: string) {
    const confirmed = confirmItems ?? [];
    const paths = confirmed.map((i) => i.path);
    const confirmedRiskyPaths = confirmed
      .filter((i) => i.safety === "Risky")
      .map((i) => i.path);
    confirmItems = null;
    if (paths.length === 0) return;
    error = null; // 清空上一轮分析期可能残留的错误横幅
    deletingPath = "";
    // 清掉上一次删除的放回结论（评审 #3）。它比同样残留的 toast 更必须清：toast 说的是
    // 「已移废纸篓 N 项」——一件**已经发生**的事，本次删除失败也不改变它的真假；而这句提示
    // 说的是「这些项能不能放回」——一个关于**当前状态**的结论。本次删除 reject 或零成功项时
    // 赋值语句根本不会执行（它在 `deleted.length > 0` 分支内），上一次那句「可在历史页放回 N 项」
    // 就会挂在屏上被读成本次的结论，而本次一项都没删掉。
    deleteNotice = null;
    setPhase("deleting");
    let deleted: string[] = [];
    let freed = 0;
    // 后端回执（U7/KTD6）：report 用来数落点映射，run_id 用来判断历史页有没有这次记录。
    // 两者都拿不到（命令层 reject）时保持 null——提示函数据此不编造任何关于放回的结论。
    let report: CleanReport | null = null;
    let runId: string | null = null;
    try {
      const response = await deleteMarked(paths, token, confirmedRiskyPaths, (e) => {
        if (typeof e === "string") return;
        if ("CleaningFile" in e) {
          deletingPath = e.CleaningFile.path;
        } else if ("CleaningDone" in e) {
          deleted = e.CleaningDone.deleted_paths;
          freed = e.CleaningDone.freed;
        } else if ("Error" in e) {
          error = e.Error;
        }
      });
      report = response.report;
      runId = response.run_id;
    } catch (err) {
      error = String(err);
    }
    if (tree && deleted.length > 0) {
      const set = new Set(deleted);
      pruneTree(tree, set);
      tree = { ...tree }; // 触发依赖 currentNode/trail/segments 的重算
      treeVersion += 1;
      // 删除祖先目录会连带移除其整棵子树；marked 里被独立标记的**后代**路径也随之失效，
      // 必须一并清出，否则残留陈旧标记（计数虚高、确认列表出现已不存在的路径）。
      const nextMarked = new Set(marked);
      for (const key of [...nextMarked]) {
        if (wasDeleted(key, deleted)) {
          nextMarked.delete(key);
        }
      }
      marked = nextMarked;
      const nextExpanded = new Set(expanded);
      for (const key of [...nextExpanded]) {
        if (wasDeleted(key, deleted)) {
          nextExpanded.delete(key);
        }
      }
      expanded = nextExpanded;
      const nextInitializedReviews = new Set(initializedReviews);
      for (const key of [...nextInitializedReviews]) {
        if (wasDeleted(key, deleted)) {
          nextInitializedReviews.delete(key);
        }
      }
      initializedReviews = nextInitializedReviews;
      // 跳转落点若已被删，高亮就指向一个不存在的行——连同标记一起清掉。
      if (jumpedPath && wasDeleted(jumpedPath, deleted)) {
        jumpedPath = null;
      }
      // 让展开中的大文件清单重取（U7）：删掉的文件不该还列在待办队列里。
      largeFilesReloadToken += 1;
      // 与 Clean 一致的诚实提示：已移废纸篓、可在访达恢复（R10，单实例）。
      toast = nextToast(toast, deleted.length, freed);
      // 第二行事实提示：指向历史页，但**按本批落点映射的实际结果限定**（R13）。一句笼统的
      // 「可在历史页放回」对未捕获落点的项就是一句数据恢复承诺——那些项账本里没有映射，
      // 历史页放不回来，只能去废纸篓手动处理。判断在纯函数里，护栏见其单测。
      deleteNotice = analyzerDeleteNotice(report, runId).message;
    }
    setPhase("ready");
  }

  function restoreInFinder() {
    void openTrash();
  }

  function barWidth(size: number): number {
    return maxChildSize > 0 ? Math.max(2, (size / maxChildSize) * 100) : 0;
  }

  /**
   * 收起 toast，并连带清掉那条事实提示。
   *
   * 两者必须同生同灭：提示说的是「这次删除的项能不能从历史页放回」，toast 一走它就没有了
   * 指代对象。收在一个函数里而不是在两个调用点各写一遍——自动消失与手动关闭漏掉任何一处，
   * 都会让下一次删除的 toast 挂着上一次的结论（上一次全捕获、这一次没捕获时正好说反）。
   */
  function dismiss() {
    toast = dismissToast();
    deleteNotice = null;
  }

  // toast 自动消失（6s）；新一次删除会重置计时（seq 变化触发 effect 重跑）。
  $effect(() => {
    const t = toast;
    if (!t) return;
    const seq = t.seq;
    const timer = setTimeout(() => {
      if (toast?.seq === seq) dismiss();
    }, 6000);
    return () => clearTimeout(timer);
  });

  // 当前层归因：ready 态下按可见节点批量查询一次，逐层复用（进层/回溯/剪树后 sortedChildren
  // 变化即重取）。requestToken 防陈旧异步写入——层切换后旧 Promise 完成也不得污染新层缓存
  // （声明见文件顶部：`startAnalyze` 也要递增它作废跨轮次的挂起响应）。
  // 失败静默降级为空 Map（全部显示「未识别」）：归因只是认知辅助，绝不阻断浏览或删除。
  $effect(() => {
    if (phase !== "ready") return;
    const paths = sortedChildren.map((n) => n.path);
    const token = ++attributionRequestToken;
    if (paths.length === 0) {
      attributionByPath = new Map();
      return;
    }
    void attributeNodes(paths)
      .then((results) => {
        if (token !== attributionRequestToken) return;
        attributionByPath = new Map(results.map((r) => [r.path, r]));
      })
      .catch(() => {
        if (token !== attributionRequestToken) return;
        attributionByPath = new Map();
      });
  });

  /**
   * 行内大文件高亮阈值（100 MiB）。必须与 core 的 `DEFAULT_LARGE_FILE_THRESHOLD` 一致，
   * 由 `large-file-threshold.test.ts` 静态解析 Rust 源文件断言——改一侧即红。
   *
   * 为什么不用后端回传的 `threshold`：`large_files` 命令只在用户展开大文件区块时才调用，
   * 而行内高亮在**普通浏览时**就要着色，那时还没有任何阈值可用。
   */
  const LARGE_FILE = 100 * 1024 * 1024;
  const SKELETON_ROWS = 6;
</script>

<Shell>
  {#snippet summary()}
    {#if phase !== "idle"}
      <SummaryHeader
        lead="占用"
        amount={headerAmount}
        segments={levelSegments}
        scanning={analyzing}
      />
      <!-- 对账告警：与 error 不同，它不阻断浏览，只声明「实时树有偏差、以完成后的权威结果为准」 -->
      {#if reconcileWarning}<p class="warn" role="status">{reconcileWarning}</p>{/if}
    {/if}
    <!-- 错误横幅在 idle 相位也须呈现：失败（根不可读、线程异常、槽提交失败）会把相位打回
         idle，若它留在 `phase !== "idle"` 门内，用户看到的就是「什么都没发生」（R13）。
         扫描期仍不显示——横幅的高度变化会推动列表位移（防跳变）。 -->
    {#if error && !analyzing}<p class="error" role="alert">出错：{error}</p>{/if}
  {/snippet}

  {#snippet list()}
    {#if phase === "idle"}
      <p class="hint">
        分析主目录磁盘占用，按体积降序逐层导航，标记大项后可移入废纸篓。
      </p>
    {:else}
      <!-- 面包屑在 analyzing 期同样呈现：没有它，下钻就成了单向门（R4） -->
      {#if trail.length > 0}
        <nav class="breadcrumb" aria-label="路径">
          {#each trail as crumb, i (crumb.name + i)}
            {#if i > 0}<span class="sep">/</span>{/if}
            <button class="crumb" onclick={() => gotoTrail(crumb.paths)}>
              {crumb.name}
            </button>
          {/each}
          <span class="crumb-size">{formatBytes(currentNode?.size ?? 0)}</span>
        </nav>
      {/if}

      {#if analyzing && sortedChildren.length === 0 && !currentNode}
        <!-- 导航目标已不在树中（跳过项撤销/权威树替换剪掉了它）：诚实说明并给回根的出口，
             而不是把用户留在一个空白层上（KD7/KTD8 的同一判据） -->
        <p class="hint">
          当前层已不在实时结果中，可能因权限不足被移除。<button
            class="linklike"
            onclick={() => goToLevel([])}>回到顶层</button
          >
        </p>
      {:else if analyzing && sortedChildren.length === 0}
        <!-- 「正在填充」而非「空目录」：live 态下两者不可区分，说成空目录是错误的确定性表述（R5） -->
        <ul class="rows" aria-hidden="true">
          {#each Array(SKELETON_ROWS) as _, i (i)}
            <li class="row skeleton-row">
              <span class="sk sk-check"></span>
              <span class="sk sk-name"></span>
              <span class="sk sk-bar"></span>
              <span class="sk sk-size"></span>
            </li>
          {/each}
        </ul>
        <p class="hint">正在填充这一层……</p>
      {:else if !currentNode}
        <p class="hint">
          当前层已不在结果中。<button class="linklike" onclick={() => goToLevel([])}
            >回到顶层</button
          >
        </p>
      {:else}
        {#if phase === "ready" && expanded.size > 0 && currentNode}
          {@const cliCommand = analyzeCommand(currentNode.path)}
          <div class="cli-hint">
            <span class="cli-label">在命令行继续分析此目录</span>
            <code>{cliCommand}</code>
            <CopyButton text={cliCommand} label="复制分析命令" />
            <span class="cli-note">只读分析当前目录，不代表删除</span>
          </div>
        {/if}
        <ul class="rows">
          {#each sortedChildren as node (`${currentNode?.path}\0${node.path}`)}
            {@const isMarked = marked.has(node.path)}
            {@const isLarge = node.is_file && node.size >= LARGE_FILE}
            {@const canEnter = canEnterNode(node)}
            {@const isExpanded = expanded.has(node.path)}
            {@const panelId = reviewPanelId(node.path)}
            {@const isJumped = jumpedPath === node.path}
            <li
              class="node"
              class:marked={isMarked}
              class:jumped={isJumped}
              data-node-path={node.path}
              animate:flip={{ duration: analyzing ? 0 : 200 }}
            >
              <div class="row">
                <label class="check">
                  <input
                    type="checkbox"
                    checked={isMarked}
                    onchange={() => toggleMark(node)}
                    aria-label={node.path}
                  />
                </label>
                <button
                  class="enter"
                  class:invisible={!canEnter}
                  disabled={!canEnter}
                  onclick={() => enter(node)}
                  aria-label="进入 {node.name}"
                >
                  <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true">
                    <path d="M3 2 L7 5 L3 8" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
                  </svg>
                </button>
                <span
                  class="name"
                  class:dir={!node.is_file}
                  class:large={isLarge}
                  class:struck={isMarked}
                  title={node.path}
                >
                  {#if isLarge}<span class="warn-glyph" aria-hidden="true">⚠</span>{/if}{node.name}
                </span>
                <AttributionTag attribution={attributionByPath.get(node.path)} />
                <span class="bar-wrap" aria-hidden="true">
                  <span class="bar" style="width: {barWidth(node.size)}%"></span>
                </span>
                <span class="size" class:struck={isMarked}>{formatBytes(node.size)}</span>
                <button
                  class="review-toggle"
                  onclick={() => toggleReview(node.path)}
                  aria-label="审查 {node.path}"
                  aria-expanded={isExpanded}
                  aria-controls={panelId}
                >
                  <span class="review-chevron" class:open={isExpanded} aria-hidden="true">›</span>
                  审查
                </button>
              </div>
              {#if initializedReviews.has(node.path)}
                <AnalyzeReviewRow path={node.path} {panelId} expanded={isExpanded} />
              {/if}
            </li>
          {/each}
        </ul>
        <!-- 大文件清单读后端 last_analyze 权威槽，故以 hasAuthoritativeTree 为门（KTD9）：
             analyzing 与 partial 期该槽是空或上一轮的树，再被本轮半截树的 existsInTree 过滤，
             得到的是一个语义上不存在的集合 -->
        {#if hasAuthoritativeTree}
          <LargeFiles
            onJump={jumpToPath}
            currentPath={jumpedPath}
            reloadToken={largeFilesReloadToken}
            {existsInTree}
          />
        {/if}
      {/if}
      <!-- 权限跳过区提到层分支**之外**：它承载的是「哪些目录读不全」这条信息，与当前层有无
           内容无关。放在 {:else} 分支内时，被跳过的目录一旦让所在层变空，提示就跟着消失——
           恰好在用户最需要知道原因的那一刻。补偿要做在失效本身上，不是某一条渲染路径上。
           analyzing 期即呈现：用户看到它就不会去标记那个不完整目录（R10 时序缺口的解药）。 -->
      <SkippedNoPermission {skipped} />
    {/if}
  {/snippet}

  {#snippet actions()}
    {#if phase === "idle"}
      <div class="btns">
        <button class="primary" onclick={startAnalyze}>分析主目录</button>
      </div>
    {:else if phase === "analyzing"}
      <div class="scan-actions">
        <!-- 全局总量与文件数在这里承载：header 已改为恒显示当前层，同屏不再有两个「占用」（R6） -->
        <span class="prog-text" aria-live="polite">
          分析中 · {fileCount} 个文件 · {formatBytes(totalSize)}
        </span>
        {#if marked.size > 0}
          <span class="marked-summary">
            已标记 {marked.size} 项 · {formatBytes(markedSize)}
          </span>
        {/if}
        <button class="ghost-danger" onclick={cancel}>取消</button>
      </div>
    {:else if phase === "partial"}
      <!-- 取消后：半截树可浏览、标记保留，但不能删——后端权威槽没有本轮树，在陈旧树上
           collect_marked 会删掉与屏上所见不同的范围（KTD7）。重新分析是唯一出口 -->
      <div class="btns">
        <span class="prog-text">
          已取消 · 结果不完整（{fileCount} 个文件）
        </span>
        {#if marked.size > 0}
          <span class="marked-summary">
            已标记 {marked.size} 项 · 需重新分析后才能删除
          </span>
        {/if}
        <button class="primary" onclick={startAnalyze}>重新分析</button>
      </div>
    {:else if phase === "deleting"}
      <div class="scan-actions">
        <span class="prog-text mono" title={deletingPath}>
          {deletingPath || "移入废纸篓中…"}
        </span>
      </div>
    {:else}
      <!-- ready -->
      <div class="btns">
        <span class="marked-summary">
          已标记 {marked.size} 项 · {formatBytes(markedSize)}
        </span>
        <button onclick={startAnalyze}>重新分析</button>
        <button
          class="primary delete"
          disabled={!canDelete}
          onclick={openConfirm}
        >
          删除标记
        </button>
      </div>
    {/if}
  {/snippet}
</Shell>

{#if toast}
  {#key toast.seq}
    <UndoToast
      count={toast.count}
      freed={toast.freed}
      note={deleteNotice}
      onRestore={restoreInFinder}
      onDismiss={dismiss}
    />
  {/key}
{/if}

{#if confirmItems}
  <ConfirmDelete
    items={confirmItems}
    onConfirm={runDelete}
    onCancel={() => (confirmItems = null)}
  />
{/if}

<style>
  .hint {
    margin: auto;
    max-width: 42ch;
    text-align: center;
    color: var(--ink-muted);
    font-size: 0.9em;
    line-height: 1.6;
  }
  .error {
    margin: var(--sp-2) 0 0;
    color: var(--state-danger);
    font-size: 0.85em;
  }
  /* 对账偏差：不是错误（浏览继续可用），故用 warning 而非 danger——红色只留给真实的
     不可恢复风险（PRODUCT.md 设计原则 1：危险是稀缺信号） */
  .warn {
    margin: var(--sp-2) 0 0;
    color: var(--state-warning);
    font-size: 0.85em;
  }
  /* 行内出口按钮（回到顶层）：视觉上是链接，语义上仍是按钮 */
  .linklike {
    padding: 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    text-decoration: underline;
    cursor: pointer;
  }
  .breadcrumb {
    display: flex;
    align-items: center;
    gap: var(--sp-1);
    flex-wrap: wrap;
    padding: 0 0 var(--sp-2);
    border-bottom: 1px solid var(--border-subtle);
    margin-bottom: var(--sp-2);
  }
  .sep {
    color: var(--ink-faint);
  }
  .crumb {
    background: none;
    border: none;
    color: var(--accent-explore);
    cursor: pointer;
    padding: 0 var(--sp-1);
    font-family: var(--font-ui);
    font-size: 0.9em;
  }
  .crumb:hover {
    text-decoration: underline;
  }
  .crumb-size {
    margin-left: auto;
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--ink-muted);
    font-size: 0.85em;
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .node {
    min-width: 0;
    border-radius: var(--radius);
  }
  .node:hover {
    background: var(--surface-raised);
  }
  /* 跳转落点（KTD5）：GUI 无光标，故用左侧 accent 竖条 + 淡底把"就是这一项"标出来。
     持久到下一次导航；与 .marked 的危险色区分——定位是中性事实，不是待删状态。
     声明在 .marked **之前**：两者同时命中时待删的危险底色应胜出（同特异性下后者赢），
     竖条仍保留，故"这是我跳来的那一项"与"它已被标记"两个信息并存。 */
  .node.jumped {
    background: color-mix(in oklch, var(--accent) 10%, transparent);
    box-shadow: inset 2px 0 0 var(--accent);
  }
  .node.marked {
    background: color-mix(in oklch, var(--state-danger) 14%, transparent);
  }
  .row {
    display: flex;
    align-items: center;
    gap: var(--sp-3);
    min-height: var(--row-height);
    padding: 0 var(--sp-1);
  }
  .check {
    display: flex;
    flex: 0 0 auto;
  }
  .check input {
    accent-color: var(--accent-explore);
    width: 15px;
    height: 15px;
    cursor: pointer;
  }
  .enter {
    flex: 0 0 auto;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: none;
    border: none;
    color: var(--accent-explore);
    cursor: pointer;
    padding: 0;
    width: 16px;
    height: 16px;
  }
  .enter.invisible {
    visibility: hidden;
    cursor: default;
  }
  /* R7：名列改用 UI 字体 + 弹性宽度，脱离终端等宽固定网格 */
  .name {
    flex: 1 1 auto;
    min-width: 8ch;
    font-family: var(--font-ui);
    font-size: 0.9em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--ink-primary);
  }
  .name.dir {
    color: var(--accent-explore);
  }
  .name.large {
    color: var(--state-warning);
  }
  .name.struck {
    text-decoration: line-through;
    color: var(--state-danger);
  }
  .warn-glyph {
    margin-right: var(--sp-1);
  }
  .bar-wrap {
    flex: 0 1 28%;
    height: 8px;
    background: color-mix(in oklch, var(--accent-explore) 12%, transparent);
    border-radius: 4px;
    overflow: hidden;
    min-width: 40px;
  }
  .bar {
    display: block;
    height: 100%;
    background: var(--accent-explore);
    border-radius: 4px;
  }
  .size {
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--ink-muted);
    flex: 0 0 auto;
    width: 9ch;
    text-align: right;
  }
  .size.struck {
    text-decoration: line-through;
    color: var(--state-danger);
  }
  .review-toggle {
    display: inline-flex;
    align-items: center;
    gap: var(--sp-1);
    flex: 0 0 auto;
    padding: var(--sp-1) var(--sp-2);
    color: var(--accent-explore);
    font-size: 0.78em;
  }
  .review-chevron {
    display: inline-block;
    transition: transform var(--dur-fast) var(--ease-out-quart);
  }
  .review-chevron.open {
    transform: rotate(90deg);
  }
  .cli-hint {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    flex-wrap: wrap;
    min-width: 0;
    padding: var(--sp-2) var(--sp-3);
    margin-bottom: var(--sp-2);
    border: 1px dashed var(--border-subtle);
    border-radius: var(--radius);
    background: var(--surface-raised);
  }
  .cli-label,
  .cli-note {
    color: var(--ink-muted);
    font-size: 0.78em;
  }
  .cli-hint code {
    min-width: 0;
    max-width: 100%;
    overflow-wrap: anywhere;
    font-family: var(--font-mono);
    font-size: 0.8em;
    color: var(--ink-primary);
  }
  .cli-note {
    color: var(--ink-faint);
  }
  /* 扫描期骨架行：与真实行同高，避免就绪时列表区高度突变（防跳变） */
  .skeleton-row {
    pointer-events: none;
  }
  .sk {
    display: block;
    height: 10px;
    border-radius: 4px;
    background: var(--surface-raised);
    animation: pulse 1.4s ease-in-out infinite;
  }
  .sk-check {
    width: 15px;
    height: 15px;
    flex: 0 0 auto;
  }
  .sk-name {
    flex: 1 1 auto;
  }
  .sk-bar {
    flex: 0 1 28%;
    height: 8px;
  }
  .sk-size {
    width: 9ch;
    flex: 0 0 auto;
  }
  @keyframes pulse {
    0%,
    100% {
      opacity: 0.5;
    }
    50% {
      opacity: 0.9;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .sk {
      animation: none;
    }
    .review-chevron {
      transition: none;
    }
  }
  .scan-actions {
    display: flex;
    align-items: center;
    gap: var(--sp-4);
  }
  .prog-text {
    flex: 1 1 auto;
    color: var(--ink-muted);
    font-size: 0.85em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .prog-text.mono {
    font-family: var(--font-mono);
  }
  .btns {
    display: flex;
    justify-content: flex-end;
    align-items: center;
    gap: var(--sp-3);
  }
  .marked-summary {
    margin-right: auto;
    font-size: 0.85em;
    color: var(--ink-muted);
    font-variant-numeric: tabular-nums;
  }
  button {
    font-family: var(--font-ui);
    font-size: 0.9em;
    padding: var(--sp-2) var(--sp-4);
    border-radius: var(--radius);
    border: 1px solid var(--border-subtle);
    background: var(--surface-raised);
    color: var(--ink-primary);
    cursor: pointer;
  }
  button:hover:not(:disabled) {
    border-color: var(--ink-muted);
  }
  button:disabled {
    color: var(--ink-faint);
    cursor: not-allowed;
  }
  .primary {
    border-color: var(--accent);
    color: var(--accent);
    font-weight: 600;
  }
  .delete {
    border-color: var(--state-danger);
    color: var(--state-danger);
  }
  .ghost-danger {
    flex: 0 0 auto;
    border-color: var(--state-danger);
    color: var(--state-danger);
    padding: var(--sp-1) var(--sp-3);
  }
  /* enter/crumb 无边框，hover 不加边框 */
  .enter:hover:not(:disabled),
  .crumb:hover {
    border: none;
  }
</style>
