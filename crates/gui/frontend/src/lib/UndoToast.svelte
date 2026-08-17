<script lang="ts">
  /**
   * 撤销 toast（U5 / R11 R13 / KTD4；GUI 一键 undo 增强）。
   *
   * 文案诚实为「已移到废纸篓」。**恢复行为按路由注入**（KTD5）：
   * - clean/purge 传 `onUndo` → 「撤销」做真一键确定性放回；成功后自动 dismiss（避免「已移到
   *   废纸篓」与已撤销事实矛盾），无落点/报错则退回 `onRestore`（开 Finder）。
   * - uninstall/analyze 不传 `onUndo` → 「在访达中恢复」维持开 Finder 原生「放回原处」，行为不变。
   * 单实例由父组件的 toast.ts 状态保证。
   *
   * `note` 是可选的第二行**事实陈述**（U7 / R13 R21）：分析器删除用它指向历史页，并按本批
   * 落点映射的实际结果限定措辞。它刻意只是文本、不带任何动作——分析器这条路径不提供就地
   * 撤销（理由见 `analyzer-delete-notice.ts`：那是一道缓存一致性闸门，不是 UI 取舍）。
   * 其余路由不传，视觉与行为均不变。
   */
  import { fly } from "svelte/transition";
  import { formatBytes } from "./format";
  import type { RestoreReport } from "./ipc";

  let {
    count,
    freed,
    onRestore,
    onDismiss,
    onUndo = null,
    note = null,
  }: {
    count: number;
    freed: number;
    onRestore: () => void;
    onDismiss: () => void;
    /** 真一键撤销；为 null 时「在访达中恢复」维持开 Finder 的既有行为。 */
    onUndo?: (() => Promise<RestoreReport>) | null;
    /** 可选的第二行事实陈述（不带动作）；为 null 时不渲染这一行。 */
    note?: string | null;
  } = $props();

  let undoing = $state(false);

  async function handleUndo() {
    if (!onUndo) {
      onRestore();
      return;
    }
    if (undoing) return;
    undoing = true;
    try {
      const result = await onUndo();
      if (result.outcomes.length === 0) {
        // 无可确定性放回 → 退回 Finder 手动路径（不假装成功）。
        onRestore();
      } else {
        // 撤销已执行——收起 toast，结果详情由回执区呈现。
        onDismiss();
      }
    } catch {
      onRestore();
    } finally {
      undoing = false;
    }
  }
</script>

<div
  class="toast"
  class:with-note={note !== null}
  role="status"
  transition:fly={{ y: 16, duration: 200 }}
>
  <div class="body">
    <span class="msg">
      已移到废纸篓 · 释放 <strong>{formatBytes(freed)}</strong>（{count} 项）
    </span>
    {#if note !== null}
      <p class="note" data-testid="delete-notice">{note}</p>
    {/if}
  </div>
  <button class="restore" onclick={handleUndo} disabled={undoing}>
    {undoing ? "撤销中…" : onUndo ? "撤销清理" : "在访达中恢复"}
  </button>
  <button class="dismiss" aria-label="关闭" onclick={onDismiss}>
    <svg viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
      <path d="M3 3 L9 9 M9 3 L3 9" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
    </svg>
  </button>
</div>

<style>
  .toast {
    position: fixed;
    left: 50%;
    bottom: var(--sp-6);
    transform: translateX(-50%);
    z-index: 90;
    display: flex;
    align-items: center;
    gap: var(--sp-4);
    max-width: min(560px, calc(100vw - var(--sp-8)));
    padding: var(--sp-3) var(--sp-4);
    background: var(--surface-overlay);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius);
    box-shadow: var(--elevation-2);
  }
  /* 带 note 时正文变两行，按钮改为顶对齐——垂直居中会让「在访达中恢复」浮在两行之间，
     读起来像是只作用于第二行。同时放宽最大宽度，避免事实提示被挤成四五行。 */
  .toast.with-note {
    align-items: flex-start;
    max-width: min(680px, calc(100vw - var(--sp-8)));
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: var(--sp-1);
    min-width: 0;
  }
  .msg {
    color: var(--ink-primary);
    font-size: 0.9em;
  }
  .msg strong {
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    font-weight: 600;
  }
  /* 事实提示：次级层级（它陈述后续可做什么，不是本次结果本身）。刻意不用 warning/danger 色
     ——未捕获落点不是错误，只是可用的恢复路径少一条（PRODUCT.md：危险是稀缺信号）。 */
  .note {
    margin: 0;
    color: var(--ink-muted);
    font-size: 0.8em;
    line-height: 1.5;
  }
  .restore {
    flex: 0 0 auto;
    font-family: var(--font-ui);
    font-size: 0.85em;
    padding: var(--sp-1) var(--sp-3);
    border: 1px solid var(--accent);
    border-radius: var(--radius);
    background: none;
    color: var(--accent);
    cursor: pointer;
  }
  .restore:hover {
    background: color-mix(in oklch, var(--accent) 12%, transparent);
  }
  .dismiss {
    flex: 0 0 auto;
    display: inline-flex;
    padding: var(--sp-1);
    border: none;
    background: none;
    color: var(--ink-muted);
    cursor: pointer;
  }
  .dismiss:hover {
    color: var(--ink-primary);
  }
</style>
