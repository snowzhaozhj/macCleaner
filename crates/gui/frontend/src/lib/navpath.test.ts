/**
 * `ancestorPathsTo` 的单测（U5）：清单绝对路径 → 树导航坐标。
 *
 * 这条翻译是 GUI 跳转的地基，故把「命中 / 中间层缺失 / 不在树中 / 深链」四类钉死。
 * 契约里最容易写错的是**边界语义**：返回的链不含根、也不含目标本身（目标是所在层的一行，
 * 不是一层），故根的直接子项返回空数组而非 `null`——空数组表示"留在根层"，`null` 表示失败。
 */
import { describe, it, expect } from "vitest";
import { ancestorPathsTo } from "./navpath";
import type { DirNode } from "./ipc";

function file(path: string, size: number): DirNode {
  return {
    path,
    name: path.split("/").pop() ?? path,
    size,
    children: [],
    is_file: true,
  };
}

function dir(path: string, children: DirNode[]): DirNode {
  return {
    path,
    name: path.split("/").pop() ?? path,
    size: children.reduce((s, c) => s + c.size, 0),
    children,
    is_file: false,
  };
}

/** /home 下：small.bin、Library/Containers/Docker/Docker.raw */
function tree(): DirNode {
  return dir("/home", [
    file("/home/small.bin", 10),
    dir("/home/Library", [
      dir("/home/Library/Containers", [
        dir("/home/Library/Containers/Docker", [
          file("/home/Library/Containers/Docker/Docker.raw", 12_000_000_000),
        ]),
      ]),
    ]),
  ]);
}

describe("ancestorPathsTo", () => {
  it("深层文件返回自根向下的祖先链，不含根与目标本身", () => {
    expect(
      ancestorPathsTo(tree(), "/home/Library/Containers/Docker/Docker.raw"),
    ).toEqual([
      "/home/Library",
      "/home/Library/Containers",
      "/home/Library/Containers/Docker",
    ]);
  });

  it("目标是根的直接子项时返回空数组（留在根层）", () => {
    expect(ancestorPathsTo(tree(), "/home/small.bin")).toEqual([]);
  });

  it("目标是目录时同样能解析（清单只含文件，但函数不该对目录报错）", () => {
    expect(ancestorPathsTo(tree(), "/home/Library/Containers")).toEqual([
      "/home/Library",
    ]);
  });

  it("中间层缺失 → null，不返回部分链", () => {
    // Library 存在，但其下没有 Gone 这一层
    expect(
      ancestorPathsTo(tree(), "/home/Library/Gone/Docker.raw"),
    ).toBeNull();
  });

  it("目标完全不在树中 → null", () => {
    expect(ancestorPathsTo(tree(), "/other/x.bin")).toBeNull();
    expect(ancestorPathsTo(tree(), "/home/nope.bin")).toBeNull();
  });

  it("根自身不是层内项 → null", () => {
    expect(ancestorPathsTo(tree(), "/home")).toBeNull();
  });

  it("中间层是文件（不可下钻）→ null", () => {
    expect(ancestorPathsTo(tree(), "/home/small.bin/deeper")).toBeNull();
  });

  it("树为 null → null（尚未分析时不得抛错）", () => {
    expect(ancestorPathsTo(null, "/home/small.bin")).toBeNull();
  });

  it("深链（500 层）能解析且不爆栈", () => {
    let leafPath = "/home";
    const segments: string[] = [];
    for (let i = 0; i < 500; i++) {
      leafPath = `${leafPath}/d${i}`;
      segments.push(leafPath);
    }
    const target = `${leafPath}/leaf`;
    let node: DirNode = file(target, 7);
    for (const p of [...segments].reverse()) {
      node = dir(p, [node]);
    }
    const root = dir("/home", [node]);

    const got = ancestorPathsTo(root, target);
    expect(got).not.toBeNull();
    expect(got).toHaveLength(500);
    expect(got?.[0]).toBe("/home/d0");
    expect(got?.[499]).toBe(leafPath);
  });

  it("节点路径压缩多段时仍能解析（一段≠一层）", () => {
    // 真实树里 `Library/Caches` 可能是**一个**节点（中间目录只有一个子项时被压掉）。
    // 按 `/` 切段逐段下降会在这种树上假失败——回归锚：这正是初版实现踩的坑。
    // TUI 侧有一条同形状的锚（`resolves_through_compressed_path_nodes`），两面成对（R16）。
    const compressed = dir("/home", [
      dir("/home/Library/Caches", [file("/home/Library/Caches/big.bin", 900)]),
    ]);
    expect(ancestorPathsTo(compressed, "/home/Library/Caches/big.bin")).toEqual([
      "/home/Library/Caches",
    ]);
    expect(ancestorPathsTo(compressed, "/home/Library/Caches")).toEqual([]);
  });

  it("根为 / 或带尾斜杠时，目标等于根仍返回 null、直接子项仍返回空数组", () => {
    // 「严格在根之下」这道守卫落在 isUnder 的长度判断上（前缀相等不算在其下）。
    // 根为 `/` 是最容易漏的形状：拼前缀时若不先去掉尾斜杠会得到 `//`，一切都匹配不上；
    // 若只做 startsWith 又会让 target === root 通过，把根本身当成层内项。
    const slashRoot = dir("/", [file("/big.bin", 900)]);
    expect(ancestorPathsTo(slashRoot, "/")).toBeNull();
    expect(ancestorPathsTo(slashRoot, "/big.bin")).toEqual([]);

    const trailing = dir("/home/", [file("/home/big.bin", 900)]);
    expect(ancestorPathsTo(trailing, "/home/")).toBeNull();
    expect(ancestorPathsTo(trailing, "/home/big.bin")).toEqual([]);
  });

  it("目录边界匹配：/a/bc 不被当成 /a/b 的子项", () => {
    // 前缀匹配必须补 `/` 到目录边界，否则同名前缀的兄弟目录会被误认作祖先，
    // 跳转会落进一个错误的层。
    const t = dir("/home", [
      dir("/home/b", [file("/home/b/x.bin", 10)]),
      file("/home/bc.bin", 900),
    ]);
    expect(ancestorPathsTo(t, "/home/bc.bin")).toEqual([]);
    expect(ancestorPathsTo(t, "/home/b/x.bin")).toEqual(["/home/b"]);
  });

  it("不改动传入的树（纯函数）", () => {
    const t = tree();
    const before = JSON.stringify(t);
    ancestorPathsTo(t, "/home/Library/Containers/Docker/Docker.raw");
    expect(JSON.stringify(t)).toBe(before);
  });
});
