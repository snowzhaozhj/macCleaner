/**
 * `countRestore` / `skippedOutcomes` 的派生契约（U2 / KTD2）。
 *
 * 为什么值得单测：这两个函数是 `RestoreStatus` 在前端的**唯一**归类点。它们此前用
 * `else` 兜底把"非 restored 非 failed"一律算作 skipped——于是 core 新增
 * `already_at_original` 时，一个物理上与"废纸篓中已无此项"相反的事实被默默吞进跳过，
 * 编译不报错、测试不变红。这里的用例就是那个洞的护栏。
 */
import { describe, it, expect } from "vitest";
import {
  countRestore,
  skippedOutcomes,
  type RestoreOutcome,
  type RestoreReport,
  type RestoreStatus,
} from "./ipc";

function outcome(original: string, status: RestoreStatus): RestoreOutcome {
  return { original, trashed_to: `/Trash/${original}`, status, error: null };
}

function report(outcomes: RestoreOutcome[]): RestoreReport {
  return { outcomes, dry_run: false };
}

describe("countRestore（四类已知状态各自归类）", () => {
  it("四种状态各归其位，且计数与 outcomes 条数自洽", () => {
    const r = report([
      outcome("/a", "restored"),
      outcome("/b", "skipped_target_occupied"),
      outcome("/c", "skipped_trash_missing"),
      outcome("/d", "already_at_original"),
      outcome("/e", "failed"),
    ]);

    const c = countRestore(r);

    expect(c.restored).toBe(1);
    expect(c.failed).toBe(1);
    expect(c.alreadyAtOriginal).toBe(1);
    // alreadyAtOriginal 是 skipped 的子集（与 Rust skipped_count 同口径）：占用 + 已无 + 已在原处。
    expect(c.skipped).toBe(3);
    expect(c.unknown).toBe(0);
    // 恒等对账：每一项都被恰好归入一类（alreadyAtOriginal 不重复计入总数）。
    expect(c.restored + c.skipped + c.failed + c.unknown).toBe(r.outcomes.length);
  });

  it("already_at_original 单列可见——它不能只体现在 skipped 合计里", () => {
    // 这条锁死"归入 skipped 就算处理了"的偷懒：界面需要把"已回到原处"与"确已消失"
    // 分开表述，故这一档必须能被单独取到。
    const gone = countRestore(report([outcome("/x", "skipped_trash_missing")]));
    const back = countRestore(report([outcome("/x", "already_at_original")]));

    expect(gone.skipped).toBe(back.skipped); // 两者都算安全跳过
    expect(gone.alreadyAtOriginal).toBe(0);
    expect(back.alreadyAtOriginal).toBe(1); // 但只有一个能证明"回来了"
  });

  it("未知状态计入 unknown，不静默归入 skipped", () => {
    // **攻击 2 的护栏**：模拟 core 又加了一个前端还不认识的状态。
    // 旧实现（else 兜底）会把它算作 skipped 且毫无痕迹——那正是这次要堵的洞。
    const r = report([outcome("/future", "restored_via_time_machine" as RestoreStatus)]);

    const c = countRestore(r);

    expect(c.unknown).toBe(1);
    expect(c.skipped).toBe(0);
    expect(c.restored).toBe(0);
    expect(c.failed).toBe(0);
  });

  it("空报告全零", () => {
    const c = countRestore(report([]));
    expect(c).toEqual({ restored: 0, skipped: 0, alreadyAtOriginal: 0, failed: 0, unknown: 0 });
  });
});

describe("skippedOutcomes（逐项分列）", () => {
  it("含三类安全跳过、不含 restored/failed", () => {
    const r = report([
      outcome("/a", "restored"),
      outcome("/b", "skipped_target_occupied"),
      outcome("/c", "skipped_trash_missing"),
      outcome("/d", "already_at_original"),
      outcome("/e", "failed"),
    ]);

    const picked = skippedOutcomes(r).map((o) => o.original);

    expect(picked).toEqual(["/b", "/c", "/d"]);
  });

  it("与 countRestore.skipped 口径一致", () => {
    // 两个派生函数如果口径漂移，界面会出现"跳过 3 项"却只列出 2 行的对账断裂。
    const r = report([
      outcome("/b", "skipped_target_occupied"),
      outcome("/d", "already_at_original"),
      outcome("/e", "failed"),
    ]);
    expect(skippedOutcomes(r).length).toBe(countRestore(r).skipped);
  });

  it("未知状态不混入安全跳过列表", () => {
    const r = report([outcome("/future", "brand_new" as RestoreStatus)]);
    expect(skippedOutcomes(r)).toEqual([]);
  });
});
