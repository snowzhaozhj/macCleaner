/**
 * `appBundlePathOf` / `bundleRestoreVerdict` 的判读契约（U6 / R30 / AE18）。
 *
 * 为什么值得单测：这里是「一次卸载的撤销到底把应用还回来了没有」这句话的**唯一**产出点。
 * 逐项计数（已放回 N 项）在本体留在废纸篓、残留全放回时全对而结论全错，正是这些用例要钉住的
 * 那个误读。另一半是措辞纪律：回位只能说"包回到了原位置"，不能升级成"应用已完整恢复"——
 * inode 只证明容器身份，废纸篓里的 .app 被逐个删掉包内文件后放回同样报 restored。
 */
import { describe, it, expect } from "vitest";
import { appBundlePathOf, bundleRestoreVerdict } from "./bundle-restore";
import { CATEGORY_APP_BUNDLE } from "./categories";
import type { RestoreOutcome, RestoreReport, RestoreStatus } from "./ipc";

const BUNDLE = "/Applications/Safari.app";
const CACHE = "/Users/t/Library/Caches/com.apple.Safari";

function outcome(original: string, status: RestoreStatus, error: string | null = null): RestoreOutcome {
  return { original, trashed_to: `/Trash/${original}`, status, error };
}

function report(outcomes: RestoreOutcome[]): RestoreReport {
  return { outcomes, dry_run: false };
}

describe("appBundlePathOf（按分类锚点定位本体）", () => {
  it("命中分类常量的那一项即本体，与它在列表里的位置无关", () => {
    // 刻意把本体放在**第二**位：判读发生在删除之后，那时可信的只有项分类，
    // 「本体总在首项」这条位置契约不该被偷偷依赖。
    const items = [
      { path: CACHE, category: "应用残留 (Caches)" },
      { path: BUNDLE, category: CATEGORY_APP_BUNDLE },
    ];
    expect(appBundlePathOf(items)).toBe(BUNDLE);
  });

  it("没有本体项时给 null，而不是退回取首项", () => {
    // 退回取首项会让后续两个判断都建立在猜测上：可能对一条残留路径宣布"本体已回位"，
    // 也可能因此误藏一个仍在装的应用。null 走 fail-safe 分支。
    const items = [{ path: CACHE, category: "应用残留 (Caches)" }];
    expect(appBundlePathOf(items)).toBeNull();
  });

  it("分类串漂移（后端改了常量而前端没跟）表现为定位不到，不是定位错", () => {
    const items = [{ path: BUNDLE, category: "应用" }]; // 旧字面量
    expect(appBundlePathOf(items)).toBeNull();
  });
});

describe("bundleRestoreVerdict（本体是否回到原址）", () => {
  it("本体 restored → 回位，且措辞不越权声称应用已完整恢复", () => {
    const v = bundleRestoreVerdict(report([outcome(BUNDLE, "restored")]), BUNDLE);
    expect(v.state).toBe("restored");
    expect(v.message).toContain("已回到原址");
    // 极性断言：inode 只证明容器身份，不证明包内文件齐全。
    expect(v.message).not.toContain("完整恢复");
    expect(v.message).not.toContain("完全恢复");
  });

  it("本体 already_at_original → 同样算回位（inode 证明它此刻就在原址）", () => {
    const v = bundleRestoreVerdict(report([outcome(BUNDLE, "already_at_original")]), BUNDLE);
    expect(v.state).toBe("restored");
  });

  it("AE18 本体因原址被占跳过、残留全部放回 → 读出未回位，绝不出现回位表述", () => {
    // 这就是那个会被误读的形状：「已放回 1 项」全对，应用并没有回来。
    const r = report([
      outcome(CACHE, "restored"),
      outcome(BUNDLE, "skipped_target_occupied"),
    ]);
    const v = bundleRestoreVerdict(r, BUNDLE);
    expect(v.state).toBe("not_restored");
    expect(v.message).toContain("未回到原址");
    expect(v.message).toContain("原位置已被占用"); // 原因取 skipLabel，与其它消费面同一措辞出口
    expect(v.message).not.toContain("已回到原址（");
  });

  it("废纸篓中已无本体 → 未回位，且原因与「原址被占」不得互换", () => {
    const occupied = bundleRestoreVerdict(report([outcome(BUNDLE, "skipped_target_occupied")]), BUNDLE);
    const missing = bundleRestoreVerdict(report([outcome(BUNDLE, "skipped_trash_missing")]), BUNDLE);
    expect(missing.state).toBe("not_restored");
    // 两者物理相反（一个还在废纸篓、一个已经没了），措辞必须能区分。
    expect(missing.message).not.toBe(occupied.message);
    expect(missing.message).toContain("废纸篓中已无此项");
  });

  it("本体放回失败 → 未回位，原因取后端 error 原文而非「状态无法识别」", () => {
    // skipLabel 对 failed 只会给出"状态无法识别"，借用它会把一次真实失败说成不知道。
    const v = bundleRestoreVerdict(
      report([outcome(BUNDLE, "failed", "跨卷 rename 失败")]),
      BUNDLE,
    );
    expect(v.state).toBe("not_restored");
    expect(v.message).toContain("跨卷 rename 失败");
    expect(v.message).not.toContain("状态无法识别");
  });

  it("本体没被删掉（调用方传 null）→ 无话可说，不渲染判读", () => {
    // 用户取消勾选本体只删残留、或本体删除失败：应用从未离开原址，"是否回位"不成立。
    const v = bundleRestoreVerdict(report([outcome(CACHE, "restored")]), null);
    expect(v.state).toBe("not_applicable");
    expect(v.message).toBeNull();
  });

  it("放回结果里没有本体的记录 → 说不知道，不谎报仍在废纸篓", () => {
    const v = bundleRestoreVerdict(report([outcome(CACHE, "restored")]), BUNDLE);
    expect(v.state).toBe("unknown");
    expect(v.message).toContain("无法确认");
  });

  it("未来新增的未知状态落进 unknown，不被顺手归成未回位", () => {
    // 与 countRestore 同一纪律：不留 else 兜底。归成"未回位"会把一个可能相反的事实
    // （例如某种新的"已成功回到原址"）无声改写成失败结论。
    const v = bundleRestoreVerdict(
      report([outcome(BUNDLE, "restored_via_time_machine" as RestoreStatus)]),
      BUNDLE,
    );
    expect(v.state).toBe("unknown");
    expect(v.message).toContain("无法确认");
  });

  it("空撤销报告（run_id 未命中/无落点）→ 说不知道", () => {
    const v = bundleRestoreVerdict(report([]), BUNDLE);
    expect(v.state).toBe("unknown");
  });
});
