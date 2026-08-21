/**
 * 落点映射判据的护栏（`hasTrashLanding` / `trashLandingCount`，评审 #1）。
 *
 * 为什么值得单测：这是「**记录 ≠ 能放回**」这条核心语义在前端的唯一落地点。后端在差集歧义、
 * 读不到 `~/.Trash`、stat 落点失败时诚实返回 None，于是账本行可以合法存在而一项落点都没有；
 * 判据一旦放宽（例如只看 `trashed_to`、或干脆只看 `run_id`），界面就会给出一个必然拿到空恢复
 * 报告的「撤销清理」按钮——一句假的数据恢复承诺。
 *
 * 判据此前是 `analyzer-delete-notice.ts` 的私有函数，卸载路由因此各看各的条件（只看 run_id）。
 * 最后一组用例钉住的正是「两个消费面用同一份判据」：把它们的结论拿来对账，任一侧再分叉即变红。
 */
import { describe, it, expect } from "vitest";
import { hasTrashLanding, trashLandingCount, type CleanReport, type CleanedItem } from "./ipc";
import { analyzerDeleteNotice } from "./analyzer-delete-notice";

/** 一条清理结果。`landing` 为 true 即路径与 inode 成对齐备（后端捕获成功的常态形状）。 */
function item(
  path: string,
  opts: { success?: boolean; landing?: boolean; to?: string | null; ino?: number | null } = {},
): CleanedItem {
  const success = opts.success ?? true;
  const landing = opts.landing ?? true;
  return {
    path,
    size: 100,
    success,
    error: success ? null : "权限不足",
    trashed_to: "to" in opts ? opts.to : landing ? `/Trash/${path}` : null,
    trashed_ino: "ino" in opts ? opts.ino : landing ? 4242 : null,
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

describe("hasTrashLanding：路径与 inode 必须成对", () => {
  it("两者齐备 → 有落点", () => {
    expect(hasTrashLanding(item("/a"))).toBe(true);
  });

  it("两者皆空 → 无落点（永久删除或捕获失败）", () => {
    expect(hasTrashLanding(item("/a", { landing: false }))).toBe(false);
  });

  it("只有路径没有 inode → 无落点", () => {
    // inode 用来校验废纸篓里那个名字仍是当初删的那个文件：macOS 清空废纸篓后会复用名字，
    // 仅凭路径放回可能恢复一个无关的同名文件。缺 inode 就是后端在说「捕获未完成」。
    expect(hasTrashLanding(item("/a", { ino: null }))).toBe(false);
  });

  it("只有 inode 没有路径 → 无落点", () => {
    expect(hasTrashLanding(item("/a", { to: null }))).toBe(false);
  });

  it("字段缺席（旧后端 JSON 不带这两个键）与显式 null 同等对待", () => {
    // 兼容不带落点字段的旧后端：undefined 不能被当成「有落点」，否则整批项都会被算成可放回。
    const legacy = { path: "/a", size: 100, success: true, error: null } as CleanedItem;
    expect(hasTrashLanding(legacy)).toBe(false);
  });
});

describe("trashLandingCount：只数「成功且有落点」的项", () => {
  it("混合报告里逐项判定", () => {
    const r = report([
      item("/a"),
      item("/b", { landing: false }),
      item("/c"),
      item("/d", { success: false, landing: false }),
    ]);
    expect(trashLandingCount(r)).toBe(2);
  });

  it("删除失败的项即便带着落点字段也不算：它从未离开原址", () => {
    // 真实后端不会给失败项落点，但这里必须由**两个条件**共同把关——只看落点会把一个仍在
    // 原址的项算成「废纸篓里可放回」，那是凭空多出一个恢复承诺。
    const r = report([item("/a", { success: false, landing: true })]);
    expect(trashLandingCount(r)).toBe(0);
  });

  it("空报告与 null 报告都计 0，不编造", () => {
    expect(trashLandingCount(report([]))).toBe(0);
    // 命令层 reject 时前端连报告都拿不到。
    expect(trashLandingCount(null)).toBe(0);
  });

  it("全部未捕获落点 → 0，即「账本可以有行，却一项都放不回来」", () => {
    // 这正是评审 #1 那个洞的形状：`record_run_at` 照样写成功并回一个 run_id，
    // 而按 run_id 显示的撤销按钮点下去只会拿到空恢复报告。
    const r = report([item("/a", { landing: false }), item("/b", { landing: false })]);
    expect(r.success_count).toBe(2);
    expect(trashLandingCount(r)).toBe(0);
  });
});

describe("同一判据被两个消费面共用（跨单元不得漂移）", () => {
  const cases: { name: string; report: CleanReport }[] = [
    { name: "全部捕获", report: report([item("/a"), item("/b")]) },
    { name: "部分捕获", report: report([item("/a"), item("/b", { landing: false })]) },
    { name: "全未捕获", report: report([item("/a", { landing: false })]) },
    { name: "半截落点（缺 inode）", report: report([item("/a", { ino: null })]) },
    { name: "含失败项", report: report([item("/a"), item("/b", { success: false, landing: false })]) },
  ];

  for (const c of cases) {
    it(`「${c.name}」：分析器提示的可放回项数 == trashLandingCount`, () => {
      // 分析器提示（措辞）与卸载回执（要不要给撤销按钮）读同一个数。任一侧改用别的条件，
      // 这条就红——那是「说得出可放回、按钮却给不出放回」这类自相矛盾的唯一入口。
      const notice = analyzerDeleteNotice(c.report, "run-1");
      expect(notice.historyRestorable).toBe(trashLandingCount(c.report));
    });

    it(`「${c.name}」：可放回项数为 0 时提示不得承诺历史页放回`, () => {
      const notice = analyzerDeleteNotice(c.report, "run-1");
      if (trashLandingCount(c.report) === 0) {
        expect(notice.message).not.toMatch(/可在「历史」页/);
      } else {
        expect(notice.message).toMatch(/可在「历史」页/);
      }
    });
  }
});
