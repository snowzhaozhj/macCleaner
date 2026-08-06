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
 *   探测 failed > 0               → 探测失败（没能判断成）
 *   探测 target_occupied > 0      → 落点仍在废纸篓、原址被占
 *   皆无                          → 废纸篓中已无这些项
 */
import type { HistorySummary, ProbeSummary } from "./ipc";

/** 一行此刻可以对用户说的话。 */
export type RowState =
  /** 账本无落点映射：一定无法自动放回。无需探测。 */
  | { kind: "no-mapping" }
  /** 尚未探测（超出可视行自动探测范围，展开即探）。不作任何结论。 */
  | { kind: "unknown" }
  /** 探测在途。 */
  | { kind: "probing" }
  /** 探测到仍可放回 N 项。 */
  | { kind: "restorable"; count: number }
  /** 已被证明回到原处（inode 身份比对）。 */
  | { kind: "already-restored"; count: number }
  /**
   * 落点**仍在废纸篓**，但原址已被同名项占住，故不会自动覆盖。
   *
   * 必须与 `gone` 分档：`SkippedTargetOccupied` 的判定发生在落点 inode 校验**通过之后**
   * （`crates/core/src/restore.rs:149-154`），即落点确实还在。把它并进 `gone` 会说出
   * 「这些项已不在废纸篓」——一句物理上说反的话，会让用户放弃仍能手动取回的数据。
   * 曾经并进 gone 过，且有一条只关心「不得被当成已放回」的测试把这个错误期望钉死了
   * （跨模型评审发现）。
   */
  | { kind: "target-occupied"; count: number }
  /** 落点已不在废纸篓且证明不了已放回：确已无法自动放回。 */
  | { kind: "gone" }
  /**
   * 探测本身失败（IPC 异常，或逐项探测报了 `failed`）。
   *
   * 与 `gone` 分开是同一条诚实约束的另一面：把探测失败说成「已无法放回」，是在陈述一个
   * **没验证过**的事实。逐项 `failed` 同理——它意味着"没能判断成"，不是"判断出没了"。
   */
  | { kind: "probe-error"; message: string };

/**
 * 由账本摘要 + 探测结果（可能尚未取得）判定该行状态。
 *
 * **不得由 `restorable_total > 0` 直接断言可撤销**（R9）：账本里的映射对已清空的废纸篓恒为真。
 * 故除了 `=== 0` 这个可证伪的否定判断，一切「能否放回」都必须等探测。
 *
 * `probing` 显式入参而非留给模板判断：本模块声称是「界面会对用户说什么」的唯一决定点，
 * 若模板还得自己读一个 in-flight 标志来补一档，这个声称就是假的——而那正是超出自动探测
 * 范围的行会渲染成**空白**的原因（`unknown` 且 `probing === false` 从模板的 `{#if}` 链尾漏出去）。
 */
export function rowState(
  entry: HistorySummary,
  probe: ProbeSummary | null,
  probeError: string | null = null,
  probing = false,
): RowState {
  if (entry.restorable_total === 0) return { kind: "no-mapping" };
  if (probeError !== null) return { kind: "probe-error", message: probeError };
  if (probe === null) return probing ? { kind: "probing" } : { kind: "unknown" };
  if (probe.restored > 0) return { kind: "restorable", count: probe.restored };
  if (probe.already_at_original > 0) {
    return { kind: "already-restored", count: probe.already_at_original };
  }
  // 逐项探测失败：没能判断成，而不是判断出"没了"。绝不落进 gone 那句断言。
  if (probe.failed > 0) {
    return {
      kind: "probe-error",
      message: `${probe.failed} 项探测失败，无法判断是否还能放回`,
    };
  }
  // 落点仍在废纸篓、只是原址被占：与「废纸篓里已经没有了」是物理相反的两件事。
  // 排在 gone 之前，因为 gone 是「以上皆非」的兜底断言，而这一档有确切的物理含义。
  if (probe.skipped_target_occupied > 0) {
    return { kind: "target-occupied", count: probe.skipped_target_occupied };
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
