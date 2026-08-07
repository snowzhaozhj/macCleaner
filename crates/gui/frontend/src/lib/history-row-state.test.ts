/**
 * 历史行三档判定的契约（U5b / R5 / R9 / R10 / AE12）。
 *
 * 这些用例压的是「界面会对用户说什么」的决定点。最要紧的两条：
 * - 不得由「账本里有 restorable」直接断言可撤销（R9）——那对已清空的废纸篓恒为真。
 * - 「已放回原处」只能由探测的 already_at_original 得出（R10），不得由任何别的信号推断。
 */
import { describe, it, expect } from "vitest";
import { canUndo, hasProbeShortfall, rowState } from "./history-row-state";
import type { HistorySummary, ProbeSummary } from "./ipc";

function entry(restorableTotal: number): HistorySummary {
  return {
    run_id: "r1",
    timestamp: 1_700_000_000,
    command: "clean",
    freed: 1024,
    count: restorableTotal,
    categories: [],
    restorable_total: restorableTotal,
  };
}

function probe(over: Partial<ProbeSummary> = {}): ProbeSummary {
  return {
    restored: 0,
    already_at_original: 0,
    skipped_target_occupied: 0,
    skipped_trash_missing: 0,
    failed: 0,
    total_probed: 0,
    failure_sample: [],
    sample_truncated: false,
    overlapping_later_runs: [],
    ...over,
  };
}

describe("rowState", () => {
  it("账本无落点映射 → no-mapping，无需探测", () => {
    expect(rowState(entry(0), null)).toEqual({ kind: "no-mapping" });
    // 即便探测报了可放回，账本无映射仍优先——那种输入不该出现，出现了也不能改口。
    expect(rowState(entry(0), probe({ restored: 5 }))).toEqual({ kind: "no-mapping" });
  });

  it("有映射但尚未探测 → unknown，不假称任何结论（R9）", () => {
    // **这是 R9 的核心**：restorable_total > 0 只说明清理当时捕获到了落点，
    // 不说明此刻还能放回。未探测就断言可撤销，是判据与产物解耦的教科书案例。
    const s = rowState(entry(3), null);
    expect(s).toEqual({ kind: "unknown" });
    expect(canUndo(s)).toBe(false);
  });

  it("探测报可放回 → restorable，带项数", () => {
    const s = rowState(entry(3), probe({ restored: 3, total_probed: 3 }));
    expect(s).toEqual({ kind: "restorable", count: 3 });
    expect(canUndo(s)).toBe(true);
  });

  it("探测报已在原处 → already-restored，且不可撤销（R10/AE3）", () => {
    const s = rowState(entry(3), probe({ already_at_original: 3, total_probed: 3 }));
    expect(s).toEqual({ kind: "already-restored", count: 3 });
    expect(canUndo(s)).toBe(false);
  });

  it("探测两者皆无 → gone（AE10：缓存重建也落这一档）", () => {
    // 后端已用 inode 比对把「缓存重建」判为 skipped_trash_missing，故这里收到的是
    // restored=0 且 already_at_original=0——界面必须显示为已无法自动放回，
    // **不得**出现任何「已放回」表述。
    const s = rowState(entry(3), probe({ skipped_trash_missing: 3, total_probed: 3 }));
    expect(s).toEqual({ kind: "gone" });
    expect(canUndo(s)).toBe(false);
  });

  it("可放回优先于已在原处（混合结果仍提供撤销）", () => {
    // 一次清理里部分已放回、部分还在废纸篓：仍应能撤销剩下那些。
    const s = rowState(entry(5), probe({ restored: 2, already_at_original: 3, total_probed: 5 }));
    expect(s).toEqual({ kind: "restorable", count: 2 });
  });

  it("原址被占 → target-occupied，既不说成已放回、也不说成废纸篓已空", () => {
    // SkippedTargetOccupied 的判定发生在落点 inode 校验**通过之后**
    // （restore.rs:149-154），即落点确实还在废纸篓，只是原址被同名项占住故不覆盖。
    //
    // 这条曾经期望 gone——只想着"不得被当成已放回"，就塞进了兜底档，没注意 gone 的文案
    // 「这些项已不在废纸篓」本身是一句物理上说反的话（跨模型评审发现）。测试把这个
    // 错误期望钉死了，是「护栏压在没有 bug 会去碰的地方」的又一形态：判据（不是已放回）
    // 与产物（说了什么）解耦，于是判据满足、产物在撒谎。
    const s = rowState(entry(2), probe({ skipped_target_occupied: 2, total_probed: 2 }));
    expect(s).toEqual({ kind: "target-occupied", count: 2 });
    // 不可撤销（restore 绝不覆盖原址），但数据还在——两件事都要成立。
    expect(canUndo(s)).toBe(false);
  });

  it("可放回优先于原址被占（混合结果仍提供撤销）", () => {
    const s = rowState(entry(5), probe({ restored: 2, skipped_target_occupied: 3 }));
    expect(s).toEqual({ kind: "restorable", count: 2 });
  });

  it("原址被占优先于 gone 兜底：gone 是「以上皆非」，不是一个可以顺手塞的档", () => {
    // 两者的物理事实相反：target-occupied 是落点**还在**废纸篓、already/gone 都不是。
    // 把有确切含义的档并进兜底档，就是让兜底档的文案去描述它描述不了的世界。
    const occupied = rowState(entry(3), probe({ skipped_target_occupied: 3 }));
    const gone = rowState(entry(3), probe({ skipped_trash_missing: 3 }));
    expect(occupied.kind).toBe("target-occupied");
    expect(gone.kind).toBe("gone");
    expect(occupied.kind).not.toBe(gone.kind);
  });

  it("窗口内尚无结果 → probing；窗口外 → unknown（两者必须可分）", () => {
    // 曾经模板自己读 in-flight 标志来补"探测中"这一档，于是 unknown 且非 in-flight 的行
    // 从 {#if} 链尾漏出去、状态格渲染成**空白**——第 13 行起全是空白（评审发现）。
    expect(rowState(entry(3), null, null, true)).toEqual({ kind: "probing" });
    expect(rowState(entry(3), null, null, false)).toEqual({ kind: "unknown" });
    expect(canUndo(rowState(entry(3), null, null, true))).toBe(false);
  });

  it("逐项探测 failed → probe-error，不说成「已无法放回」", () => {
    // 与 IPC 失败同一条诚实约束：探测失败意味着"没能判断成"，不是"判断出没了"。
    // 落进 gone 就是把一个没验证过的结论说给用户。
    const s = rowState(entry(5), probe({ failed: 5, total_probed: 5 }));
    expect(s.kind).toBe("probe-error");
    if (s.kind === "probe-error") {
      expect(s.message).toContain("5 项");
      expect(s.message).toContain("无法判断");
      // 极性锚点：不得出现"已无法放回"这个断言性表述。
      expect(s.message).not.toContain("已无法放回");
    }
    expect(canUndo(s)).toBe(false);
  });

  it("可放回优先于逐项失败（部分失败不该挡住能拿回来的项）", () => {
    const s = rowState(entry(5), probe({ restored: 3, failed: 2, total_probed: 5 }));
    expect(s).toEqual({ kind: "restorable", count: 3 });
  });

  it("探测失败 → probe-error，不静默降级成 gone 或 unknown", () => {
    // 把探测失败说成"已无法放回"是在陈述一个没验证过的事实。
    const s = rowState(entry(3), null, "IPC 失败");
    expect(s).toEqual({ kind: "probe-error", message: "IPC 失败" });
    expect(canUndo(s)).toBe(false);
  });

  it("无映射优先于探测失败（前者是可证的事实）", () => {
    expect(rowState(entry(0), null, "IPC 失败")).toEqual({ kind: "no-mapping" });
  });
});

describe("hasProbeShortfall（探测—撤销落差对账，R7/AE12）", () => {
  it("实际放回少于探测承诺 → 有落差", () => {
    // 用户读明细期间在 Finder 清空了废纸篓：探测说 5，实际放回 0。
    expect(hasProbeShortfall(5, 0)).toBe(true);
    expect(hasProbeShortfall(5, 3)).toBe(true);
  });

  it("实际等于或多于承诺 → 无落差", () => {
    expect(hasProbeShortfall(5, 5)).toBe(false);
    // 多于承诺（探测后废纸篓里又多了东西，理论上罕见）不算落差，不必打扰用户。
    expect(hasProbeShortfall(5, 6)).toBe(false);
  });

  it("承诺 0 时不虚报落差", () => {
    expect(hasProbeShortfall(0, 0)).toBe(false);
  });
});
