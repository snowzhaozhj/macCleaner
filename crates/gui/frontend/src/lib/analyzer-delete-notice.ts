/**
 * 分析器删除完成后那条**只陈述事实**的提示（U7 / R6 R13 R21 / KTD6）。
 *
 * # 为什么这里不提供就地撤销
 *
 * 分析器删除的响应也带 `run_id`（与 clean/purge/orphans/uninstall 同形），但**回执形态刻意
 * 不同**：其余四条路径给「撤销清理」按钮，这里只给一句指向历史页的话。这不是 UI 取舍，
 * 它承担的是**后端分析缓存的一致性闸门**职责。链条是：
 *
 * 1. 删除候选 = 前端传入的路径 ∩ 后端 `last_analyze` 缓存里实际存在的节点；
 * 2. 删除后后端缓存**不剪枝**（剪一棵百万节点的树代价高，下一次 analyze 会整体换掉它）；
 * 3. 唯一的放回入口在历史页，而切到历史 tab 会销毁分析路由、连带丢弃前端那棵已剪的树。
 *
 * 于是未剪枝的后端缓存只能**放行**候选，不能**产出**候选：它多留的那些已删节点，没有任何
 * 前端路径会再把它们作为待删路径传进来。这条闸门成立的前提正是「放回必经历史页、进入即
 * 销毁前端树」——一旦有人在这条回执上加一个就地撤销按钮，前端树与后端缓存就会在同一个
 * 路由里各自演化：树上那个节点已经剪掉了，缓存里它还在，而撤销把文件放回了磁盘。三者互相
 * 矛盾，用户看到的是一棵少了目录却总量对不上的树。**改这里的人会以为自己只在改界面——不是。**
 *
 * # 为什么措辞必须按落点映射的实际结果限定
 *
 * 一句笼统的「可在历史页放回」对**未捕获落点**的项就是一句数据恢复承诺。落点映射有三类结果
 * （R13），前两类在这条路径上都真实存在：
 *
 * - 移废纸篓且捕获到落点 → 账本有映射，历史页能确定性放回；
 * - 移废纸篓但落点未能捕获 → 账本记了这一行，但那些项没有映射，只能去废纸篓手动放回。
 *   捕获会失败：后端在差集歧义（并发进程同时往废纸篓丢东西）、读不到 `~/.Trash`、stat 落点
 *   失败三种情形下诚实返回 None（见 `core/src/cleaner.rs` 的 `pick_new_trash_entry` 附近）；
 * - 永久删除 → 必然无映射。GUI 无永久删除路径，故本提示**永不**声称文件已被永久删除。
 *
 * 第四种情形不属于落点映射而属于记账本身：`run_id` 为 null——无成功项或写账本失败（这两种
 * 情形共用一个空值是刻意接受的歧义）。没有账本行时，即便落点捕获成功也没有记录可命中，
 * 故此时一项都不能承诺历史页可放回。
 *
 * 提示同样不声称跨界面视图会同步（R15）：放回不向其他界面广播。
 *
 * 判断抽成纯函数以便单测（仓库惯例，见 `bundle-restore.ts` 与 CLI 的 `skip_reason`）。
 */
import type { CleanReport } from "./ipc";

export type AnalyzerDeleteNotice = {
  /** 已记入账本**且**有落点映射 → 可在历史页确定性放回的项数。 */
  historyRestorable: number;
  /** 成功删除但无法从历史页放回的项数（未记账，或落点未捕获）→ 只能去废纸篓手动放回。 */
  trashOnly: number;
  /** 呈现给用户的一句话。 */
  message: string;
};

/**
 * 一项是否带完整的落点映射。
 *
 * 路径与 inode **必须成对**，缺一即视为未捕获——核心层就是这么定的（inode 用来校验废纸篓里
 * 那个名字仍是当初删的那个文件；macOS 清空废纸篓后会复用名字，仅凭路径会误恢复无关同名文件）。
 * 这里不能只看 `trashed_to`：那会把一个后端明确表示「捕获未完成」的项算成可放回。
 */
function hasTrashLanding(item: CleanReport["cleaned"][number]): boolean {
  return (
    item.trashed_to !== null &&
    item.trashed_to !== undefined &&
    item.trashed_ino !== null &&
    item.trashed_ino !== undefined
  );
}

/**
 * 按本次删除的**实际结果**生成提示。
 *
 * `report` 为 null（命令层直接 reject，连报告都没拿到）时不编造任何结论：两个计数都是 0，
 * 措辞退回「没有成功删除的项」。这条分支不是防御性摆设——`runDelete` 的 catch 分支确实会
 * 在拿不到报告的情况下走到这里。
 */
export function analyzerDeleteNotice(
  report: CleanReport | null,
  runId: string | null,
): AnalyzerDeleteNotice {
  const succeeded = (report?.cleaned ?? []).filter((c) => c.success);
  if (succeeded.length === 0) {
    return { historyRestorable: 0, trashOnly: 0, message: "本次没有成功删除的项。" };
  }
  // 没有账本行 → 一项都没有记录可命中，落点捕获成功也不例外。
  if (runId === null) {
    return {
      historyRestorable: 0,
      trashOnly: succeeded.length,
      message: `这 ${succeeded.length} 项未记入清理历史，历史页无法放回；文件在废纸篓中，可在访达的废纸篓里手动放回。`,
    };
  }
  const captured = succeeded.filter(hasTrashLanding).length;
  const uncaptured = succeeded.length - captured;
  if (uncaptured === 0) {
    return {
      historyRestorable: captured,
      trashOnly: 0,
      message: `已记入清理历史：可在「历史」页找到这次记录，把这 ${captured} 项放回原址。`,
    };
  }
  if (captured === 0) {
    // 记了账，但这一行没有任何落点映射：历史页会显示它、却无法放回任何项。
    return {
      historyRestorable: 0,
      trashOnly: uncaptured,
      message: `已记入清理历史，但这 ${uncaptured} 项未能记下废纸篓落点，历史页无法放回它们；文件在废纸篓中，可在访达的废纸篓里手动放回。`,
    };
  }
  return {
    historyRestorable: captured,
    trashOnly: uncaptured,
    message: `已记入清理历史：其中 ${captured} 项可在「历史」页放回原址；另 ${uncaptured} 项未能记下废纸篓落点，只能在访达的废纸篓里手动放回。`,
  };
}
