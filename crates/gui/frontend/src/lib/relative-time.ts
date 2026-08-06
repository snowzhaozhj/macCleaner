/**
 * 相对时间格式化（A2）。
 *
 * **这是一份刻意的重复实现**：Rust 侧已有 `crates/cli/src/commands/history.rs` 的
 * `humanize_age`。另一选择是让命令返回预格式化字符串，但那会把展示层语义塞进 IPC——
 * 后端得知道"多久以前"该怎么说，且未来换文案要改 Rust。故选前端实现，代价是两处必须对齐。
 *
 * 对齐靠 `relative-time.test.ts` 的逐档用例表（照 `history.rs:88` 的 `humanize_age_buckets`
 * 先例）。若不对齐，同一条记录会出现 CLI 说「1 小时前」而 GUI 说「59 分钟前」——用户
 * 在两个界面看同一份账本，数字不一致比数字不精确更伤信任。
 *
 * 纯算术，不引时区/日历依赖（与 Rust 侧同一取舍，见 `HistoryEntry::timestamp` 的说明）。
 */

/**
 * 把「多少秒以前」换算成克制的中文相对时间。分档与 Rust `humanize_age` **逐字相同**：
 * 0–59 刚刚 / 60–3599 分钟 / 3600–86399 小时 / 其余 天。
 *
 * 负数（时钟回拨、账本时间戳在未来）按「刚刚」处理：与其显示「-3 分钟前」这种
 * 明显坏掉的字符串，不如给一个无害且不撒谎的表述。
 */
export function humanizeAge(secsAgo: number): string {
  const s = Math.max(0, Math.floor(secsAgo));
  if (s <= 59) return "刚刚";
  if (s <= 3599) return `${Math.floor(s / 60)} 分钟前`;
  if (s <= 86_399) return `${Math.floor(s / 3600)} 小时前`;
  return `${Math.floor(s / 86_400)} 天前`;
}

/**
 * 由账本的 Unix 秒时间戳算出相对时间。`now` 可注入，使测试不依赖真实时钟
 * （默认取当前时间）。
 */
export function relativeTime(timestamp: number, now: number = Date.now() / 1000): string {
  return humanizeAge(now - timestamp);
}
