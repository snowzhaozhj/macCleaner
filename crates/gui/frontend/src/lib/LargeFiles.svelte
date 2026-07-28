<script lang="ts">
  /**
   * 跨层大文件清单（只读区块）。
   *
   * 目录体积树回答「哪个目录大」，回答不了「哪个单文件大」——后者天然在深处（VM 镜像、
   * 模型权重、Xcode 产物、容器数据库）。本区块跨层列出超阈值文件 + 只读归因。
   *
   * **纯只读**：没有复选框、没有点选、不写 marked、不参与删除授权。行内提供完整路径、
   * 复制按钮与「跳转」——跳转只改树导航坐标（U6），用户要删仍走树中标记。
   *
   * 行本身不绑任何点击处理：「行不可点选、无复选框」是只读边界的**控件层**护栏，整行可点
   * 会削弱它，也让"点一下"在只读区块里含义不明（KD6/R15）。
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

  let {
    onJump,
    currentPath = null,
    reloadToken = 0,
    existsInTree,
  }: {
    /** 发起跳转；返回 `false` 表示目标已不在前端树中（行内提示，不跳转）。 */
    onJump: (path: string) => boolean;
    /** 上次跳转的来源项路径，用于标出连续处理的进度（R9）。 */
    currentPath?: string | null;
    /** 变化即重取清单（删除完成后由父组件 bump），仅在区块展开时生效。 */
    reloadToken?: number;
    /** 路径是否仍在**前端**树中；展示前据此过滤已删项（KTD7）。 */
    existsInTree: (path: string) => boolean;
  } = $props();

  /** 与后端 MAX_LARGE_FILES 对齐；后端仍会夹紧，前端传值只是意图。 */
  const REQUEST_LIMIT = 200;

  let show = $state(false);
  let report = $state<LargeFileReport | null>(null);
  let attributionByPath = $state<Map<string, NodeAttribution>>(new Map());
  let loading = $state(false);
  let error = $state<string | null>(null);
  /** 跳转失败的路径（目标已不在树中）；再次跳转或成功即清除。 */
  let jumpFailedPath = $state<string | null>(null);

  /**
   * 展示用清单：按前端树过滤掉已删项（KTD7）。
   *
   * 清单命令读后端 `last_analyze` 权威树，而删除只剪前端那份树、不回写该槽——重取回来
   * 仍会带着刚删掉的文件。在**展示前**过滤，删除路径与权威槽都不动（不让一个只读导航
   * 增强改到删除命令的状态写入）。
   */
  const visibleFiles = $derived(
    report?.files.filter((f) => existsInTree(f.path)) ?? [],
  );
  /**
   * 截断披露仍用后端 `total_matched`：它是"共命中多少"的唯一真源。
   * 代价是过滤掉已删项后该计数可能偏高，重新分析即归零漂移——不宣称它实时。
   */
  const truncated = $derived(
    report != null && report.total_matched > report.files.length,
  );

  // 删除完成后重取（token 变化）：仅在区块已展开时才发 IPC，折叠态不做无谓请求。
  // 首次展开的拉取仍由 toggle 负责，故这里跳过 token 初值。
  let lastToken = $state(0);
  $effect(() => {
    const token = reloadToken;
    if (!show || token === lastToken) return;
    lastToken = token;
    if (report != null) void load();
  });

  async function toggle() {
    show = !show;
    if (!show || report != null || loading) return;
    await load();
  }

  async function load() {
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

  function jump(path: string) {
    // 区块**不折叠**：清单是可反复取用的待办队列，跳转后一键取回的成本应为零（KD1/R6）。
    //
    // 注意 `onJump` 失败与 `existsInTree` 过滤同源：过滤已把"树里没有"的行摘掉，故这条
    // 提示在稳态下不可达，是**防御性兜底**——两侧判据将来若分叉（例如出现第二种失效原因），
    // 用户得到的仍是"说明原因 + 原地不动"，而不是静默无反应。
    jumpFailedPath = onJump(path) ? null : path;
  }
</script>

<div class="large-files">
  <button class="link" onclick={() => void toggle()} aria-expanded={show}>
    大文件{#if report}
      · {truncated
        ? `共 ${report.total_matched} 项（显示最大 ${visibleFiles.length}）`
        : `${visibleFiles.length} 项`}
    {/if}
    {show ? "收起" : "展开"}
  </button>

  {#if show}
    {#if loading}
      <p class="note">正在汇总大文件…</p>
    {:else}
      {#if error}
        <!-- 重取失败时清单**不被顶掉**：已展示的内容仍是上一次的真实结果，把它换成一条
             错误横幅只会让用户白丢一屏信息。首次拉取失败时 report 为空，这条即唯一内容
             （与归因失败的 fail-soft 同一取向）。 -->
        <p class="note error" role="alert">大文件查询失败：{error}</p>
      {/if}
      {#if report && visibleFiles.length > 0}
        <p class="note">
          单个文件超过 {formatBytes(report.threshold)} 的项，按体积降序。此处只读——跳转只定位，删除请在树中标记。
        </p>
        <ul class="list" aria-label="大文件清单">
          {#each visibleFiles as file (file.path)}
            {@const isCurrent = currentPath === file.path}
            <li class="item" class:current={isCurrent}>
              <span class="size">{formatBytes(file.size)}</span>
              <AttributionTag attribution={attributionByPath.get(file.path)} />
              <!-- PathText 自带 title={path}，外层不再重复标注（否则同一路径出现两个 title 节点） -->
              <span class="path"><PathText path={file.path} /></span>
              {#if isCurrent}
                <span class="current-tag" data-testid="jump-current">当前</span>
              {/if}
              <button
                class="jump"
                data-testid="jump-{file.path}"
                onclick={() => jump(file.path)}
                aria-label="跳转到 {file.path} 所在层"
              >
                跳转
              </button>
              <CopyButton text={file.path} label="复制路径" />
            </li>
            {#if jumpFailedPath === file.path}
              <li class="jump-error" role="alert" data-testid="jump-error">
                该路径已不在当前分析树中（可能已删除），未跳转。
              </li>
            {/if}
          {/each}
        </ul>
      {:else if report && !error}
        <!-- 空态是中性事实（"确实没有大文件"），故仅在**没有**错误时才说：拉取失败时
             visibleFiles 同样为空，此时宣称"未发现"会把一次失败谎报成一个结论。 -->
        <p class="note">未发现超过 {formatBytes(report.threshold)} 的文件。</p>
      {/if}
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
  /* 来源标记行：连续处理时看得出"上次跳的是哪一项"（R9），仅弱强调不抢注意力。 */
  .item.current .path {
    font-weight: 600;
  }
  .current-tag {
    flex: 0 0 auto;
    font-family: var(--font-ui);
    font-size: 0.7em;
    padding: 0 var(--sp-1);
    border-radius: var(--radius);
    color: var(--accent);
    border: 1px solid var(--accent);
  }
  .jump {
    flex: 0 0 auto;
    font-family: var(--font-ui);
    font-size: 0.75em;
    padding: 2px var(--sp-2);
    border: 1px solid var(--border-subtle);
    border-radius: var(--radius);
    background: var(--surface-base);
    color: var(--ink-muted);
    cursor: pointer;
    transition: color var(--dur-fast) var(--ease-out-quart);
  }
  .jump:hover {
    color: var(--ink-primary);
    border-color: var(--ink-muted);
  }
  .jump-error {
    list-style: none;
    margin: 0 0 var(--sp-1);
    padding-left: 5.5em;
    font-family: var(--font-ui);
    font-size: 0.75em;
    color: var(--state-danger);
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
