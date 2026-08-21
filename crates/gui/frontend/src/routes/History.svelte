<script lang="ts">
  /**
   * 「历史」路由：读清理账本回看历次 clean/purge/orphans，并对任意一条仍可放回的记录撤销。
   *
   * 三条诚实约束贯穿全文：
   * - **首屏不阻塞于探测**（KTD3）。列表先渲染账本静态事实（时间/类型/释放量/项数/分类），
   *   外加 `restorable_total === 0` 这一无需碰文件系统即可断言的判断；探测在绘制之后
   *   对可视行异步并发进行（带并发上限），展开某行可强制重探。
   * - **覆盖范围要声明**。覆盖补齐轮之后**没有命令维度的缺口**了：三面的 clean、purge、
   *   卸载残留清理、孤儿清理，以及终端界面与桌面端分析器里的删除，全都写账本（五类，
   *   权威集合是后端的 `HistoryCommand::ALL`）。但**记录不等于能放回**，三类落点结果要
   *   各自说准：捕获到落点→可自动放回；落点未能捕获→仍在废纸篓、需手动放回；永久删除
   *   →不可恢复。把后两类并档说成「都只能在废纸篓里手动处理」是一句谎（永久删除的项
   *   根本不在废纸篓），列表头与空状态各自明说且给同一份矩阵。
   * - **不静默截断/不静默吞行**（R12/R4）。超上限显式告知总数，坏行显式告知条数。
   *
   * **跨界面一致性靠观测物理事实，不靠同步前端状态**（KTD4）：在 Clean 回执撤销后切到这里，
   * 本行的探测会验出原址 inode 与账本记录一致而报「已放回原处」，故无需应用级 store。
   * 能观测的就别缓存——缓存会带来失效时机与跨会话两个新问题，而物理事实本来就跨界面一致。
   */
  import { onMount } from "svelte";
  import {
    listHistory,
    openTrash,
    probeRuns,
    type HistoryListing,
    type ProbeSummary,
  } from "../lib/ipc";
  import { formatBytes } from "../lib/format";
  import { relativeTime } from "../lib/relative-time";
  import { withViewTransition } from "../lib/transition";
  import Shell from "../lib/Shell.svelte";
  import HistoryRow from "../lib/HistoryRow.svelte";
  import type { Command } from "../lib/palette";
  import { registerRouteCommands } from "../lib/palette-registry.svelte";

  /** 展示上限。真实账本规模无法在本机测得，故取保守值并**显式披露**截断（A6）。 */
  const LIMIT = 100;

  /**
   * 绘制后自动探测的行数上限（KTD3 的成本上限）。
   *
   * 探测成本 = 每个 `restorable` 项 1–2 次 `symlink_metadata`。让它与**用户实际在看的条数**
   * 成正比、而非与账本长度成正比：故只对最前面这些行自动探测，其余靠展开按需触发。
   * 取 12 是因为 960×680 默认窗口（`crates/gui/tauri.conf.json`）一屏放不下更多行。
   */
  const AUTO_PROBE_ROWS = 12;

  // 单阶段相位机（同 Orphans 的形状）：本轮无删除相位——只读列表。
  type Phase = "loading" | "ready" | "empty" | "error";

  let phase = $state<Phase>("loading");
  let listing = $state<HistoryListing | null>(null);
  let error = $state<string | null>(null);
  /** 本次数据的取回时刻（Unix 秒）。相对时间以它为基准，使「快照」语义诚实（R3）。 */
  let loadedAt = $state(0);

  const entries = $derived(listing?.entries ?? []);
  /**
   * 可视行的探测结果，按 `run_id` 索引。
   *
   * **一次 IPC 服务整个窗口**：逐行各发一次 `probe_run` 会让后端把整本账本解析 N 遍
   * （每次都反序列化每条记录的两份完整路径清单），首屏 12 行即 12 次全量解析且并发跑，
   * 峰值内存是账本体积的 12 倍——「打开历史面恒定廉价」这个目标会从**体积**一侧被架空
   * （探测没进列表期那一条是守住的，但账本被解析了 13 遍）。展开某行仍走单条 `probeRun` 重探。
   */
  let windowProbes = $state<Record<string, ProbeSummary>>({});
  /**
   * 快照代次。**刻意不是 `$state`**：只用于识别过期的批量探测响应，不参与渲染。
   *
   * 刷新会换掉整份快照，但上一份的 `probeRuns` 可能还在飞。它晚于新列表返回时若照样写入
   * `windowProbes`，同一个 `run_id` 就会拿到**旧时刻**的可放回结论，界面于是用过期事实
   * 为当前快照提供撤销判断（跨模型评审发现）。
   */
  let loadGen = 0;
  const truncated = $derived(
    listing !== null && listing.total_matched > listing.entries.length,
  );
  /** 列表合计：各行释放量之和。与账本条目的算术关系自洽（R12）。 */
  const totalFreed = $derived(entries.reduce((s, e) => s + e.freed, 0));
  const totalItems = $derived(entries.reduce((s, e) => s + e.count, 0));

  function setPhase(p: Phase) {
    withViewTransition(() => {
      phase = p;
    });
  }

  /**
   * 拉取账本。只在明确时机调用（`onMount` + 显式刷新），**不轮询**（R3）——
   * 切走再切回天然覆盖「重新进入」，因为 tab 是互斥 `{#if}` 链、切换即销毁重建路由组件。
   */
  async function load() {
    error = null;
    setPhase("loading");
    loadGen += 1;
    const gen = loadGen;
    try {
      const result = await listHistory(LIMIT);
      // 更晚的加载已经发出：这份列表已是旧世界的快照，丢弃（否则旧列表会盖掉新列表）。
      if (gen !== loadGen) return;
      listing = result;
      loadedAt = Date.now() / 1000;
      windowProbes = {};
      setPhase(result.entries.length === 0 ? "empty" : "ready");
      // 首屏渲染已完成（相位已切 ready），探测在其后异步补上——不阻塞首屏（KTD3）。
      void probeVisibleWindow(result.entries.slice(0, AUTO_PROBE_ROWS), gen);
    } catch (e) {
      if (gen !== loadGen) return;
      error = String(e);
      setPhase("error");
    }
  }

  /**
   * 批量探测可视窗口。失败**静默降级**为"未探测"：展开该行会单独重探并如实报错，
   * 故此处不把一次批量失败升级成整屏错误横幅（列表本身的账本事实仍然成立）。
   *
   * `gen` 是发起时的快照代次：只有仍属于当前快照的结果才提交，避免旧快照的探测结论
   * 落到新列表上。
   */
  async function probeVisibleWindow(rows: HistoryListing["entries"], gen: number) {
    const ids = rows.filter((e) => e.restorable_total > 0).map((e) => e.run_id);
    if (ids.length === 0) return;
    try {
      const results = await probeRuns(ids);
      if (gen !== loadGen) return;
      const next: Record<string, ProbeSummary> = {};
      for (const r of results) next[r.run_id] = r.summary;
      windowProbes = next;
    } catch (e) {
      console.warn("批量探测失败，各行可展开后单独重探：", e);
    }
  }

  function onOpenTrash() {
    void openTrash();
  }

  const paletteCommands = $derived<Command[]>([
    { id: "history.refresh", title: "刷新清理历史", keywords: ["refresh", "reload", "shuaxin", "history"], run: () => void load() },
  ]);
  registerRouteCommands(() => paletteCommands);

  onMount(() => {
    void load();
  });
</script>

<Shell>
  {#snippet summary()}
    <div class="head">
      <p class="line">
        {#if phase === "ready"}
          共 <strong class="freed">{formatBytes(totalFreed)}</strong>
          <span class="muted">
            · {totalItems} 项 · {entries.length} 次清理{truncated
              ? `（账本共 ${listing?.total_matched} 次，仅显示最新 ${entries.length} 次）`
              : ""}
          </span>
        {:else if phase === "loading"}
          <span class="muted">正在读取清理账本…</span>
        {/if}
      </p>
      <button class="link refresh" onclick={() => void load()} disabled={phase === "loading"}>
        {phase === "loading" ? "读取中…" : "刷新"}
      </button>
    </div>
    <!--
      覆盖范围声明。覆盖补齐轮之后五类命令全都记账，故这里不再列举缺口，而是陈述两件
      可证实的事：记录了哪五类，以及**记录不等于能放回**。
      后半句的三类要各自说准：捕获到废纸篓落点→可自动放回；落点未能捕获（后端在差集歧义时
      诚实返回 None）→东西仍在废纸篓、需手动放回；永久删除（--permanent）→不可恢复。
      把后两类并档写成「都只能在废纸篓里手动处理」是一句谎——永久删除的项根本不在废纸篓，
      这个错误第一版就犯了，被「界面任何位置不暗示永久删除可撤销」那条 e2e 断言抓住。
      类型名与后端 `HistoryCommand` 的 label 逐字一致（`entry.command` 原样渲染），故这段文案
      与列表不可能互相证伪——把某一类漏在声明外就等于让列表自己拆列表头的台（ad61804 的教训）。
      空状态（下方 empty 分支）必须给出**同一份**矩阵，否则同一页自相矛盾。
    -->
    <p class="scope">
      账本记录五类清理：clean、purge、uninstall、orphans、analyze。记录不等于能放回——捕获到废纸篓落点的项可自动放回，落点未能捕获的项仍在废纸篓、需手动放回，永久删除的项不可恢复。
    </p>
    {#if phase !== "loading"}
      <p class="meta">
        数据取自 {loadedAt > 0 ? relativeTime(loadedAt) : ""}的快照
        <span class="ledger">{listing?.ledger_path ?? ""}</span>
      </p>
    {/if}
    {#if listing && listing.skipped_lines > 0}
      <!--
        不静默吞行。措辞必须容纳「可能来自更新版本」这一可能：混装旧命令行与新桌面端时，
        跳过的行往往是**完好的**新类型记录，把它一口断定为损坏是误诊；而用户被这条噪声
        训练成忽略它之后，真损坏就没有信号了。
      -->
      <p class="warn" role="status">
        账本中有 {listing.skipped_lines} 行无法解析，已跳过（可能来自更新版本写入的记录，也可能是文件损坏；其余记录照常显示）。
      </p>
    {/if}
    {#if phase === "error"}
      <p class="error" role="alert">读取清理账本失败：{error ?? "未知错误"}</p>
    {/if}
  {/snippet}

  {#snippet list()}
    {#if phase === "loading"}
      <ul class="skeletons" aria-hidden="true">
        {#each [0, 1, 2] as i (i)}
          <li class="skeleton-row"></li>
        {/each}
      </ul>
    {:else if phase === "empty"}
      <div class="empty">
        <p>暂无清理记录。</p>
        <!--
          空态给出与列表头**同一份**矩阵，再加上主声明装不下的三件事：卸载的按面语义差异、
          analyze 类型的来源不是同名子命令、以及账本记什么且可整份删除。ad61804 那次的
          教训正是页头与空态各说一半。
        -->
        <p class="muted">
          账本记录五类清理：clean、purge、uninstall、orphans、analyze。记录不等于能放回——捕获到废纸篓落点的项可自动放回，落点未能捕获的项仍在废纸篓、需手动放回，永久删除的项不可恢复。
        </p>
        <p class="muted">
          卸载在命令行与桌面端含应用本体与残留，在终端界面只含本体；analyze 来自终端界面与桌面端分析器里的删除手势，maccleaner analyze 子命令本身从不删除。账本记录被删路径，可整份删除该文件。放回不通知其他界面，它们的列表在下次扫描前可能与磁盘不一致。
        </p>
      </div>
    {:else if phase === "ready"}
      <ul class="rows">
        {#each entries as entry, i (entry.run_id)}
          <HistoryRow
            {entry}
            now={loadedAt}
            {onOpenTrash}
            initialProbe={windowProbes[entry.run_id] ?? null}
            inWindow={i < AUTO_PROBE_ROWS}
          />
        {/each}
      </ul>
    {/if}
  {/snippet}

  {#snippet actions()}
    {#if phase === "ready" || phase === "empty"}
      <p class="cli-hint">
        命令行等价：<code>maccleaner history</code>
      </p>
    {/if}
  {/snippet}
</Shell>

<style>
  .head {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--sp-3);
  }
  .line {
    margin: 0;
  }
  .freed {
    color: var(--accent);
    font-family: var(--font-mono);
  }
  .muted {
    color: var(--ink-muted);
    font-size: 0.9em;
  }
  .scope,
  .meta {
    margin: var(--sp-1) 0 0;
    color: var(--ink-muted);
    font-size: 0.8em;
  }
  .ledger {
    font-family: var(--font-mono);
    margin-left: var(--sp-2);
    word-break: break-all;
  }
  /* 坏行提示用警示色：它是"账本里有东西读不出来"，不是普通说明。 */
  .warn {
    margin: var(--sp-2) 0 0;
    color: var(--state-warning);
    font-size: 0.85em;
  }
  .error {
    margin: var(--sp-2) 0 0;
    color: var(--state-danger);
  }
  .link {
    font-family: var(--font-ui);
    background: none;
    border: none;
    color: var(--accent);
    cursor: pointer;
    padding: 0;
    font-size: 0.9em;
  }
  .link:disabled {
    color: var(--ink-muted);
    cursor: default;
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }
  .empty {
    margin: auto;
    text-align: center;
    color: var(--ink-primary);
  }
  .empty p {
    margin: var(--sp-1) 0;
  }
  .skeletons {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--sp-2);
  }
  .skeleton-row {
    height: 3.2em;
    border-radius: var(--radius);
    background: var(--surface-raised);
  }
  .cli-hint {
    margin: 0;
    color: var(--ink-muted);
    font-size: 0.8em;
  }
  code {
    font-family: var(--font-mono);
  }
</style>
