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
 * 求目标路径在树中的祖先链。
 *
 * 任一层匹配不到即返回 `null`，**绝不返回"最深能到的那一层"**（KD7/KTD8）：落在一个不是
 * 目标的层比不动更危险——用户会以为屏上就是那个 12 GB 文件所在处。
 *
 * 逐层用**路径前缀**匹配下一层，而不是把目标路径按 `/` 切成段逐段下降：节点路径不保证
 * 一段一层（如 `Library/Caches` 可能压成一个节点），按段走会在这种树上假失败。
 * 显式循环而非递归，深链不爆栈；不改动传入的树（纯函数）。
 */
export function ancestorPathsTo(
  root: DirNode | null,
  target: string,
): string[] | null {
  if (!root) return null;
  // 目标须严格在根之下：根自身不是层内项，无落点。
  if (target === root.path) return null;
  if (!target.startsWith(`${root.path.replace(/\/$/, "")}/`)) return null;

  const ancestors: string[] = [];
  let node = root;

  // 每轮在当前层找"就是目标"或"是目标祖先"的 child；找不到即整次失败。
  for (;;) {
    const hit = node.children.find((c) => c.path === target);
    // 命中目标：它是所在层的一行，不入祖先链。
    if (hit) return ancestors;

    const ancestor = node.children.find((c) =>
      target.startsWith(`${c.path.replace(/\/$/, "")}/`),
    );
    // 中间层缺失，或"祖先"是个文件（不可下钻）→ 这条链在树里不成立。
    if (!ancestor || ancestor.is_file) return null;
    ancestors.push(ancestor.path);
    node = ancestor;
  }
}
