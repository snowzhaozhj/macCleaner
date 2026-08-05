/**
 * `LiveTree` 的单测。判据是「与后端权威树同源」——凡此处的行为与
 * `crates/core/src/tree_builder.rs` / `crates/gui/src/commands/analyze.rs` 的
 * `prune_skipped` 语义不一致，前后端两棵树就会静默分叉。
 */
import { describe, expect, it } from "vitest";

import type { AnalyzeEntry } from "./ipc";
import { LiveTree } from "./livetree";

function dir(path: string): AnalyzeEntry {
  const name = path.slice(path.lastIndexOf("/") + 1);
  return { name, path, size: 0, is_file: false };
}

function file(path: string, size: number): AnalyzeEntry {
  const name = path.slice(path.lastIndexOf("/") + 1);
  return { name, path, size, is_file: true };
}

describe("LiveTree 增量建树", () => {
  it("合成根节点：遍历引擎不交付根自身，根仍须存在且名称正确", () => {
    // scanner.rs 的 `path == root` continue、park_walk.rs 交付 size 0 的根占位，
    // 两个引擎都不给前端一个可用的根 entry——前端必须自己合成。
    const tree = new LiveTree("/Users/tester");
    expect(tree.root.path).toBe("/Users/tester");
    expect(tree.root.name).toBe("tester");
    expect(tree.root.is_file).toBe(false);
    expect(tree.root.children).toEqual([]);
  });

  it("按发现顺序插入，size 沿祖先链累加到根", () => {
    const tree = new LiveTree("/r");
    tree.integrateBatch([dir("/r/a"), file("/r/a/f1", 100), file("/r/a/f2", 50)]);

    expect(tree.root.size).toBe(150);
    expect(tree.nodeAt("/r/a")?.size).toBe(150);
    expect(tree.files).toBe(2);
  });

  it("子先于父到达时树形仍正确，父到达后级联回填", () => {
    // park 引擎保证父先于子，但 MC_WALK_ENGINE=jwalk 无此保证，且批边界与目录边界交错。
    // 暂存回填是必需的兜底，不是死代码——故这条不因默认引擎有序而省略。
    const tree = new LiveTree("/r");
    tree.integrateBatch([file("/r/a/b/deep.bin", 700), dir("/r/a/b"), dir("/r/a")]);

    expect(tree.nodeAt("/r/a/b/deep.bin")?.size).toBe(700);
    expect(tree.nodeAt("/r/a/b")?.size).toBe(700);
    expect(tree.nodeAt("/r/a")?.size).toBe(700);
    expect(tree.root.size).toBe(700);
    expect(tree.files).toBe(1);
  });

  it("同一路径重复到达是 upsert 而非累加，体积不翻倍", () => {
    // Entry 携带的是该 entry 自身的 size（一次性值），不是增量。累加会让重放翻倍。
    const tree = new LiveTree("/r");
    tree.integrateBatch([dir("/r/a"), file("/r/a/f1", 100)]);
    tree.integrateBatch([file("/r/a/f1", 100)]);

    expect(tree.root.size).toBe(100);
    expect(tree.files).toBe(1);
    expect(tree.nodeAt("/r/a")?.children).toHaveLength(1);
  });

  it("压缩路径（一段不等于一层）下父定位正确", () => {
    // 节点路径不保证一段一层：navpath.ts 为此不按 `/` 切段。建树同理——按 parentOf 定位，
    // 中间层缺失时进暂存而非误插到根下。
    const tree = new LiveTree("/r");
    tree.integrateBatch([dir("/r/Library/Caches"), file("/r/Library/Caches/x", 10)]);

    // /r/Library 从未到达，故 /r/Library/Caches 应留在暂存，不挂到根下。
    expect(tree.root.children).toHaveLength(0);
    expect(tree.nodeAt("/r/Library/Caches")).toBeUndefined();

    // 中间层到达后整链回填。
    tree.integrateBatch([dir("/r/Library")]);
    expect(tree.nodeAt("/r/Library/Caches/x")?.size).toBe(10);
    expect(tree.root.size).toBe(10);
  });

  it("深链（数百层）不栈溢出", () => {
    // 显式队列/循环而非递归。倒序喂入以强制走满暂存回填路径。
    const depth = 500;
    const entries: AnalyzeEntry[] = [];
    let path = "/r";
    for (let i = 0; i < depth; i += 1) {
      path = `${path}/d${i}`;
      entries.push(dir(path));
    }
    entries.push(file(`${path}/leaf`, 42));

    const tree = new LiveTree("/r");
    tree.integrateBatch([...entries].reverse());

    expect(tree.nodeAt(`${path}/leaf`)?.size).toBe(42);
    expect(tree.root.size).toBe(42);
  });

  it("摘除子树后祖先 size 自底向上重算正确", () => {
    const tree = new LiveTree("/r");
    tree.integrateBatch([
      dir("/r/a"),
      file("/r/a/keep", 100),
      dir("/r/a/sub"),
      file("/r/a/sub/gone", 900),
    ]);
    expect(tree.root.size).toBe(1000);

    const removed = tree.removeSubtree("/r/a/sub");

    expect(removed).toEqual(expect.arrayContaining(["/r/a/sub", "/r/a/sub/gone"]));
    expect(tree.root.size).toBe(100);
    expect(tree.nodeAt("/r/a")?.size).toBe(100);
    expect(tree.nodeAt("/r/a/sub/gone")).toBeUndefined();
    expect(tree.files).toBe(1);
  });

  it("markSkipped 返回被摘掉的全部路径，供调用方撤销标记", () => {
    // R10：跳过项及其后代必须从标记集撤销，调用方需要这份路径清单才能做到。
    const tree = new LiveTree("/r");
    tree.integrateBatch([dir("/r/Mail"), file("/r/Mail/partial", 320)]);

    const removed = tree.markSkipped("/r/Mail");

    expect(removed).toEqual(expect.arrayContaining(["/r/Mail", "/r/Mail/partial"]));
    expect(tree.root.size).toBe(0);
    expect(tree.nodeAt("/r/Mail")).toBeUndefined();
  });

  it("skip 早于该路径的 entry 到达时，该路径及后代不进入树", () => {
    // skip 回调在 park worker 线程发送，与 on_entry 无顺序保证——两个方向都要幂等。
    const tree = new LiveTree("/r");
    expect(tree.markSkipped("/r/Mail")).toEqual([]);

    tree.integrateBatch([dir("/r/Mail"), file("/r/Mail/late", 500), dir("/r/ok")]);

    expect(tree.nodeAt("/r/Mail")).toBeUndefined();
    expect(tree.nodeAt("/r/Mail/late")).toBeUndefined();
    expect(tree.nodeAt("/r/ok")).toBeDefined();
    expect(tree.root.size).toBe(0);
    expect(tree.files).toBe(0);
  });

  it("skip 后其暂存中的孤儿被丢弃，不会在父到达时被填回", () => {
    const tree = new LiveTree("/r");
    // 孤儿：父 /r/Mail 尚未到达。
    tree.integrateBatch([file("/r/Mail/orphan", 200)]);
    tree.markSkipped("/r/Mail");
    // 父此刻到达：若暂存未清，orphan 会被回填进一个本该不可见的目录。
    tree.integrateBatch([dir("/r/Mail")]);

    expect(tree.nodeAt("/r/Mail/orphan")).toBeUndefined();
    expect(tree.root.size).toBe(0);
  });

  it("对账探针：前端 files 与 root.size 须与同一批 entry 的整数和恒等", () => {
    // KTD4：Progress 携带后端权威树的当前根 size 与文件数，两边都是同一批整数的和，
    // 不设容差。这条测试是那条判据在前端一侧的锚。
    const tree = new LiveTree("/r");
    const entries: AnalyzeEntry[] = [dir("/r/a"), dir("/r/b")];
    let expectedSize = 0;
    for (let i = 0; i < 50; i += 1) {
      const size = i * 7 + 1;
      entries.push(file(`/r/${i % 2 === 0 ? "a" : "b"}/f${i}`, size));
      expectedSize += size;
    }
    tree.integrateBatch(entries);

    expect(tree.files).toBe(50);
    expect(tree.root.size).toBe(expectedSize);
  });

  it("不在树中的路径摘除是 no-op，不抛错", () => {
    const tree = new LiveTree("/r");
    tree.integrateBatch([dir("/r/a")]);
    expect(tree.removeSubtree("/r/nope")).toEqual([]);
    expect(tree.root.children).toHaveLength(1);
  });
});
