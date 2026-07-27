<script lang="ts">
  import { tick } from "svelte";
  import { flip } from "svelte/animate";
  import {
    analyze,
    classifyMarked,
    attributeNodes,
    deleteMarked,
    cancelScan,
    openTrash,
    userHome,
    type DirNode,
    type PathSafety,
    type NodeAttribution,
  } from "../lib/ipc";
  import { analyzeCommand, formatBytes, dirSegments } from "../lib/format";
  import { ancestorPathsTo } from "../lib/navpath";
  import { withViewTransition } from "../lib/transition";
  import { nextToast, dismissToast, type ToastState } from "../lib/toast";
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

  type Phase = "idle" | "analyzing" | "ready" | "deleting";

  let phase = $state<Phase>("idle");
  let tree = $state<DirNode | null>(null);
  let navPaths = $state<string[]>([]); // 从根向下逐层的绝对路径（不含根）
  let marked = $state<Map<string, number>>(new Map()); // path → size（用于确认清单）
  // 当前可见层的只读归因缓存（path → 归因）。进层时按可见节点一次性批量查询，逐层复用，
  // 不逐节点发 IPC；纯认知辅助，不参与标记/预选/删除授权（R5）。
  let attributionByPath = $state<Map<string, NodeAttribution>>(new Map());
  let expanded = $state<Set<string>>(new Set()); // 仅当前导航层；证据缓存由 keyed 行组件独占
  let initializedReviews = $state<Set<string>>(new Set()); // 首次展开后才挂载，折叠时保留证据缓存
  let fileCount = $state(0);
  let totalSize = $state(0);
  let error = $state<string | null>(null);
  let skipped = $state<string[]>([]);
  let confirmItems = $state<ConfirmItem[] | null>(null);
  let deletingPath = $state("");
  let toast = $state<ToastState>(null);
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

  // ---- Cmd+K 命令面板路由动作命令（U4）。Analyze 是「浏览+逐项标记」模型：删除命令用
  // 「删除标记」而非「移入废纸篓」（R6 词汇一致）。openConfirm 先 classifyMarked 回查安全分级、
  // 失败保守归 Risky（fail-closed）——命令层引它即继承该保护，绝不绕过 ConfirmDelete（KTD3）。
  // enter/gotoTrail 需入参（哪个节点/哪层）→ 出范围（KTD5）。----
  const paletteCommands = $derived<Command[]>([
    ...(phase === "idle" || phase === "ready"
      ? [{ id: "analyze.start", title: phase === "idle" ? "分析主目录" : "重新分析", keywords: ["analyze", "scan", "fenxi", "saomiao"], run: startAnalyze }]
      : []),
    ...(phase === "analyzing"
      ? [{ id: "analyze.cancel", title: "取消", keywords: ["cancel", "quxiao"], run: cancel }]
      : []),
    ...(phase === "ready" && marked.size > 0
      ? [{ id: "analyze.deleteMarked", title: "删除标记", keywords: ["delete", "marked", "shanchu", "biaoji"], run: openConfirm }]
      : []),
  ]);
  registerRouteCommands(() => paletteCommands);

  // 当前所在节点：按 navPaths 从 tree 走下去（存储序，健壮于剪树后的引用变化）
  const currentNode = $derived.by(() => {
    if (!tree) return null;
    let node = tree;
    for (const p of navPaths) {
      const next = node.children.find((c) => c.path === p);
      if (!next) break;
      node = next;
    }
    return node;
  });

  // 显示序：当前层按 size 降序（DESIGN.md §6.0 分析器行）
  const sortedChildren = $derived.by(() => {
    if (!currentNode) return [];
    return [...currentNode.children].sort((a, b) => b.size - a.size);
  });
  const maxChildSize = $derived(
    sortedChildren.length > 0 ? sortedChildren[0].size : 0,
  );

  // 首屏主数字（R6）：扫描期取实时累加总量，就绪后定格为当前导航层总占用。
  const headerAmount = $derived(
    analyzing ? totalSize : (currentNode?.size ?? 0),
  );
  // move 5 空间地理分区（R4/R5）：分段横条呈现**当前层** top 消费者；扫描期无树→空段。
  const levelSegments = $derived(
    currentNode && !analyzing ? dirSegments(currentNode.children) : [],
  );

  // 面包屑：根 + 每层 { name, paths }（点击回溯到该层）
  const trail = $derived.by(() => {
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

  const markedItems = $derived(
    [...marked.entries()].map(([path, size]) => ({ path, size })),
  );
  const markedSize = $derived(markedItems.reduce((s, i) => s + i.size, 0));

  function setPhase(p: Phase) {
    withViewTransition(() => {
      phase = p;
    });
  }

  async function startAnalyze() {
    tree = null;
    marked = new Map();
    // 换层三件套（含清落点高亮）走唯一入口：重新分析等于回到根层，若在这里手写重置就会
    // 漏掉 jumpedPath——上一轮的落点高亮会跨轮次残留，指向一个属于旧树的路径。
    goToLevel([]);
    fileCount = 0;
    totalSize = 0;
    error = null;
    skipped = [];
    setPhase("analyzing");
    try {
      const root = await userHome();
      // 后端 analyze 返回 finalize 后的完整树 + 扫描期 Progress 累加（增量树流式为后续版本）。
      tree = await analyze(root, (e) => {
        if (typeof e === "string") return; // "Finished"
        if ("Progress" in e) {
          fileCount = e.Progress.file_count;
          totalSize = e.Progress.total_size;
        } else if ("SkippedNoPermission" in e) {
          skipped.push(e.SkippedNoPermission.path);
        }
      });
      setPhase("ready");
    } catch (err) {
      // 取消后已有部分树则进 ready 展示；否则回 idle 并报错。
      if (tree) setPhase("ready");
      else {
        error = String(err);
        setPhase("idle");
      }
    }
  }

  function cancel() {
    void cancelScan();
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

  function enter(node: DirNode) {
    if (node.is_file || node.children.length === 0) return;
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

  function toggleMark(node: DirNode) {
    const next = new Map(marked);
    if (next.has(node.path)) next.delete(node.path);
    else next.set(node.path, node.size);
    marked = next;
  }

  async function openConfirm() {
    if (marked.size === 0) return;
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
    setPhase("deleting");
    let deleted: string[] = [];
    let freed = 0;
    try {
      await deleteMarked(paths, token, confirmedRiskyPaths, (e) => {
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
    } catch (err) {
      error = String(err);
    }
    if (tree && deleted.length > 0) {
      const set = new Set(deleted);
      pruneTree(tree, set);
      tree = { ...tree }; // 触发依赖 currentNode/trail/segments 的重算
      // 删除祖先目录会连带移除其整棵子树；marked 里被独立标记的**后代**路径也随之失效，
      // 必须一并清出，否则残留陈旧标记（计数虚高、确认列表出现已不存在的路径）。
      const nextMarked = new Map(marked);
      for (const key of [...nextMarked.keys()]) {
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
    }
    setPhase("ready");
  }

  function restoreInFinder() {
    void openTrash();
  }

  function barWidth(size: number): number {
    return maxChildSize > 0 ? Math.max(2, (size / maxChildSize) * 100) : 0;
  }

  // toast 自动消失（6s）；新一次删除会重置计时（seq 变化触发 effect 重跑）。
  $effect(() => {
    const t = toast;
    if (!t) return;
    const seq = t.seq;
    const timer = setTimeout(() => {
      if (toast?.seq === seq) toast = dismissToast();
    }, 6000);
    return () => clearTimeout(timer);
  });

  // 当前层归因：ready 态下按可见节点批量查询一次，逐层复用（进层/回溯/剪树后 sortedChildren
  // 变化即重取）。requestToken 防陈旧异步写入——层切换后旧 Promise 完成也不得污染新层缓存。
  // 失败静默降级为空 Map（全部显示「未识别」）：归因只是认知辅助，绝不阻断浏览或删除。
  let attributionRequestToken = 0;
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
      <!-- 扫描期不在摘要区显示错误横幅：其高度变化会推动列表位移（防跳变）；错误在完成后呈现 -->
      {#if error && !analyzing}<p class="error" role="alert">出错：{error}</p>{/if}
    {/if}
  {/snippet}

  {#snippet list()}
    {#if phase === "idle"}
      <p class="hint">
        分析主目录磁盘占用，按体积降序逐层导航，标记大项后可移入废纸篓。
      </p>
    {:else}
      {#if trail.length > 0 && !analyzing}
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

      {#if analyzing}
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
            {@const canEnter = !node.is_file && node.children.length > 0}
            {@const isExpanded = expanded.has(node.path)}
            {@const panelId = reviewPanelId(node.path)}
            {@const isJumped = jumpedPath === node.path}
            <li
              class="node"
              class:marked={isMarked}
              class:jumped={isJumped}
              data-node-path={node.path}
              animate:flip={{ duration: 200 }}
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
        <LargeFiles
          onJump={jumpToPath}
          currentPath={jumpedPath}
          reloadToken={largeFilesReloadToken}
          {existsInTree}
        />
        <SkippedNoPermission {skipped} />
      {/if}
    {/if}
  {/snippet}

  {#snippet actions()}
    {#if phase === "idle"}
      <div class="btns">
        <button class="primary" onclick={startAnalyze}>分析主目录</button>
      </div>
    {:else if phase === "analyzing"}
      <div class="scan-actions">
        <span class="prog-text" aria-live="polite">
          分析中 · {fileCount} 个文件 · {formatBytes(totalSize)}
        </span>
        <button class="ghost-danger" onclick={cancel}>取消</button>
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
          disabled={marked.size === 0}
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
      onRestore={restoreInFinder}
      onDismiss={() => (toast = dismissToast())}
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
