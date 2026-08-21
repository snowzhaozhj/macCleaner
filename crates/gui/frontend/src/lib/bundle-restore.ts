/**
 * 卸载撤销回执里「应用本体有没有回到原址」的判读（U6 / R30 / AE18）。
 *
 * 为什么不能只报逐项计数：**一次卸载是一个语义单元**。本体 + 残留一起被移进废纸篓，用户读回执
 * 时问的是「我那个应用回来了吗」。本体因原址被占（用户已重装）留在废纸篓、三条残留全部放回时，
 * 「已放回 3 项」会被读成应用已复原——数字全对，结论全错。
 *
 * 锚点是 `CATEGORY_APP_BUNDLE`（核心层常量，三面卸载共用），不是「审查列表的第一项」这类位置
 * 契约，也不新增账本字段。位置契约在这里不够用：判读发生在删除**之后**，那时可信的输入只有
 * 后端给过的项分类与 `RestoreReport` 的逐项状态。
 *
 * 措辞纪律：本体回位**只**说「本体已回到原址」，绝不说「应用已完整恢复」。放回引擎用 inode 比对
 * 落点身份，inode 只证明容器还是那个容器——废纸篓里的 `.app` 被用户逐个删掉包内文件后再放回，
 * 同样报 restored。回执能诚实断言的上限是「这个包回到了原来的位置」。
 */
import { skipLabel, type RestoreReport, type RestoreStatus } from "./ipc";
import { CATEGORY_APP_BUNDLE } from "./categories";

/** 判读结果的四态。`not_applicable` 与 `unknown` 刻意分开——前者无话可说，后者是"不知道"。 */
export type BundleRestoreState = "restored" | "not_restored" | "unknown" | "not_applicable";

export type BundleRestoreVerdict = {
  state: BundleRestoreState;
  /** 呈现给用户的一句话；`not_applicable` 时为 null（不渲染这一行）。 */
  message: string | null;
};

/**
 * 从卸载审查列表里定位应用本体的路径，按分类锚点匹配。
 *
 * 找不到就返回 null（而不是退回取首项）：取不到锚点时"猜一个"会让后续两个判断都建立在猜测上——
 * 剪列表可能误藏一个仍在装的应用，回执可能对错误的路径宣布"本体已回位"。null 走的是 fail-safe
 * 分支（不剪、不下结论）。
 */
export function appBundlePathOf(
  items: readonly { path: string; category: string }[],
): string | null {
  return items.find((i) => i.category === CATEGORY_APP_BUNDLE)?.path ?? null;
}

/** 本体在放回结果里算不算"回到原址"。 */
function isBackAtOriginal(status: RestoreStatus): boolean {
  // already_at_original 与 restored 都表示"包此刻在原址"：前者是发现它已经在那儿了
  // （inode 身份比对证明是同一个），后者是本次移回去的。二者对用户要问的那个问题是同一个答案。
  return status === "restored" || status === "already_at_original";
}

/**
 * 判读本次撤销里应用本体的去向。
 *
 * `deletedBundlePath` 是**本次确实被删掉的**本体路径；调用方在本体没被删掉（用户取消勾选、
 * 或删除失败）时传 null——那种情形应用从未离开原址，回执没有"是否回位"可谈（`not_applicable`）。
 *
 * 找不到该路径的放回结果时给 `unknown` 而不是 `not_restored`：那说明这次撤销的输入里没有它
 * （落点未捕获等），我们没有依据断言它还在废纸篓。宁可说"无法确认"，不猜。
 *
 * 对状态**逐个显式分支、不留 else 兜底**（与 `countRestore` 同一纪律）：核心层将来新增一个
 * 前端还不认识的状态时，它必须落进 `unknown` 被如实披露，而不是被顺手归成"未回位"——
 * 那会让一个可能相反的事实被无声改写。
 */
export function bundleRestoreVerdict(
  report: RestoreReport,
  deletedBundlePath: string | null,
): BundleRestoreVerdict {
  if (!deletedBundlePath) {
    return { state: "not_applicable", message: null };
  }
  const outcome = report.outcomes.find((o) => o.original === deletedBundlePath);
  if (!outcome) {
    return {
      state: "unknown",
      message: "无法确认应用本体是否回到原址：本次撤销结果里没有它的记录。",
    };
  }
  if (isBackAtOriginal(outcome.status)) {
    // 刻意不说"应用已完整恢复"：放回只证明这个包回到了原位置，不校验包内文件是否齐全。
    return {
      state: "restored",
      message: "应用本体已回到原址（仅表示应用包已放回原位置，不代表包内文件已逐一核对）。",
    };
  }
  if (outcome.status === "skipped_target_occupied" || outcome.status === "skipped_trash_missing") {
    // 逐项原因直接取 skipLabel——它是 RestoreStatus 在前端的唯一措辞出口，
    // 在这里另写一套文案会让"原位置已被占用"与"废纸篓中已无此项"这对物理相反的事实各自漂移。
    return {
      state: "not_restored",
      message: `应用本体未回到原址（${skipLabel(outcome.status)}），该应用尚未复原。`,
    };
  }
  if (outcome.status === "failed") {
    // 失败不能借用 skipLabel：它对 failed 只会给出"状态无法识别"，把一次真实的放回失败
    // 说成不知道。原因取后端 error 原文。
    return {
      state: "not_restored",
      message: `应用本体放回失败（${outcome.error ?? "原因未提供"}），该应用尚未复原。`,
    };
  }
  return {
    state: "unknown",
    message: "无法确认应用本体是否回到原址：放回状态无法识别。",
  };
}
