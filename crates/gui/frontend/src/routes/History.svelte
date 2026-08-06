<script lang="ts">
  /**
   * 「历史」路由：读清理账本回看历次 clean/purge/orphans。
   *
   * **本轮只做只读列表**（U5）；展开探测与逐行撤销在 U5b 叠加。故此刻不出现任何撤销入口——
   * 这个中间态本身要能独立验收。
   *
   * 三条诚实约束贯穿全文：
   * - **首屏不阻塞于探测**（KTD3）。列表只渲染账本静态事实（时间/类型/释放量/项数/分类），
   *   外加 `restorable_total === 0` 这一无需碰文件系统即可断言的判断。
   * - **覆盖范围要声明**（R2）。账本只记命令行与桌面端的清理，TUI 的删除一条都不写
   *   （`crates/tui/src/delete.rs` 丢弃 CleanReport）。对以 TUI 为主的用户，
   *   「清理后会在此累计」是一句会被证伪的承诺，故明说范围。
   * - **不静默截断/不静默吞行**（R12/R4）。超上限显式告知总数，坏行显式告知条数。
   */
  import { onMount } from "svelte";
  import { listHistory, type HistoryListing, type HistorySummary } from "../lib/ipc";
  import { formatBytes } from "../lib/format";
  import { relativeTime } from "../lib/relative-time";
  import { withViewTransition } from "../lib/transition";
  import Shell from "../lib/Shell.svelte";
  import type { Command } from "../lib/palette";
  import { registerRouteCommands } from "../lib/palette-registry.svelte";

  /** 展示上限。真实账本规模无法在本机测得，故取保守值并**显式披露**截断（A6）。 */
  const LIMIT = 100;

  // 单阶段相位机（同 Orphans 的形状）：本轮无删除相位——只读列表。
  type Phase = "loading" | "ready" | "empty" | "error";

  let phase = $state<Phase>("loading");
  let listing = $state<HistoryListing | null>(null);
  let error = $state<string | null>(null);
  /** 本次数据的取回时刻（Unix 秒）。相对时间以它为基准，使「快照」语义诚实（R3）。 */
  let loadedAt = $state(0);

  const entries = $derived(listing?.entries ?? []);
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
    try {
      const result = await listHistory(LIMIT);
      listing = result;
      loadedAt = Date.now() / 1000;
      setPhase(result.entries.length === 0 ? "empty" : "ready");
    } catch (e) {
      error = String(e);
      setPhase("error");
    }
  }

  /** 某行的分类构成文案（「系统缓存 1.2 MB · 日志 300 KB」）。 */
  function categoryLine(entry: HistorySummary): string {
    return entry.categories
      .map((c) => `${c.name} ${formatBytes(c.size)}`)
      .join(" · ");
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
    <!-- 覆盖范围声明（R2/AE13）：TUI 的删除不写账本，故不能笼统说「清理后都会在此累计」。 -->
    <p class="scope">
      此处只记录命令行与桌面端的清理；在终端界面（TUI）里的删除不写入账本，不会出现在这里。
    </p>
    {#if phase !== "loading"}
      <p class="meta">
        数据取自 {loadedAt > 0 ? relativeTime(loadedAt, Date.now() / 1000) : ""}的快照
        <span class="ledger">{listing?.ledger_path ?? ""}</span>
      </p>
    {/if}
    {#if listing && listing.skipped_lines > 0}
      <!-- 不静默吞行（R4）。 -->
      <p class="warn" role="status">
        账本中有 {listing.skipped_lines} 行无法解析，已跳过（其余记录照常显示）。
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
        <p class="muted">
          运行清理或开发清理后，回收记录会在此累计——命令行与桌面端的清理都会记录。
        </p>
      </div>
    {:else if phase === "ready"}
      <ul class="rows">
        {#each entries as entry (entry.run_id)}
          <li class="row">
            <div class="row-main">
              <span class="age">{relativeTime(entry.timestamp, loadedAt)}</span>
              <span class="cmd">{entry.command}</span>
              <span class="freed-cell">{formatBytes(entry.freed)}</span>
              <span class="count">{entry.count} 项</span>
            </div>
            {#if entry.categories.length > 0}
              <p class="cats">{categoryLine(entry)}</p>
            {/if}
            {#if entry.restorable_total === 0}
              <!-- 无需探测即可断言的事实（R6）：没有落点映射就一定无法自动放回。
                   措辞**不承诺**废纸篓里还在——`--permanent` 删除同样写账本且 restorable 为空，
                   与「Trash 但落点未捕获」在账本上不可区分。 -->
              <p class="no-restore">本次清理无确定性落点记录，无法自动放回。</p>
            {/if}
          </li>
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
  .warn {
    margin: var(--sp-2) 0 0;
    color: var(--ink-muted);
    font-size: 0.85em;
  }
  .error {
    margin: var(--sp-2) 0 0;
    color: var(--danger);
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
  .row {
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius);
    background: var(--surface-raised);
  }
  .row-main {
    display: grid;
    grid-template-columns: 6em 5em 1fr auto;
    gap: var(--sp-3);
    align-items: baseline;
  }
  .age {
    color: var(--ink-muted);
    font-size: 0.9em;
  }
  .cmd {
    font-family: var(--font-mono);
    font-size: 0.85em;
    color: var(--accent);
  }
  .freed-cell {
    font-family: var(--font-mono);
  }
  .count {
    color: var(--ink-muted);
    font-size: 0.9em;
  }
  .cats,
  .no-restore {
    margin: var(--sp-1) 0 0;
    color: var(--ink-muted);
    font-size: 0.8em;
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
