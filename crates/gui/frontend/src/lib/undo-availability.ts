/**
 * 回执上「有没有一键撤销」这件事的**唯一判据**，以及没有时那句出路说明。
 *
 * 四条给「撤销清理」按钮的路径（clean / purge / orphans / uninstall）共用本模块。
 * 抽出来不是为了少写几行——是因为**判据分散必然漂移**：`Uninstall.svelte` 的注释原文写着
 * 「逐字照 Orphans」，于是 Orphans 那条只看 `run_id` 的判据被逐字复制到了第四条路径上。
 * 补齐账本覆盖时只修卸载与分析器两条，等于把「按界面划分的不对等」换成「按命令类型划分的
 * 不对等」——同一个病换了个维度。一处实现是那个洞的根治。
 *
 * # 记录 ≠ 能放回
 *
 * `record_run_at` 在**一项落点都没捕获到**时照样写成功并回一个 `run_id`：后端
 * `pick_new_trash_entry`（`core/src/cleaner.rs`）在差集歧义（并发进程同时往废纸篓丢东西）、
 * 读不到 `~/.Trash`、stat 落点失败三种情形下诚实返回 None。所以「账本有这一行、却一项落点
 * 都没记下」是后端会真实产生的组合。只看 `run_id` 就会给出一个点下去必然拿到空恢复报告的
 * 按钮——那是拿一个假的恢复承诺换界面上的对称。
 *
 * # 两个判断互为补集
 *
 * 在「有账本行 且 至少一项删除成功」这个域上，按钮与说明**恰好一个**成立：能放回就给按钮，
 * 不能放回就说清为什么和怎么办。单测钉住这条互补性（见 `undo-availability.test.ts`）——
 * 两者同时出现（按钮加一句"无法一键放回"）或同时消失（按钮没了也不解释）都是自相矛盾。
 */
import { trashLandingCount, type CleanReport } from "./ipc";

/**
 * 本次清理能否给出「撤销清理」入口。
 *
 * 判据是「至少一项有落点」而非「全部」：部分未捕获时那个按钮仍然真能放回捕获到的那些项，
 * 一刀切隐藏会把一条真实可用的恢复路径也拿走（回执随后会逐项列出跳过/失败）。
 *
 * **它不等于「此刻一定放得回来」**：账本里的映射对已被清空的废纸篓恒为真。它只回答一个
 * 无需碰文件系统即可断言的事实——没有映射就一定放不回来。
 */
export function canUndoFromReceipt(
  runId: string | null,
  report: CleanReport | null,
): boolean {
  return runId !== null && trashLandingCount(report) > 0;
}

/**
 * 撤销入口消失时那句出路说明的文案。
 *
 * 只陈述事实（在废纸篓、账本没记下落点、只能手动放回），不承诺能放回；也绝不提永久删除
 * ——GUI 无永久删除路径，那样说是把「拿不回来」的原因归错，且暗示了一件没发生的事。
 * 回执自带的「在访达中恢复」就是这里说的那条手动路径，本句补的是「为什么没有一键撤销」。
 */
export const NO_LANDING_NOTE =
  "这次清理已记入历史，但未能记下这些项在废纸篓中的落点，因此无法一键放回；请在访达的废纸篓里手动放回。";

/**
 * 该不该显示 `NO_LANDING_NOTE`。
 *
 * 三个前提都必要：
 * - `done`：只在回执相位说——别的相位没有「这次清理」可谈；
 * - `runId !== null`：账本里没有这一行时说「账本没记下落点」是把用户引向一个不存在的记录，
 *   那种情形维持回执的通用文案；
 * - `success_count > 0`：没有成功项就没有东西在废纸篓里，不能说「已移入废纸篓」。
 */
export function showNoLandingNote(opts: {
  done: boolean;
  runId: string | null;
  report: CleanReport | null;
}): boolean {
  return (
    opts.done &&
    opts.runId !== null &&
    (opts.report?.success_count ?? 0) > 0 &&
    trashLandingCount(opts.report) === 0
  );
}
