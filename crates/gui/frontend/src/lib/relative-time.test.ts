/**
 * `relative-time.ts` 的分档契约（A2）。
 *
 * 用例表**逐档对齐** `crates/cli/src/commands/history.rs` 的 `humanize_age_buckets`——
 * 这是两份实现唯一的对齐机制。加一档、改一个边界，两边都要改，且这里必须同步。
 */
import { describe, it, expect } from "vitest";
import { humanizeAge, relativeTime } from "./relative-time";

describe("humanizeAge（与 Rust humanize_age 逐档对齐）", () => {
  // 这张表与 history.rs:88 的 humanize_age_buckets 一一对应。
  const cases: [number, string][] = [
    [0, "刚刚"],
    [59, "刚刚"],
    [60, "1 分钟前"],
    [3599, "59 分钟前"],
    [3600, "1 小时前"],
    [86_400, "1 天前"],
    [200_000, "2 天前"],
  ];

  for (const [secs, expected] of cases) {
    it(`${secs} 秒前 → ${expected}`, () => {
      expect(humanizeAge(secs)).toBe(expected);
    });
  }

  it("每个分档的两侧边界都不串档", () => {
    // 边界是这类分档函数唯一容易错的地方，逐个钉住。
    expect(humanizeAge(59)).toBe("刚刚");
    expect(humanizeAge(60)).toBe("1 分钟前");
    expect(humanizeAge(3599)).toBe("59 分钟前");
    expect(humanizeAge(3600)).toBe("1 小时前");
    expect(humanizeAge(86_399)).toBe("23 小时前");
    expect(humanizeAge(86_400)).toBe("1 天前");
  });

  it("时钟回拨/未来时间戳按「刚刚」处理，不显示负数", () => {
    // 与其给出「-3 分钟前」这种明显坏掉的串，不如给一个无害且不撒谎的表述。
    expect(humanizeAge(-1)).toBe("刚刚");
    expect(humanizeAge(-99_999)).toBe("刚刚");
  });

  it("小数秒向下取整，不产生「1.5 分钟前」", () => {
    expect(humanizeAge(90.9)).toBe("1 分钟前");
  });
});

describe("relativeTime（由账本时间戳换算）", () => {
  it("按注入的 now 计算，不依赖真实时钟", () => {
    // now 可注入是这个函数存在的理由：否则测试要么依赖真实时间、要么得 mock 全局 Date。
    expect(relativeTime(1_000_000, 1_000_000)).toBe("刚刚");
    expect(relativeTime(1_000_000, 1_003_600)).toBe("1 小时前");
    expect(relativeTime(1_000_000, 1_000_000 + 86_400 * 3)).toBe("3 天前");
  });

  it("账本时间戳晚于 now（时钟漂移）不产生负数文案", () => {
    expect(relativeTime(2_000_000, 1_000_000)).toBe("刚刚");
  });
});
