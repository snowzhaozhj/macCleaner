/**
 * 大文件阈值漂移守卫。
 *
 * 「大文件」阈值的单一真源在 core（`DEFAULT_LARGE_FILE_THRESHOLD`）：CLI 与 TUI 直接引用它，
 * 而 GUI 前端隔着 IPC 引用不到 Rust 常量。行内高亮又必须在**普通浏览时**就着色，那时
 * `large_files` 命令（惰性、展开才调）还没提供任何阈值——所以前端只能持有自己的常量。
 *
 * 于是用静态解析把两侧钉死：改 core 而没同步前端即红。姿势沿用 `e2e/contract.test.ts`
 * （它同样解析 Rust 源文件来守卫 IPC 契约），跑在 vitest（Node，fs 读取）。
 */
import { describe, it, expect } from "vitest";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const largeFilesRs = fileURLToPath(
  new URL("../../../../core/src/large_files.rs", import.meta.url),
);
const analyzeSvelte = fileURLToPath(
  new URL("../routes/Analyze.svelte", import.meta.url),
);

/** 求值一个仅含数字、`*`、`+` 的字面算式（不接受任意表达式）。 */
function evalLiteralProduct(expr: string): number | null {
  const cleaned = expr.replace(/_/g, "").trim();
  if (!/^[0-9 *+]+$/.test(cleaned)) return null;
  return cleaned
    .split("+")
    .map((term) =>
      term
        .split("*")
        .map((n) => Number(n.trim()))
        .reduce((a, b) => a * b, 1),
    )
    .reduce((a, b) => a + b, 0);
}

/** 从 core 源码解析 `DEFAULT_LARGE_FILE_THRESHOLD`。 */
export function parseCoreThreshold(src: string): number | null {
  const m = src.match(
    /pub const DEFAULT_LARGE_FILE_THRESHOLD:\s*u64\s*=\s*([0-9_ *+]+);/,
  );
  return m ? evalLiteralProduct(m[1]) : null;
}

/** 从 Analyze.svelte 解析行内高亮用的 `LARGE_FILE`。 */
export function parseFrontendThreshold(src: string): number | null {
  const m = src.match(/const LARGE_FILE\s*=\s*([0-9_ *+]+);/);
  return m ? evalLiteralProduct(m[1]) : null;
}

describe("大文件阈值单一真源", () => {
  it("两侧解析器都能取出字面值，取不到时诚实返回 null", () => {
    expect(
      parseCoreThreshold(
        "pub const DEFAULT_LARGE_FILE_THRESHOLD: u64 = 100 * 1024 * 1024;",
      ),
    ).toBe(104_857_600);
    expect(parseFrontendThreshold("  const LARGE_FILE = 100 * 1024 * 1024;")).toBe(
      104_857_600,
    );
    // 负向自证：解析失败返回 null，而不是静默给出一个错的数字让断言假绿。
    expect(parseCoreThreshold("pub const SOMETHING_ELSE: u64 = 1;")).toBeNull();
    expect(parseFrontendThreshold("const OTHER = 1;")).toBeNull();
  });

  it("前端行内高亮阈值与 core 常量一致", () => {
    const core = parseCoreThreshold(readFileSync(largeFilesRs, "utf8"));
    const frontend = parseFrontendThreshold(readFileSync(analyzeSvelte, "utf8"));
    // 两侧都必须解析成功——任一为 null 说明常量被改名/挪走，守卫已失效，应当红。
    expect(core, "core 的 DEFAULT_LARGE_FILE_THRESHOLD 未解析到").not.toBeNull();
    expect(frontend, "Analyze.svelte 的 LARGE_FILE 未解析到").not.toBeNull();
    expect(frontend).toBe(core);
  });
});
