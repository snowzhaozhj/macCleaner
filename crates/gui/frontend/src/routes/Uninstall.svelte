<script lang="ts">
  /**
   * 「卸载」路由（move 7 第二段 / plan 021）。**两阶段**应用卸载，镜像 CLI `maccleaner uninstall`：
   * 阶段一列已装应用（可搜索、体积降序），阶段二对选定应用解析 `~/Library` 残留、与 app
   * bundle 合成一份可审查 `ScanResult`，走与 Clean/Purge 一致的安全预选、证据、type-to-confirm、
   * 移废纸篓删除。因流程与 Clean/Purge（单阶段扫→删）不同，显式定义九态相位机——每状态漏
   * 定义即成空白/冻结屏。残留审查复用 StreamingList（knownOrder=[] 动态类目）+ 删除信任链。
   *
   * 删除后的回执带**一键撤销**（U6/R20，与孤儿清理同形）：后端删除时旁路写账本并回传 `run_id`
   * 作为锚点。撤销成功后**重扫**已安装应用（KTD7）——删除成功时该应用已从列表剔除，而放回可能
   * 只成功一半，故列表只认磁盘，不认账本里的成功删除路径清单。回执另给一句「本体是否回到原址」
   * 的判读（R30）：逐项计数说不清「应用回来了没有」。
   */
  import { onMount } from "svelte";
  import {
    scanUninstall,
    resolveLeftovers,
    uninstall,
    cancelScan,
    openTrash,
    undo,
    trashLandingCount,
    type AppInfo,
    type CleanReport,
    type RestoreReport,
  } from "../lib/ipc";
  import {
    computeSegments,
    aggregateByCategory,
    formatBytes,
    shellQuote,
    type LiveItem,
  } from "../lib/format";
  import { appBundlePathOf, bundleRestoreVerdict } from "../lib/bundle-restore";
  import { withViewTransition } from "../lib/transition";
  import { nextToast, dismissToast, type ToastState } from "../lib/toast";
  import Shell from "../lib/Shell.svelte";
  import SummaryHeader from "../lib/SummaryHeader.svelte";
  import StreamingList from "../lib/StreamingList.svelte";
  import SkippedNoPermission from "../lib/SkippedNoPermission.svelte";
  import CleanReceipt from "../lib/CleanReceipt.svelte";
  import UndoToast from "../lib/UndoToast.svelte";
  import ConfirmDelete from "../lib/ConfirmDelete.svelte";
  import type { ConfirmItem } from "../lib/ConfirmDelete.svelte";
  import type { Command } from "../lib/palette";
  import { registerRouteCommands } from "../lib/palette-registry.svelte";

  // 显式相位机（KTD6）：list→review→delete 无法照搬 Clean/Purge 的 idle/scanning/results。
  type Phase =
    | "listLoading" | "listReady" | "listEmpty" | "listError"
    | "reviewLoading" | "reviewReady" | "reviewError"
    | "deleting" | "done";

  let phase = $state<Phase>("listLoading");
  let apps = $state<AppInfo[]>([]);
  let search = $state("");
  let selectedApp = $state<AppInfo | null>(null);
  let reviewItems = $state<LiveItem[]>([]);
  let error = $state<string | null>(null);
  let skipped = $state<string[]>([]);

  let confirmItems = $state<ConfirmItem[] | null>(null);
  let cleaningPath = $state("");
  let lastReport = $state<CleanReport | null>(null);
  let toast = $state<ToastState>(null);
  // 本次删除写出的账本条目锚点（R5/KTD6）。为 null 即「无可撤销目标」——无成功项或写账本失败，
  // 两者共用这一个空值是刻意接受的歧义：对用户的后果相同，故回执不显撤销、退回访达手动放回。
  let lastRunId = $state<string | null>(null);
  // 本次**确实被删掉的**应用本体路径；本体未删（用户取消勾选/删除失败）时为 null。
  // 撤销回执据此判本体是否回位（R30）；为 null 时不下任何本体结论。
  let deletedBundlePath = $state<string | null>(null);
  // 撤销成功后重扫失败的原因。不静默：撤销放回了应用而列表仍在藏着它，属于界面与磁盘不一致。
  let rescanError = $state<string | null>(null);

  // ---- 阶段一：应用列表派生（搜索过滤 + 体积降序，R3/R4）----
  // 体积降序只依赖 apps，与搜索无关——单独派生，避免每次按键都重排整表
  // （filter 保序 + sort 稳定，输出与「先过滤再排序」逐字一致）。
  const sortedApps = $derived([...apps].sort((x, y) => y.size - x.size));
  const filteredApps = $derived.by(() => {
    const q = search.trim().toLowerCase();
    if (!q) return sortedApps;
    return sortedApps.filter(
      (a) =>
        a.name.toLowerCase().includes(q) ||
        (a.bundle_id?.toLowerCase().includes(q) ?? false),
    );
  });
  // 零命中：有应用但搜索无匹配（区别于 listEmpty 真空扫描，AE2）。
  const zeroMatch = $derived(
    search.trim().length > 0 && filteredApps.length === 0 && apps.length > 0,
  );

  // ---- 阶段二：残留审查派生 ----
  const reviewing = $derived(
    phase === "reviewLoading" || phase === "reviewReady" || phase === "reviewError" || phase === "deleting",
  );
  const reviewCats = $derived(aggregateByCategory(reviewItems, [], true));
  const selectedItems = $derived(reviewItems.filter((i) => i.selected));
  const selectedSize = $derived(
    reviewItems.reduce((s, i) => (i.selected ? s + i.size : s), 0),
  );
  const segments = $derived(
    computeSegments(reviewCats.map((c) => ({ ...c, size: c.selectedSize }))),
  );
  // 残留说明（AE4/AE10）：无 bundle_id vs 有 bundle_id 但零残留，两措辞须不同。
  //
  // 本体按**分类锚点**定位（`CATEGORY_APP_BUNDLE`，镜像核心层常量，R9/R30），不按「resolve
  // 契约保证本体是首项」这条位置不变量。此前这里刻意选了位置：那时后端的「应用」只是一句本地
  // 文案，耦合它等于耦合一个随时会被改的串。KTD5 把它收敛成三面共用的核心层常量之后，取舍翻转了
  // ——它现在是一个**被设计成读取锚点**的值，两侧漂移由 `categories.test.ts` 直接读 models.rs 拦住，
  // 而位置契约在删除之后的判读里根本不够用（那时能信的只有项分类与逐项放回状态）。
  // 锚点取不到时全部退化到 fail-safe 分支：不给残留说明、不剪列表、不对本体是否回位下结论。
  const bundlePath = $derived(appBundlePathOf(reviewItems));
  const hasBundleId = $derived(!!selectedApp?.bundle_id);
  const leftoverCount = $derived(Math.max(0, reviewItems.length - (bundlePath ? 1 : 0)));
  const noBundleNote = $derived(phase === "reviewReady" && !hasBundleId);
  const noLeftoverNote = $derived(phase === "reviewReady" && hasBundleId && leftoverCount === 0);

  // ---- Cmd+K 命令面板路由动作命令（U3）。两阶段九态：list 阶段可重扫，review 阶段可返回/删除。
  // selectApp 需入参（选哪个 App）→ 出范围（KTD5）。删除经 primaryDelete 保留分流（KTD3）。----
  const paletteCommands = $derived<Command[]>([
    ...(phase === "listReady" || phase === "listEmpty" || phase === "listError"
      ? [{ id: "uninstall.rescan", title: "重新扫描应用", keywords: ["rescan", "scan", "saomiao", "yingyong"], run: startListScan }]
      : []),
    ...(phase === "reviewReady" || phase === "reviewError" || phase === "done"
      ? [{ id: "uninstall.back", title: "返回应用列表", keywords: ["back", "list", "fanhui", "liebiao"], run: backToList }]
      : []),
    ...(phase === "reviewReady" && selectedItems.length > 0
      ? [{ id: "uninstall.trash", title: "移入废纸篓", keywords: ["trash", "delete", "feizhilou"], run: primaryDelete }]
      : []),
  ]);
  registerRouteCommands(() => paletteCommands);

  function setPhase(p: Phase) {
    withViewTransition(() => {
      phase = p;
    });
  }

  // ---- 阶段一：列应用（进入即扫，F1）----
  async function startListScan() {
    error = null;
    setPhase("listLoading");
    try {
      const result = await scanUninstall();
      apps = result;
      setPhase(result.length > 0 ? "listReady" : "listEmpty");
    } catch (err) {
      error = String(err);
      setPhase("listError");
    }
  }

  // ---- 阶段二：选应用解析残留（F2）----
  async function selectApp(app: AppInfo) {
    selectedApp = app;
    error = null;
    reviewItems = [];
    skipped = [];
    setPhase("reviewLoading");
    try {
      const result = await resolveLeftovers(app.path, app.bundle_id, app.size);
      reviewItems = result.categories.flatMap((g) =>
        g.items.map((it) => ({
          path: it.path,
          size: it.size,
          safety: it.safety,
          category: it.category,
          impact: it.impact,
          recovery: it.recovery,
          selected: it.selected,
        })),
      );
      skipped = result.skipped_no_permission ?? [];
      setPhase("reviewReady");
    } catch (err) {
      error = String(err);
      setPhase("reviewError");
    }
  }

  // 返回应用列表（R9）：保留列表，清空审查态。
  function backToList() {
    selectedApp = null;
    reviewItems = [];
    skipped = [];
    error = null;
    setPhase(apps.length > 0 ? "listReady" : "listEmpty");
  }

  function toggle(item: LiveItem) {
    item.selected = !item.selected;
  }

  // ---- 阶段三：删除（纯 Safe/Moderate 直删；含 Risky 走 type-to-confirm，R10）----
  function primaryDelete() {
    if (selectedItems.length === 0) return;
    if (selectedItems.some((i) => i.safety === "Risky")) {
      confirmItems = selectedItems.map((i) => ({
        path: i.path,
        size: i.size,
        safety: i.safety,
        impact: i.impact,
        recovery: i.recovery,
      }));
      return;
    }
    void doUninstall(
      selectedItems.map((i) => i.path),
      "",
    );
  }

  async function doUninstall(paths: string[], token: string) {
    confirmItems = null;
    if (paths.length === 0) return;
    error = null;
    cleaningPath = "";
    // 清旧回执：否则上次成功删除的 report 会在本次删除 reject（report 为 null）时残留，
    // done 相位把它误当本次成功回执展示、且错误被吞（reliability：destructive op 后须诚实报错）。
    // 撤销锚点与本体判读同属回执派生态，一并清——留着上一次的 run_id 就等于给本次失败的删除
    // 配了一个能放回**上一次**清理的按钮。
    lastReport = null;
    lastRunId = null;
    deletedBundlePath = null;
    rescanError = null;
    // 撤销态整体归零（评审 #2）：`undoResult` 之外，**在途的 `undoPromise` 也必须清**。
    // 留着它，`runUndo` 的 `??=` 合并就会跨轮次复用——上一次清理的 undo 还在飞，用户回到列表
    // 删了另一个应用，点本次的「撤销清理」拿到的却是上一次那个 promise（放回的是上一次的项，
    // 结果还会写进共享回执）。`undoRunId` 归零使下一轮必然重新发 IPC。
    undoRunId = null;
    undoResult = null;
    undoPromise = null;
    const uninstalledPath = selectedApp?.path; // 原始 AppInfo 路径，用于从 apps 列表剔除
    const targetBundle = bundlePath; // 本体 canonical 路径（按分类锚点定位，见上）
    setPhase("deleting");
    let report: CleanReport | null = null;
    let runId: string | null = null;
    try {
      const resp = await uninstall(paths, token, (e) => {
        if (typeof e === "string") return;
        if ("CleaningFile" in e) cleaningPath = e.CleaningFile.path;
        else if ("Error" in e) error = e.Error;
      });
      report = resp.report;
      runId = resp.run_id;
    } catch (err) {
      error = String(err);
    }
    if (report) {
      lastReport = report;
      lastRunId = runId;
      // 仅当 app 本体确被删除才认定「这个应用被卸载了」（R18/AE9）：用户可能取消勾选本体只删
      // 残留、或本体删除失败（占用/权限）——那时应用仍在装，既不该从列表剔除，撤销回执也不该
      // 谈本体回位（correctness/adversarial/reliability 共识）。
      // targetBundle 与 report.cleaned 同为 canonical 路径；apps 按原始路径剔除。
      const bundleDeleted =
        !!targetBundle && report.cleaned.some((c) => c.success && c.path === targetBundle);
      deletedBundlePath = bundleDeleted ? targetBundle : null;
      if (report.success_count > 0) {
        toast = nextToast(toast, report.success_count, report.total_freed);
        if (bundleDeleted && uninstalledPath) {
          apps = apps.filter((a) => a.path !== uninstalledPath);
        }
      }
    }
    setPhase("done");
  }

  function restoreInFinder() {
    void openTrash();
  }

  // ---- 撤销（R20/R22/KTD7）：与孤儿清理回执同形，仅当本次写出账本条目**且至少有一项落点映射**时可用。----
  // 至多发一次 IPC——undoPromise 合并并发、undoResult 缓存有实际放回的结果。
  //
  // 三者一律**按 run_id 绑定**（评审 #2）。这是 History 页那套「代次」纪律在本页的形态：
  // 晚发出的必须压过早发出的，早发出的响应不得写进晚一轮的状态。少了这条绑定，
  // 「A 的 undo 在飞 → 离开回执 → 清理 B → 点 B 的撤销」会让 B 拿到 A 的 promise 与 A 的结果。
  let undoRunId: string | null = null;
  let undoResult: RestoreReport | null = null;
  let undoPromise: Promise<RestoreReport> | null = null;

  function runUndo(): Promise<RestoreReport> {
    const id = lastRunId;
    if (!id) return Promise.resolve({ outcomes: [], dry_run: false });
    // 在途/缓存只在**同一 run_id** 上复用。锚点已换（新一轮清理）却沿用旧句柄，就是把上一次
    // 清理的放回当成本次的——doUninstall 已归零，这里再守一道：撤销是破坏性动作，不靠单点。
    if (undoRunId !== id) {
      undoRunId = id;
      undoResult = null;
      undoPromise = null;
    }
    if (undoResult) return Promise.resolve(undoResult);
    undoPromise ??= undo(id)
      .then((r) => {
        // 迟到响应门禁：发起时的 id 已不是当前锚点（用户期间又删了一次）→ 结果只回给当初的
        // 调用方，绝不写进共享的 undoResult、也不触发重扫（那会用旧一轮的事实覆盖新一轮的列表）。
        if (lastRunId !== id) return r;
        if (r.outcomes.length > 0) {
          undoResult = r;
          // 放回动过磁盘 → 重扫，让列表以磁盘为准（下）。
          void rescanAfterUndo();
        }
        return r;
      })
      .finally(() => {
        // 只清**自己那一轮**的在途句柄：期间若已开始新一轮，undoPromise 里躺着的是新一轮的
        // promise，无条件置 null 会把它丢掉、使那一轮的合并失效（并发点两次即发两次 IPC）。
        if (undoRunId === id) undoPromise = null;
      });
    return undoPromise;
  }

  /**
   * 撤销后重扫已安装应用（KTD7/R22）。
   *
   * 删除成功时该应用已被从 `apps` 剔除，撤销后必须让它以磁盘为准回来——**不手工往列表里塞回
   * 一条**：塞回去的是「我们以为的样子」，而放回可能只成功一半（本体因原址被占留在废纸篓，
   * 残留却全放回了）。同理绝不能拿账本的成功删除路径列表回滚：那份清单含本次没能放回的项，
   * 用它会让界面显示磁盘上不存在的东西。重扫是唯一以磁盘为准的数据源。
   *
   * 停在 done 相位重扫（不切 listLoading）：回执还要给用户读「本体是否回位」这句结论，
   * 切相位会把它连同回执一起换掉。
   */
  async function rescanAfterUndo() {
    rescanError = null;
    try {
      apps = await scanUninstall();
    } catch (err) {
      // 不静默：撤销成功但重扫失败时，列表可能仍在藏着一个已经回到磁盘上的应用。
      rescanError = String(err);
    }
  }

  /**
   * 本次成功项中带**完整落点映射**（`trashed_to` + `trashed_ino` 成对）的项数。
   * 判据与分析器提示共用 `trashLandingCount`（ipc.ts），不在本文件重写一份。
   */
  const landedCount = $derived(trashLandingCount(lastReport));

  /**
   * 撤销入口的条件：**有账本行 且 至少一项有落点映射**（评审 #1）。
   *
   * 「记录 ≠ 能放回」是本轮的核心语义：`record_run_at` 在一项落点都没捕获到时照样写成功并
   * 回一个 `run_id`（后端 `pick_new_trash_entry` 在差集歧义、读不到废纸篓、stat 失败时诚实返回
   * None）。只看 `run_id` 就会给出一个必然拿到空恢复报告的「撤销清理」按钮——那是拿一个假的
   * 恢复承诺换取界面上的对称。与分析器路径（提示按落点实际结果限定措辞）这才对齐。
   *
   * 注意判据是「至少一项」而非「全部」：部分未捕获时那个按钮仍然真能放回捕获到的那些项，
   * 一刀切隐藏会把一条真实可用的恢复路径也拿走（回执随后会逐项列出跳过/失败）。
   */
  const undoAction = $derived<(() => Promise<RestoreReport>) | null>(
    lastRunId !== null && landedCount > 0 ? runUndo : null,
  );

  /**
   * 撤销入口消失时的**出路说明**：账本记了这一行，却一项落点都没记下。
   *
   * 按钮没了，用户仍需知道东西在哪、怎么拿回来——回执自带的「文件在废纸篓中可恢复 · 在访达中
   * 恢复」是那条出路，这句话补的是「为什么没有一键撤销」。措辞只陈述事实，不承诺能放回。
   *
   * 只覆盖「有账本行」这一支：`run_id` 为空时账本里根本没有这一行，说「账本没记下落点」是把
   * 用户引向一个不存在的记录，那种情形维持回执的通用文案（R5 的既有行为）。
   * `success_count > 0` 是必要前提——没有成功项就没有东西在废纸篓里，不能说「已移入废纸篓」。
   */
  const noLandingNote = $derived(
    phase === "done" &&
      lastRunId !== null &&
      (lastReport?.success_count ?? 0) > 0 &&
      landedCount === 0,
  );

  /**
   * 回执的补充判读：本体是否回到原址（R30/AE18）。
   *
   * 一次卸载是一个语义单元，「已放回 3 项」说不清应用回来了没有——本体因原址被占留在废纸篓、
   * 残留全部放回，那三项也是真的。判读逻辑在 `bundle-restore.ts`（纯函数、单测覆盖），
   * 这里只把「哪一项是本体」这个只有路由知道的事实喂给它。
   */
  function undoNote(result: RestoreReport): string | null {
    return bundleRestoreVerdict(result, deletedBundlePath).message;
  }

  function onUndone() {
    toast = dismissToast();
  }

  // toast 自动消失（6s），同 Clean/Purge。
  $effect(() => {
    const t = toast;
    if (!t) return;
    const seq = t.seq;
    const timer = setTimeout(() => {
      if (toast?.seq === seq) toast = dismissToast();
    }, 6000);
    return () => clearTimeout(timer);
  });

  onMount(() => {
    void startListScan();
    return () => {
      // 仅删除在途时协作取消（uninstall 走 begin_operation）；list/review 是纯查询无取消 flag，
      // 无条件 cancel 会与下一 tab mount 的 begin_operation 竞速。
      if (phase === "deleting") void cancelScan();
    };
  });
</script>

<Shell>
  {#snippet summary()}
    {#if phase === "done"}
      {#if lastReport}
        <CleanReceipt
          report={lastReport}
          onRestore={restoreInFinder}
          onUndo={undoAction}
          {onUndone}
          {undoNote}
        />
        {#if noLandingNote}
          <!-- 没有一键撤销时的出路说明：只说事实（在废纸篓、账本没有落点、只能手动放回），
               不承诺放回。上方回执的「在访达中恢复」就是那条手动路径。 -->
          <p class="note" data-testid="uninstall-no-landing-note">
            这次清理已记入历史，但未能记下这些项在废纸篓中的落点，因此无法一键放回；请在访达的废纸篓里手动放回。
          </p>
        {/if}
        {#if rescanError}
          <!-- 撤销放回了应用但重扫失败：列表可能仍在藏着一个已回到磁盘的应用，如实说而不静默。 -->
          <p class="error" role="alert">
            撤销后重新扫描应用失败：{rescanError}。返回列表后请手动「重新扫描应用」核对。
          </p>
        {/if}
      {:else}
        <p class="error" role="alert">卸载失败：{error ?? "未知错误"}</p>
      {/if}
    {:else if reviewing}
      <SummaryHeader amount={selectedSize} {segments} scanning={false} />
      {#if selectedApp}
        <p class="review-app" title={selectedApp.path}>
          卸载 <strong>{selectedApp.name}</strong>
          {#if selectedApp.version}<span class="ver">v{selectedApp.version}</span>{/if}
        </p>
      {/if}
      {#if error && phase !== "deleting"}<p class="error" role="alert">出错：{error}</p>{/if}
    {:else}
      <!-- 阶段一 list 相位 -->
      <div class="list-summary">
        <span class="ls-title">已安装应用</span>
        {#if phase === "listReady"}<span class="ls-count">{apps.length} 个</span>{/if}
      </div>
      {#if error}<p class="error" role="alert">出错：{error}</p>{/if}
    {/if}
  {/snippet}

  {#snippet list()}
    {#if phase === "listLoading"}
      <p class="loading" role="status" aria-live="polite">扫描应用中…</p>
      <ul class="skeletons" aria-hidden="true">
        {#each [0, 1, 2, 3] as i (i)}
          <li class="skeleton-row"></li>
        {/each}
      </ul>
    {:else if phase === "listEmpty"}
      <p class="empty">未发现已安装应用（/Applications 与 ~/Applications 均为空或不可读）。</p>
    {:else if phase === "listReady"}
      <div class="search-bar">
        <input
          type="search"
          class="search"
          placeholder="按名称或 bundle ID 搜索…"
          bind:value={search}
          aria-label="搜索应用"
        />
      </div>
      {#if zeroMatch}
        <p class="empty">没有匹配「{search}」的应用。</p>
      {:else}
        <ul class="apps">
          {#each filteredApps as app (app.path)}
            <li class="app">
              <button class="app-row" onclick={() => selectApp(app)}>
                <span class="app-name">{app.name}</span>
                {#if app.version}<span class="app-ver">v{app.version}</span>{/if}
                <span class="app-size">{formatBytes(app.size)}</span>
              </button>
            </li>
          {/each}
        </ul>
      {/if}
    {:else if phase === "reviewLoading"}
      <p class="loading" role="status" aria-live="polite">解析残留中…</p>
      <ul class="skeletons" aria-hidden="true">
        {#each [0, 1] as i (i)}
          <li class="skeleton-row"></li>
        {/each}
      </ul>
    {:else if phase === "reviewReady"}
      {#if noBundleNote}
        <p class="note">未能解析残留（应用无 bundle 标识），仅可移除应用本体。</p>
      {:else if noLeftoverNote}
        <p class="note">未发现残留，仅移除应用本体。</p>
      {/if}
      <StreamingList
        items={reviewItems}
        scanning={false}
        onToggle={toggle}
        cliCommand={`maccleaner uninstall ${shellQuote(selectedApp?.name ?? "")}`}
        cliNote="卸载该应用并清理其残留"
      />
      <SkippedNoPermission {skipped} />
    {/if}
  {/snippet}

  {#snippet actions()}
    {#if phase === "listLoading" || phase === "reviewLoading"}
      <div class="scan-actions">
        <span class="prog-text">{phase === "listLoading" ? "扫描中…" : "解析中…"}</span>
      </div>
    {:else if phase === "deleting"}
      <div class="scan-actions">
        <span class="prog-text mono" title={cleaningPath}>
          {cleaningPath || "移入废纸篓中…"}
        </span>
      </div>
    {:else if phase === "done"}
      <div class="btns">
        <button class="primary" onclick={backToList}>返回应用列表</button>
      </div>
    {:else if phase === "reviewReady" || phase === "reviewError"}
      <div class="btns">
        <button onclick={backToList}>返回列表</button>
        {#if phase === "reviewReady"}
          <button
            class="primary delete"
            disabled={selectedItems.length === 0}
            onclick={primaryDelete}
          >
            移入废纸篓 · 释放 {formatBytes(selectedSize)}
          </button>
        {/if}
      </div>
    {:else}
      <!-- listReady / listEmpty / listError -->
      <div class="btns">
        <button onclick={startListScan}>重新扫描应用</button>
      </div>
    {/if}
  {/snippet}
</Shell>

{#if toast}
  {#key toast.seq}
    <!-- toast 刻意**不**接真一键撤销（区别于 clean/purge/orphans）：本体是否回到原址这句结论
         只在回执里呈现（R30），从 toast 撤销会让用户在看不到那句话的情况下撤销掉一个语义单元
         （本体 + 残留）。此处维持「在访达中恢复」开 Finder，真撤销入口在回执上。 -->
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
    onConfirm={(token) => doUninstall(confirmItems?.map((i) => i.path) ?? [], token)}
    onCancel={() => (confirmItems = null)}
  />
{/if}

<style>
  .list-summary {
    display: flex;
    align-items: baseline;
    gap: var(--sp-3);
  }
  .ls-title {
    font-size: 1.1em;
    font-weight: 600;
    color: var(--ink-primary);
  }
  .ls-count {
    color: var(--ink-muted);
    font-variant-numeric: tabular-nums;
  }
  .review-app {
    margin: var(--sp-2) 0 0;
    color: var(--ink-muted);
    font-size: 0.9em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .review-app .ver {
    color: var(--ink-faint);
    font-family: var(--font-mono);
    font-size: 0.85em;
    margin-left: var(--sp-2);
  }
  .search-bar {
    padding: var(--sp-2) 0;
  }
  .search {
    width: 100%;
    padding: var(--sp-2) var(--sp-3);
    border-radius: var(--radius);
    border: 1px solid var(--border-subtle);
    background: var(--surface-base);
    color: var(--ink-primary);
    font-family: var(--font-ui);
    font-size: 0.9em;
  }
  .search:focus {
    outline: none;
    border-color: var(--accent);
  }
  .apps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
    max-height: 320px;
    overflow-y: auto;
  }
  .app-row {
    display: flex;
    align-items: center;
    gap: var(--sp-3);
    width: 100%;
    padding: var(--sp-3);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius);
    background: var(--surface-raised);
    color: var(--ink-primary);
    font-family: var(--font-ui);
    font-size: 0.95em;
    text-align: left;
    cursor: pointer;
  }
  .app-row:hover {
    border-color: var(--ink-muted);
    background: var(--surface-overlay);
  }
  .app-name {
    flex: 1 1 auto;
    font-weight: 600;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .app-ver {
    flex: 0 0 auto;
    color: var(--ink-faint);
    font-family: var(--font-mono);
    font-size: 0.8em;
  }
  .app-size {
    flex: 0 0 auto;
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    color: var(--ink-muted);
  }
  .loading {
    padding: var(--sp-3) 0 0;
    color: var(--ink-muted);
    font-size: 0.9em;
  }
  .skeletons {
    list-style: none;
    margin: var(--sp-2) 0 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }
  .skeleton-row {
    height: 2.6em;
    border-radius: var(--radius);
    background: linear-gradient(
      90deg,
      var(--surface-overlay) 25%,
      var(--border-subtle) 50%,
      var(--surface-overlay) 75%
    );
    background-size: 200% 100%;
    animation: shimmer 1.2s linear infinite;
  }
  @keyframes shimmer {
    to {
      background-position: -200% 0;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .skeleton-row {
      animation: none;
    }
  }
  .note {
    margin: var(--sp-2) 0;
    padding: var(--sp-2) var(--sp-3);
    border: 1px dashed var(--border-subtle);
    border-radius: var(--radius);
    color: var(--ink-muted);
    font-size: 0.85em;
  }
  .empty {
    padding: var(--sp-6) 0;
    text-align: center;
    color: var(--ink-muted);
  }
  .error {
    margin: var(--sp-2) 0 0;
    color: var(--state-danger);
    font-size: 0.85em;
  }
  .scan-actions {
    display: flex;
    align-items: center;
    gap: var(--sp-4);
  }
  .prog-text {
    color: var(--ink-muted);
    font-size: 0.85em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .prog-text.mono {
    flex: 1 1 auto;
    font-family: var(--font-mono);
  }
  .btns {
    display: flex;
    justify-content: flex-end;
    gap: var(--sp-2);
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
    font-variant-numeric: tabular-nums;
  }
</style>
