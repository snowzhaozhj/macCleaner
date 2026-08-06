/**
 * 历史行的三档状态判定（U5b / R5–R11 的实现契约）。
 *
 * 纯函数、无 Svelte 依赖：这些判据是「界面会对用户说什么」的唯一决定点，故必须能被单测
 * 逐档压住，而不是只能靠 e2e 间接观察。本仓记录过「关键词存在测试漏极性」——只断言出现
 * 「废纸篓」三个字挡不住一句反转的话，所以状态与文案在此分离，文案的极性由测试钉住。
 *
 * 判定顺序对应 HTD 的第二张图：
 *   restorable_total === 0        → 无落点记录（无需探测即可断言）
 *   探测未回                       → 未知（不假称任何结论）
 *   探测 restored > 0             → 可撤销
 *   探测 already_at_original > 0  → 已放回原处（inode 证明）
 *   皆无                          → 废纸篓中已无这些项
 */
import type { HistorySummary, ProbeSummary } from "./ipc";

/** 一行此刻可以对用户说的话。 */
export type RowState =
  /** 账本无落点映射：一定无法自动放回。无需探测。 */
  | { kind: "no-mapping" }
  /** 尚未探测 / 探测在途：不作任何结论。 */
  | { kind: "unknown" }
  /** 探测到仍可放回 N 项。 */
  | { kind: "restorable"; count: number }
  /** 已被证明回到原处（inode 身份比对）。 */
  | { kind: "already-restored"; count: number }
  /** 落点已不在废纸篓且证明不了已放回：确已无法自动放回。 */
  | { kind: "gone" }
  /** 探测本身失败。 */
  | { kind: "probe-error"; message: string };

/**
 * 由账本摘要 + 探测结果（可能尚未取得）判定该行状态。
 *
 * **不得由 `restorable_total > 0` 直接断言可撤销**（R9）：账本里的映射对已清空的废纸篓恒为真。
 * 故除了 `=== 0` 这个可证伪的否定判断，一切「能否放回」都必须等探测。
 */
export function rowState(
  entry: HistorySummary,
  probe: ProbeSummary | null,
  probeError: string | null = null,
): RowState {
  if (entry.restorable_total === 0) return { kind: "no-mapping" };
  if (probeError !== null) return { kind: "probe-error", message: probeError };
  if (probe === null) return { kind: "unknown" };
  if (probe.restored > 0) return { kind: "restorable", count: probe.restored };
  if (probe.already_at_original > 0) {
    return { kind: "already-restored", count: probe.already_at_original };
  }
  return { kind: "gone" };
}

/** 该行是否应呈现「撤销这次清理」入口（R5：账本映射非空**且**探测报告含 Restored）。 */
export function canUndo(state: RowState): boolean {
  return state.kind === "restorable";
}

/**
 * 撤销的实际结果与探测承诺是否有落差（R7/AE12）。
 *
 * 探测是对**探测时刻**的判断，不是对撤销时刻的承诺：用户读明细期间可能在 Finder 里清空了
 * 废纸篓。若实际放回数少于探测承诺数，界面必须显式说明二者不一致并重探，而不是只显示
 * 「放回 0 项」让用户以为功能坏了。
 */
export function hasProbeShortfall(promised: number, actualRestored: number): boolean {
  return actualRestored < promised;
}
