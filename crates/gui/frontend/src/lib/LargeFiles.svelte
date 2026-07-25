<script lang="ts">
  /**
   * 跨层大文件清单（只读区块）。
   *
   * 目录体积树回答「哪个目录大」，回答不了「哪个单文件大」——后者天然在深处（VM 镜像、
   * 模型权重、Xcode 产物、容器数据库）。本区块跨层列出超阈值文件 + 只读归因。
   *
   * **纯只读**：没有复选框、没有点选、不写 marked、不参与删除授权。用户要删仍走树导航；
   * 这里提供完整路径 + 复制按钮，把路径交出去（跳转到树中所在层是后续增量）。
   *
   * 默认折叠、首次展开才拉取——ready 后不多一次 IPC。
   */
  import {
    largeFiles,
    attributeNodes,
    type LargeFileReport,
    type NodeAttribution,
  } from "./ipc";
  import { formatBytes } from "./format";
  import AttributionTag from "./AttributionTag.svelte";
  import CopyButton from "./CopyButton.svelte";
  import PathText from "./PathText.svelte";

  /** 与后端 MAX_LARGE_FILES 对齐；后端仍会夹紧，前端传值只是意图。 */
  const REQUEST_LIMIT = 200;

  let show = $state(false);
  let report = $state<LargeFileReport | null>(null);
  let attributionByPath = $state<Map<string, NodeAttribution>>(new Map());
  let loading = $state(false);
  let error = $state<string | null>(null);

  const truncated = $derived(
    report != null && report.total_matched > report.files.length,
  );

  async function toggle() {
    show = !show;
    if (!show || report != null || loading) return;
    loading = true;
    error = null;
    try {
      const result = await largeFiles(REQUEST_LIMIT);
      report = result;
      // 清单 ≤200 条，一次批量查归因即可（复用既有命令，不新增归因路径）。
      // 归因失败**单独降级**：它只是认知辅助，失败时全部显示「未识别」即可，绝不能让
      // 已经拿到的清单被错误横幅顶掉（与 Analyze.svelte 的归因 catch 同一 fail-soft 模式）。
      if (result.files.length > 0) {
        const paths = result.files.map((f) => f.path);
        try {
          const attributions = await attributeNodes(paths);
          attributionByPath = new Map(attributions.map((a) => [a.path, a]));
        } catch {
          attributionByPath = new Map();
        }
      }
    } catch (e) {
      error = String(e);
    } finally {
      loading = false;
    }
  }
</script>

<div class="large-files">
  <button class="link" onclick={() => void toggle()} aria-expanded={show}>
    大文件{#if report}
      · {truncated
        ? `共 ${report.total_matched} 项（显示最大 ${report.files.length}）`
        : `${report.files.length} 项`}
    {/if}
    {show ? "收起" : "展开"}
  </button>

  {#if show}
    {#if loading}
      <p class="note">正在汇总大文件…</p>
    {:else if error}
      <p class="note error" role="alert">大文件查询失败：{error}</p>
    {:else if report && report.files.length === 0}
      <p class="note">未发现超过 {formatBytes(report.threshold)} 的文件。</p>
    {:else if report}
      <p class="note">
        单个文件超过 {formatBytes(report.threshold)} 的项，按体积降序。此处只读——删除请回上方树中标记。
      </p>
      <ul class="list" aria-label="大文件清单">
        {#each report.files as file (file.path)}
          <li class="item">
            <span class="size">{formatBytes(file.size)}</span>
            <AttributionTag attribution={attributionByPath.get(file.path)} />
            <!-- PathText 自带 title={path}，外层不再重复标注（否则同一路径出现两个 title 节点） -->
            <span class="path"><PathText path={file.path} /></span>
            <CopyButton text={file.path} label="复制路径" />
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
</div>

<style>
  .large-files {
    padding: var(--sp-3) 0 0;
  }
  .link {
    background: none;
    border: none;
    color: var(--accent);
    padding: 0;
    cursor: pointer;
    font-family: var(--font-ui);
    font-size: 0.85em;
  }
  .note {
    margin: var(--sp-2) 0 0;
    font-family: var(--font-ui);
    font-size: 0.8em;
    color: var(--ink-muted);
  }
  .note.error {
    color: var(--state-danger);
  }
  .list {
    list-style: none;
    margin: var(--sp-2) 0 0;
    padding: 0;
    max-height: 220px;
    overflow-y: auto;
  }
  .item {
    display: flex;
    align-items: center;
    gap: var(--sp-2);
    padding: 2px 0;
  }
  .size {
    flex: 0 0 auto;
    min-width: 5.5em;
    text-align: right;
    font-family: var(--font-mono);
    font-size: 0.8em;
    color: var(--ink-muted);
  }
  .path {
    flex: 1 1 auto;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: 0.8em;
    color: var(--state-warning);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
