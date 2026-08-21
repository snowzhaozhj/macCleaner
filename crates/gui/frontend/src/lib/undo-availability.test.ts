/**
 * 「回执给不给撤销入口」这条判据与那句出路说明的护栏（`undo-availability.ts`）。
 *
 * 为什么值得单测：四条路径（clean / purge / orphans / uninstall）曾各写一份条件，其中三份
 * 只看 `run_id`——于是「账本有行、却一项落点都没记下」这个后端会真实产生的组合，会换来一个
 * 点下去必然拿到空恢复报告的「撤销清理」按钮。判据收成一处之后，这里是它唯一的把关点。
 *
 * 最后一组用例钉住**互补性**：在「有账本行 且 至少一项删除成功」这个域上，按钮与说明恰好
 * 一个成立。两者同时出现（给了按钮又说"无法一键放回"）或同时消失（按钮没了也不解释）都是
 * 界面自相矛盾，而任一侧单独看都测不出来。
 */
import { describe, it, expect } from "vitest";
import { canUndoFromReceipt, showNoLandingNote, NO_LANDING_NOTE } from "./undo-availability";
import type { CleanReport, CleanedItem } from "./ipc";

function item(path: string, opts: { success?: boolean; landing?: boolean } = {}): CleanedItem {
  const success = opts.success ?? true;
  const landing = opts.landing ?? true;
  return {
    path,
    size: 100,
    success,
    error: success ? null : "权限不足",
    trashed_to: landing ? `/Trash/${path}` : null,
    trashed_ino: landing ? 4242 : null,
  };
}

function report(cleaned: CleanedItem[]): CleanReport {
  const ok = cleaned.filter((c) => c.success);
  return {
    cleaned,
    total_freed: ok.reduce((s, c) => s + c.size, 0),
    success_count: ok.length,
    failure_count: cleaned.length - ok.length,
  };
}

describe("canUndoFromReceipt：有账本行 且 至少一项有落点", () => {
  it("有 run_id 且落点齐备 → 给按钮", () => {
    expect(canUndoFromReceipt("run-1", report([item("/a")]))).toBe(true);
  });

  it("没有 run_id → 不给按钮（账本里没有可命中的记录）", () => {
    expect(canUndoFromReceipt(null, report([item("/a")]))).toBe(false);
  });

  it("有 run_id 但一项落点都没记下 → 不给按钮", () => {
    // 评审 #1 那个洞：`record_run_at` 在零落点时照样写成功并回 run_id，只看它就会给出
    // 一个必然空转的按钮——用一句假的恢复承诺换界面上的对称。
    const r = report([item("/a", { landing: false }), item("/b", { landing: false })]);
    expect(r.success_count).toBe(2);
    expect(canUndoFromReceipt("run-1", r)).toBe(false);
  });

  it("部分未捕获 → 仍给按钮（捕获到的那些项真能放回）", () => {
    // 判据刻意是「至少一项」而非「全部」：一刀切隐藏会把一条真实可用的恢复路径也拿走。
    const r = report([item("/a"), item("/b", { landing: false })]);
    expect(canUndoFromReceipt("run-1", r)).toBe(true);
  });

  it("报告为 null（命令层 reject）→ 不给按钮，不编造", () => {
    expect(canUndoFromReceipt("run-1", null)).toBe(false);
  });

  it("只有失败项 → 不给按钮：失败项从未离开原址，没有放回可谈", () => {
    const r = report([item("/a", { success: false, landing: false })]);
    expect(canUndoFromReceipt("run-1", r)).toBe(false);
  });
});

describe("showNoLandingNote：三个前提都必要", () => {
  const zeroLanding = report([item("/a", { landing: false })]);

  it("回执相位 + 有账本行 + 有成功项 + 零落点 → 说明出现", () => {
    expect(showNoLandingNote({ done: true, runId: "run-1", report: zeroLanding })).toBe(true);
  });

  it("不在回执相位 → 不说：别的相位没有「这次清理」可谈", () => {
    expect(showNoLandingNote({ done: false, runId: "run-1", report: zeroLanding })).toBe(false);
  });

  it("没有账本行 → 不说：那会把用户引向一个不存在的记录", () => {
    expect(showNoLandingNote({ done: true, runId: null, report: zeroLanding })).toBe(false);
  });

  it("没有成功项 → 不说：没有东西在废纸篓里，不能说「已移入废纸篓」", () => {
    const allFailed = report([item("/a", { success: false, landing: false })]);
    expect(showNoLandingNote({ done: true, runId: "run-1", report: allFailed })).toBe(false);
    expect(showNoLandingNote({ done: true, runId: "run-1", report: report([]) })).toBe(false);
  });

  it("落点齐备 → 不说：那时按钮就在，这句话会自相矛盾", () => {
    expect(showNoLandingNote({ done: true, runId: "run-1", report: report([item("/a")]) })).toBe(
      false,
    );
  });
});

describe("NO_LANDING_NOTE 文案极性", () => {
  it("说出事实与出路", () => {
    expect(NO_LANDING_NOTE).toContain("未能记下");
    expect(NO_LANDING_NOTE).toContain("手动放回");
  });

  it("不承诺能一键放回", () => {
    // 极性锚点：只断言「含某词」挡不住一句反转的话，故同时断言不该出现的表述。
    expect(NO_LANDING_NOTE).not.toContain("可一键放回");
    expect(NO_LANDING_NOTE).toMatch(/无法一键放回/);
  });

  it("不提永久删除：GUI 恒走废纸篓，那样说是把「拿不回来」的原因归错", () => {
    expect(NO_LANDING_NOTE).not.toContain("永久删除");
  });
});

describe("按钮与说明互为补集（有账本行 + 有成功项）", () => {
  const cases: { name: string; report: CleanReport }[] = [
    { name: "全部捕获", report: report([item("/a"), item("/b")]) },
    { name: "部分捕获", report: report([item("/a"), item("/b", { landing: false })]) },
    { name: "全未捕获", report: report([item("/a", { landing: false })]) },
    {
      name: "含失败项且余项捕获",
      report: report([item("/a"), item("/b", { success: false, landing: false })]),
    },
    {
      name: "含失败项且余项未捕获",
      report: report([item("/a", { landing: false }), item("/b", { success: false, landing: false })]),
    },
  ];

  for (const c of cases) {
    it(`「${c.name}」：恰好一个成立`, () => {
      const button = canUndoFromReceipt("run-1", c.report);
      const note = showNoLandingNote({ done: true, runId: "run-1", report: c.report });
      expect(c.report.success_count).toBeGreaterThan(0);
      expect(button).not.toBe(note);
    });
  }
});
