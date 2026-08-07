<script lang="ts">
  /**
   * 历史列表的一行（U5b / R5–R11 / R8b）。折叠层答「值不值得展开」，展开层答「它到底怎么了」。
   *
   * **每行独立持有探测与撤销状态**（R8b）：N 行 = N 份，不能复用 `CleanReceipt` 的单例形状。
   * 同一行内沿用 Clean 路由已验证的语义——有实际放回才缓存、空报告不缓存允许重试，
   * 且 in-flight 合并使同一行连点只发一次 IPC（R8）。
   *
   * **文案是安全承载的**：「已放回原处」与「废纸篓中已无这些项」在物理上相反，
   * 措辞绝不共用。状态判定在 `history-row-state.ts`（可单测），此处只负责渲染与交互。
   */
  import {
    countRestore,
    failedOutcomes as pickFailed,
    probeRun,
    skipLabel,
    skippedOutcomes as pickSkipped,
    undo,
    type HistorySummary,
    type ProbeSummary,
    type RestoreReport,
  } from "./ipc";
  import { formatBytes } from "./format";
  import { relativeTime } from "./relative-time";
  import { canUndo, hasProbeShortfall, rowState } from "./history-row-state";
  import PathText from "./PathText.svelte";

  let {
    entry,
    now,
    onOpenTrash,
    initialProbe = null,
    inWindow = false,
  }: {
    entry: HistorySummary;
    /** 相对时间的基准时刻（列表的数据快照时刻），由父组件统一传入。 */
    now: number;
    onOpenTrash: () => void;
    /**
     * 父组件批量探测得到的本行结果（可视窗口内的行才有）。
     *
     * 探测**不由本组件发起**：逐行自行探测会让后端把整本账本解析 N 遍（每行一次
     * `history::load`，含两份完整路径清单的反序列化），首屏 12 行即 12 次并发全量解析。
     * 故父组件一次 `probeRuns` 服务整个窗口，本组件只消费结果——展开时才自己发单条重探。
     */
    initialProbe?: ProbeSummary | null;
    /**
     * 本行是否在可视窗口内（父组件会为其批量探测）。
     *
     * 窗口外的行既没有 `initialProbe` 也不该显示成"探测中"——它是**尚未探测**，
     * 展开即探。两者的区别必须说出来，否则那一档会渲染成空白。
     */
    inWindow?: boolean;
  } = $props();

  let expanded = $state(false);
  /** 本行自己重探（展开/撤销后）得到的结果；未重探时用父组件的批量结果。 */
  let reprobed = $state<ProbeSummary | null>(null);
  const probe = $derived(reprobed ?? initialProbe);
  let probeError = $state<string | null>(null);
  let probing = $state(false);
  /**
   * 探测代次。**刻意不是 `$state`**：它只用于识别过期响应，不参与任何渲染，
   * 做成响应式只会让读它的 `$derived`/`$effect` 无谓重算。
   *
   * 存在的理由是「最后发出的探测必须赢」。曾经用 `if (probing) return` 挡并发，
   * 结果撤销后的重探被在途的旧探测挡掉、旧探测随后写回，把已撤销的行重新显示成
   * 「可放回 N 项」——探测结论覆盖了物理事实（跨模型评审发现）。代次让新探测取代旧探测，
   * 而不是被旧探测挡住。
   */
  let probeGen = 0;
  let undoing = $state(false);
  let undoResult = $state<RestoreReport | null>(null);
  /** 撤销返回了空报告（run_id 未命中 / 无落点）：不是成功也不是失败，可重试。 */
  let undoEmpty = $state(false);
  let undoError = $state<string | null>(null);
  /** 撤销时探测所承诺的可放回数，用于事后对账（R7/AE12）。 */
  let promisedAtUndo = $state(0);

  // 变量名不能叫 state：会遮蔽 $state rune，导致同文件后续所有 $state 调用类型失效。
  // 窗口内但结果还没到 = 父组件的批量探测在途，与"窗口外尚未探测"是两回事。
  const awaitingWindowProbe = $derived(
    inWindow && probe === null && probeError === null && entry.restorable_total > 0,
  );
  const status = $derived(rowState(entry, probe, probeError, probing || awaitingWindowProbe));
  const undoable = $derived(canUndo(status));
  /** 探测承诺的可放回项数（非 restorable 档为 0）。撤销按钮文案与撤销前快照共用。 */
  const restorableCount = $derived(status.kind === "restorable" ? status.count : 0);
  const counts = $derived(undoResult ? countRestore(undoResult) : null);
  const skipped = $derived(undoResult ? pickSkipped(undoResult) : []);
  const failed = $derived(undoResult ? pickFailed(undoResult) : []);
  /** 实际放回少于探测承诺：探测之后废纸篓发生了变化，须显式说明而非只显示「放回 0 项」。 */
  const shortfall = $derived(
    counts !== null && hasProbeShortfall(promisedAtUndo, counts.restored),
  );

  /**
   * 探测本行。`force` 用于展开与撤销后重探（探测结果已过期）。
   * 无落点映射的行**不发探测**——那是无需碰文件系统即可断言的事实。
   *
   * **强制重探不被在途探测挡住**，而是让新的一代取代旧的：撤销后必须重探，若被旧探测挡掉、
   * 旧探测再写回，界面就会用撤销**之前**的结论描述撤销**之后**的世界。非强制探测（幂等补探）
   * 仍在有结果时直接返回。
   */
  async function runProbe(force = false) {
    if (entry.restorable_total === 0) return;
    if (probe !== null && !force) return;
    if (probing && !force) return;
    probeGen += 1;
    const gen = probeGen;
    probing = true;
    probeError = null;
    try {
      const result = await probeRun(entry.run_id);
      // 更晚的探测已经发出：这份结果已是旧世界的快照，丢弃。
      if (gen !== probeGen) return;
      reprobed = result;
    } catch (e) {
      if (gen !== probeGen) return;
      probeError = String(e);
    } finally {
      // 只有最后一代才能落下 in-flight 标志，否则旧代的 finally 会把仍在飞的新探测标成已结束。
      if (gen === probeGen) probing = false;
    }
  }

  function toggle() {
    expanded = !expanded;
    // 展开即强制重探：折叠期间废纸篓可能已变化，展开层要答「它此刻到底怎么了」。
    if (expanded) void runProbe(true);
  }

  /**
   * 撤销本行。至多发一次 IPC：`undoing` 挡住 in-flight 期间的重复点击，
   * `undoResult` 缓存**有实际放回**的结果——已放回的文件绝不二次 restore（R8）。
   *
   * **空报告单独建档**（`undoEmpty`）：后端对 run_id 未命中 / 无落点按契约回空报告
   * （`crates/gui/src/commands/undo.rs`），此时既没放回什么、也不是失败。曾经把它写进
   * `undoResult`，于是 `counts.restored === 0` 被渲染成「已放回 0 项」、撤销入口也一并消失，
   * 用户既看不懂也没法重试或转去 Finder（跨模型评审发现）。本行来自某一时刻的快照，
   * 而账本可能已被更晚的清理改写——这条路径是真会走到的。
   */
  async function runUndo() {
    if (undoing || !undoable) return;
    if (undoResult !== null && undoResult.outcomes.length > 0) return;
    undoing = true;
    undoError = null;
    undoEmpty = false;
    promisedAtUndo = restorableCount;
    try {
      const report = await undo(entry.run_id);
      if (report.outcomes.length === 0) {
        // 不缓存、不冒充结果：保留撤销入口允许重试，并给 Finder 降级路径。
        undoEmpty = true;
      } else {
        undoResult = report;
      }
      // 撤销后探测结果必然过期：重探使本行状态回到物理事实（也是落差提示的数据来源）。
      await runProbe(true);
    } catch (e) {
      undoError = String(e);
    } finally {
      undoing = false;
    }
  }

  function categoryLine(): string {
    return entry.categories.map((c) => `${c.name} ${formatBytes(c.size)}`).join(" · ");
  }

  /**
   * 本组件**不发起**首屏探测（历史原因值得记下）：曾经这里有个 `$effect` 自动探测，
   * 它读了 `runProbe` 自己会写的状态而构成自触发环，实测一行被探测 5 次；改成一次性闸门后
   * 环没了，但每行仍各发一次 IPC、后端各解析一遍整本账本。现在探测上提到父组件批量进行，
   * 这两个问题一并消失——组件内只保留展开与撤销后的单条重探。
   */
</script>

<li class="row" class:expanded>
  <button class="row-head" onclick={toggle} aria-expanded={expanded}>
    <span class="chev" aria-hidden="true">{expanded ? "▾" : "▸"}</span>
    <span class="age">{relativeTime(entry.timestamp, now)}</span>
    <span class="cmd">{entry.command}</span>
    <span class="freed-cell">{formatBytes(entry.freed)}</span>
    <span class="count">{entry.count} 项</span>
    <span class="status">
      {#if status.kind === "no-mapping"}
        <span class="muted">无落点记录</span>
      {:else if status.kind === "restorable"}
        <span class="ok">可放回 {status.count} 项</span>
      {:else if status.kind === "already-restored"}
        <span class="muted">已放回原处</span>
      {:else if status.kind === "target-occupied"}
        <span class="warn">原位置已被占用</span>
      {:else if status.kind === "gone"}
        <span class="muted">已无法自动放回</span>
      {:else if status.kind === "probe-error"}
        <span class="error-text">探测失败</span>
      {:else if status.kind === "probing"}
        <span class="muted">探测中…</span>
      {:else}
        <!-- unknown：超出可视行自动探测范围，尚未探测。必须说出来——原本这一档从
             {#if} 链尾漏出去，第 13 行起的状态格全是空白（评审发现）。 -->
        <span class="muted">展开可查看能否放回</span>
      {/if}
    </span>
  </button>

  {#if entry.categories.length > 0}
    <p class="cats">{categoryLine()}</p>
  {/if}

  {#if status.kind === "no-mapping"}
    <!-- R6/AE4：只陈述可证实的事实。**不承诺**到废纸篓即可放回——`--permanent` 删除
         同样写账本且 restorable 为空，与「Trash 但落点未捕获」在账本上不可区分。 -->
    <p class="note">
      本次清理无确定性落点记录，无法自动放回。<button class="link" onclick={onOpenTrash}>
        可到废纸篓查看是否还在
      </button>
    </p>
  {/if}

  {#if expanded}
    <div class="detail">
      {#if status.kind === "probing" && probe === null}
        <p class="muted" role="status" aria-live="polite">正在探测这些项此刻是否还能放回…</p>
      {:else if status.kind === "probe-error"}
        <p class="error-text" role="alert">
          探测失败：{status.message}
          <button class="link" onclick={() => void runProbe(true)}>重试</button>
        </p>
        {#if probe !== null && probe.failure_sample.length > 0}
          <!-- 逐项失败要给得出原因，否则「N 项探测失败」是个无法诊断的死结。
               后端已把样例按 FAILURE_SAMPLE_LIMIT 截断并给出 sample_truncated——
               那个标志存在的唯一理由就是在此显式披露，不披露就等于静默截断。 -->
          <section class="failures">
            <p class="sec-head">
              失败原因{probe.sample_truncated
                ? `（共 ${probe.failed} 项，仅列出前 ${probe.failure_sample.length} 项）`
                : ""}：
            </p>
            <ul>
              {#each probe.failure_sample as f (f.original)}
                <li>
                  <PathText path={f.original} />
                  <span class="fail-reason">{f.reason}</span>
                </li>
              {/each}
            </ul>
          </section>
        {/if}
      {:else if status.kind === "already-restored"}
        <!-- R10/AE3：inode 身份比对证明的事实，不是推断。不出现「可撤销」。 -->
        <p class="note">这次清理的 {status.count} 项已放回原处，无需再撤销。</p>
      {:else if status.kind === "gone"}
        <!-- AE10：缓存重建也落这一档。**不得**出现任何「已放回」表述。 -->
        <p class="note">
          这些项已不在废纸篓，无法自动放回（可能已被清空废纸篓）。
        </p>
      {:else if status.kind === "target-occupied"}
        <!-- 落点仍在废纸篓（inode 校验已过），只是原址被同名项占住故不覆盖。
             这与上面那句「已不在废纸篓」物理相反，故必须自己一档、自己一套文案：
             用户的数据其实还能手动取回，说成「没了」会让他放弃它。 -->
        <p class="warn">
          这次清理的 {status.count} 项仍在废纸篓，但原位置已存在同名项，
          故不会自动覆盖。<button class="link" onclick={onOpenTrash}>
            可到废纸篓手动取回
          </button>
        </p>
      {/if}

      {#if probe !== null && probe.overlapping_later_runs.length > 0}
        <!-- R8c/AE11：同址跨 run 陷阱。撤销较早那次会占住原址，使更晚那次再也无法自动
             放回（restore 绝不覆盖）。必须在点下去之前说清后果。 -->
        <p class="warn">
          {#each probe.overlapping_later_runs as later (later.run_id)}
            其中 {later.overlapping_count} 项在更晚的清理（{relativeTime(later.timestamp, now)}）中被再次删除：撤销本次会拿回较旧的版本，并使更晚那次无法自动放回。
          {/each}
        </p>
      {/if}

      {#if undoable && undoResult === null}
        <p class="actions">
          <button class="link undo" onclick={() => void runUndo()} disabled={undoing}>
            {undoing ? "撤销中…" : `撤销这次清理（放回 ${restorableCount} 项）`}
          </button>
        </p>
      {/if}

      <!-- 撤销结果就地播报（屏幕阅读器可闻，同 CleanReceipt 先例）。 -->
      <div class="undo-result" role="status" aria-live="polite">
        {#if undoError !== null}
          <p class="error-text" role="alert">撤销失败：{undoError}</p>
        {:else if undoEmpty}
          <!-- 空报告：账本里已没有这条 run 的落点映射（本行来自更早的快照，账本已被改写）。
               不冒充「已放回 0 项」，也不吞掉撤销入口——上面的按钮仍在，可重试。 -->
          <p class="warn">
            账本中已找不到这次清理的落点记录（列表可能已过期，可刷新后重试）。<button
              class="link"
              onclick={onOpenTrash}
            >
              可到废纸篓查看是否还在
            </button>
          </p>
        {:else if counts !== null}
          <p class="line">
            已放回 <strong class="ok">{counts.restored}</strong> 项
            {#if counts.skipped > 0 || counts.failed > 0}
              <span class="muted">· 跳过 {counts.skipped} · 失败 {counts.failed}</span>
            {/if}
            {#if counts.unknown > 0}
              <span class="muted">· {counts.unknown} 项状态无法识别</span>
            {/if}
          </p>
          {#if shortfall}
            <!-- R7/AE12：探测是对探测时刻的判断，不是对撤销时刻的承诺。 -->
            <p class="warn">
              探测时可放回 {promisedAtUndo} 项，实际放回 {counts.restored} 项——探测之后废纸篓发生了变化，已重新探测。
            </p>
          {/if}
          {#if skipped.length > 0}
            <section class="skips">
              <p class="sec-head">以下项已跳过（原文件未受影响）：</p>
              <ul>
                {#each skipped as o (o.original)}
                  <li>
                    <PathText path={o.original} />
                    <!-- 必须逐项显示原因：skippedOutcomes 把「已放回原处」与
                         「废纸篓中已无此项」并成一档，只列路径这两者就长得一样，
                         而它们物理上相反——正是本轮全部工作要分开的那两句话。 -->
                    <span class="sec-reason">{skipLabel(o.status)}</span>
                  </li>
                {/each}
              </ul>
            </section>
          {/if}
          {#if failed.length > 0}
            <section class="failures">
              <p class="sec-head">{failed.length} 项放回失败：</p>
              <ul>
                {#each failed as o (o.original)}
                  <li>
                    <PathText path={o.original} />
                    {#if o.error}<span class="fail-reason">{o.error}</span>{/if}
                  </li>
                {/each}
              </ul>
            </section>
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</li>

<style>
  .row {
    padding: var(--sp-2) var(--sp-3);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius);
    background: var(--surface-raised);
  }
  .row.expanded {
    border-color: var(--accent);
  }
  .row-head {
    display: grid;
    grid-template-columns: 1.2em 6em 5em 1fr auto auto;
    gap: var(--sp-3);
    align-items: baseline;
    width: 100%;
    background: none;
    border: none;
    padding: 0;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .chev {
    color: var(--ink-muted);
  }
  .age,
  .count {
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
  .status {
    font-size: 0.85em;
  }
  .ok {
    color: var(--accent);
  }
  .muted {
    color: var(--ink-muted);
  }
  /* 提示类信息（同址跨 run 后果、探测—撤销落差）用警示色，与 .muted 的普通说明区分开——
     两者同色时用户分不出"需要注意"与"顺带一提"。 */
  .warn {
    color: var(--state-warning);
  }
  /* 真错误（探测失败、撤销失败）用 danger，与上面的advisory 分开——全仓其它路由
     的 role="alert" 都是这个语义色。 */
  .error-text {
    color: var(--state-danger);
  }
  .sec-reason {
    color: var(--ink-muted);
    margin-left: var(--sp-2);
  }
  .cats,
  .note {
    margin: var(--sp-1) 0 0;
    color: var(--ink-muted);
    font-size: 0.8em;
  }
  .detail {
    margin-top: var(--sp-2);
    padding-top: var(--sp-2);
    border-top: 1px solid var(--border-subtle);
    font-size: 0.85em;
  }
  .detail p {
    margin: var(--sp-1) 0;
  }
  .actions {
    margin-top: var(--sp-2);
  }
  .link {
    font-family: var(--font-ui);
    background: none;
    border: none;
    color: var(--accent);
    cursor: pointer;
    padding: 0;
    font-size: inherit;
  }
  .link:disabled {
    color: var(--ink-muted);
    cursor: default;
  }
  .sec-head {
    color: var(--ink-muted);
  }
  .skips ul,
  .failures ul {
    list-style: none;
    margin: 0;
    padding: 0 0 0 var(--sp-2);
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .fail-reason {
    color: var(--state-danger);
    margin-left: var(--sp-2);
  }
</style>
