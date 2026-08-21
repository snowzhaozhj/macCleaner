import { describe, it, expect } from "vitest";
import { analyzerDeleteNotice } from "./analyzer-delete-notice";
import type { CleanReport, CleanedItem } from "./ipc";

/**
 * 造一份清理报告。`landing` 决定该项有没有捕获到废纸篓落点——这是本组测试的唯一变量，
 * 故必须能逐项指定（捕获成功/失败在同一批里混杂是真实场景：并发进程往废纸篓丢东西只会
 * 影响那一瞬间被删的项）。
 */
function report(rows: { path: string; success: boolean; landing: boolean }[]): CleanReport {
  const cleaned: CleanedItem[] = rows.map((r) => ({
    path: r.path,
    size: 100,
    success: r.success,
    error: r.success ? null : "权限不足",
    trashed_to: r.landing ? `/Trash/${r.path}` : null,
    trashed_ino: r.landing ? 42 : null,
  }));
  const ok = cleaned.filter((c) => c.success);
  return {
    cleaned,
    total_freed: ok.reduce((s, c) => s + c.size, 0),
    success_count: ok.length,
    failure_count: cleaned.length - ok.length,
  };
}

/** 删成功且捕获到落点 → 历史页可放回。 */
const captured = (path: string) => ({ path, success: true, landing: true });
/** 删成功但落点未捕获（差集歧义 / 读不到废纸篓 / stat 失败）→ 只能去废纸篓手动放回。 */
const uncaptured = (path: string) => ({ path, success: true, landing: false });
/** 删除失败 → 文件仍在原址，没有放回可谈。 */
const failed = (path: string) => ({ path, success: false, landing: false });

describe("analyzerDeleteNotice：按落点映射的实际结果限定措辞（U7 / R13 / R21）", () => {
  it("全部捕获到落点 → 说可在历史页放回，项数是全量", () => {
    const n = analyzerDeleteNotice(report([captured("a"), captured("b")]), "run-1");
    expect(n.historyRestorable).toBe(2);
    expect(n.trashOnly).toBe(0);
    expect(n.message).toBe("已记入清理历史：可在「历史」页找到这次记录，把这 2 项放回原址。");
  });

  it("部分未捕获落点 → 只对捕获到的那些承诺放回，其余指向废纸篓手动处理", () => {
    const n = analyzerDeleteNotice(
      report([captured("a"), captured("b"), uncaptured("c")]),
      "run-1",
    );
    expect(n.historyRestorable).toBe(2);
    expect(n.trashOnly).toBe(1);
    // 逐字断言：一句笼统的「可在历史页放回」会让这条立刻变红——那正是这条护栏要拦的东西。
    expect(n.message).toBe(
      "已记入清理历史：其中 2 项可在「历史」页放回原址；另 1 项未能记下废纸篓落点，只能在访达的废纸篓里手动放回。",
    );
    // 极性锚点（不复述上面那句逐字断言）：未捕获的那一项必须**同时**被计数、被指向废纸篓，
    // 且提示不得把全量 3 项都说成可放回。三条一起使「换个说法的笼统承诺」也无处落脚。
    expect(n.message).toContain("1 项");
    expect(n.message).toMatch(/废纸篓里手动放回/);
    expect(n.message).not.toMatch(/放回原址.*3 项|3 项.*放回原址/);
  });

  it("一项都没捕获到落点（仍记了账）→ 不承诺任何项可放回，历史页只是有这条记录", () => {
    const n = analyzerDeleteNotice(report([uncaptured("a"), uncaptured("b")]), "run-1");
    expect(n.historyRestorable).toBe(0);
    expect(n.trashOnly).toBe(2);
    expect(n.message).toBe(
      "已记入清理历史，但这 2 项未能记下废纸篓落点，历史页无法放回它们；文件在废纸篓中，可在访达的废纸篓里手动放回。",
    );
    expect(n.message).toMatch(/历史页无法放回/);
  });

  it("run_id 为空（未记账/写账本失败）→ 即便落点捕获成功也不承诺历史页可放回", () => {
    // 关键的非对称：落点捕获成功 ≠ 可放回。没有账本行就没有记录可命中，
    // 「有落点」这个事实此刻毫无用处——若实现只看 trashed_to 就会在这里说出一句假承诺。
    const n = analyzerDeleteNotice(report([captured("a"), captured("b")]), null);
    expect(n.historyRestorable).toBe(0);
    expect(n.trashOnly).toBe(2);
    expect(n.message).toBe(
      "这 2 项未记入清理历史，历史页无法放回；文件在废纸篓中，可在访达的废纸篓里手动放回。",
    );
  });

  it("落点路径与 inode 必须成对，缺一即视为未捕获", () => {
    // 核心层就是这么定的：inode 用来校验废纸篓里那个名字仍是当初删的那个文件（清空废纸篓后
    // macOS 会复用名字）。只看 trashed_to 会把一个后端明确表示「捕获未完成」的项算成可放回。
    const halfCaptured: CleanReport = {
      cleaned: [
        { path: "a", size: 100, success: true, trashed_to: "/Trash/a", trashed_ino: null, error: null },
        { path: "b", size: 100, success: true, trashed_to: null, trashed_ino: 42, error: null },
      ],
      total_freed: 200,
      success_count: 2,
      failure_count: 0,
    };
    const n = analyzerDeleteNotice(halfCaptured, "run-1");
    expect(n.historyRestorable).toBe(0);
    expect(n.trashOnly).toBe(2);
  });

  it("失败项不计入任何一侧：它们从未离开原址，没有放回可谈", () => {
    const n = analyzerDeleteNotice(report([captured("a"), failed("b"), failed("c")]), "run-1");
    expect(n.historyRestorable).toBe(1);
    expect(n.trashOnly).toBe(0);
    expect(n.message).toContain("1 项");
  });

  it("无成功项 / 报告缺失 → 不编造结论", () => {
    expect(analyzerDeleteNotice(report([failed("a")]), "run-1").message).toBe("本次没有成功删除的项。");
    // 命令层 reject 时前端连报告都拿不到；此时同样不能说出任何关于放回的话。
    expect(analyzerDeleteNotice(null, null)).toEqual({
      historyRestorable: 0,
      trashOnly: 0,
      message: "本次没有成功删除的项。",
    });
  });
});

/**
 * 负向护栏（R16 极性成对）：所有分支都不得出现两类禁语。
 *
 * - **永久删除类**：GUI 恒走废纸篓，声称文件已被永久删除是在编造一个更坏的事实；
 * - **跨界面同步类**：放回不向其他界面广播（R15）。同一进程内的视图一致性靠「进入历史视图
 *   必然销毁另一侧的树或列表」这条不变量承担，那是不变量而不是同步机制，不能对用户说成同步。
 *
 * 遍历全部分支而非只查一条：禁语最容易从新增的那个分支溜进来。
 */
describe("提示不得出现的表述", () => {
  const banned = ["永久删除", "彻底删除", "不可恢复", "已同步", "自动同步", "其他界面", "各界面"];
  const branches: [string, ReturnType<typeof analyzerDeleteNotice>][] = [
    ["全部捕获", analyzerDeleteNotice(report([captured("a")]), "run-1")],
    ["部分捕获", analyzerDeleteNotice(report([captured("a"), uncaptured("b")]), "run-1")],
    ["全未捕获", analyzerDeleteNotice(report([uncaptured("a")]), "run-1")],
    ["未记账", analyzerDeleteNotice(report([captured("a")]), null)],
    ["无成功项", analyzerDeleteNotice(report([failed("a")]), "run-1")],
  ];

  for (const [name, notice] of branches) {
    it(`${name} 分支不声称永久删除、不声称跨界面同步`, () => {
      for (const word of banned) {
        expect(notice.message, `「${name}」分支出现禁语「${word}」`).not.toContain(word);
      }
    });
  }
});
