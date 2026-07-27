/**
 * 绝对路径 → `navPaths` 祖先链（大文件清单跳转的坐标翻译，U5）。
 *
 * 清单持有权威绝对路径，而树导航用的是「自根向下逐层的绝对路径数组」。本函数把前者翻译
 * 成后者：逐层在 `children` 里按 `path` 匹配下一段，累积**祖先**路径。
 *
 * 与 `Analyze.svelte` 的 `navPaths` 语义严格一致——**不含根、不含目标本身**（目标是所在层
 * 里的一行，不是一层）。故目标是根的直接子项时返回空数组，表示留在根层。
 */
import type { DirNode } from "./ipc";

/**
 * `target` 是否**严格**位于 `ancestor` 之下。
 *
 * 去掉 `ancestor` 的结尾 `/` 再补一个：补 `/` 保证是**目录边界**匹配（`/a/bc` 不会被当成
 * `/a/b` 的子项），去掉再补则让根为 `/` 的情形也成立（否则前缀成了 `//`）。
 * 额外要求 target 长于该前缀，故"等于祖先自身"一律为假——`/` 之下没有空名子项，
 * 根自身也就不会被误判成层内项（`ancestorPathsTo` 的第一道守卫依赖这一点）。
 */
function isUnder(target: string, ancestor: string): boolean {
  const prefix = `${ancestor.replace(/\/$/, "")}/`;
  return target.startsWith(prefix) && target.length > prefix.length;
}

/**
 * 求目标路径在树中的祖先链。
 *
 * 任一层匹配不到即返回 `null`，**绝不返回"最深能到的那一层"**（KD7/KTD8）：落在一个不是
 * 目标的层比不动更危险——用户会以为屏上就是那个 12 GB 文件所在处。
 *
 * 逐层用**路径前缀**匹配下一层，而不是把目标路径按 `/` 切成段逐段下降：节点路径不保证
 * 一段一层（如 `Library/Caches` 可能压成一个节点），按段走会在这种树上假失败。
 * TUI 侧同名翻译（`analyzer_ops.rs` 的 `resolve_nav_to_path`）用 `Path::starts_with` 走同一
 * 套判据，两面因此有**同一套失效契约**（R16）；各自都留了压缩路径的回归锚。
 * 显式循环而非递归，深链不爆栈；不改动传入的树（纯函数）。
 */
export function ancestorPathsTo(
  root: DirNode | null,
  target: string,
): string[] | null {
  // 目标须严格在根之下：根自身不是层内项，无落点。
  if (!root || !isUnder(target, root.path)) return null;

  const ancestors: string[] = [];
  let node = root;

  // 每轮在当前层找"就是目标"或"是目标祖先"的 child；找不到即整次失败。
  for (;;) {
    // 命中目标：它是所在层的一行，不入祖先链。
    if (node.children.some((c) => c.path === target)) return ancestors;

    const ancestor = node.children.find((c) => isUnder(target, c.path));
    // 中间层缺失，或"祖先"是个文件（不可下钻）→ 这条链在树里不成立。
    if (!ancestor || ancestor.is_file) return null;
    ancestors.push(ancestor.path);
    node = ancestor;
  }
}
