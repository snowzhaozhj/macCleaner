/**
 * 前端增量建树（analyzing 期的实时树）。
 *
 * 与后端 `IncrementalTreeBuilder`（`crates/core/src/tree_builder.rs`）**语义同源但结构不同**，
 * 这是刻意的（KTD3）：后端用 `路径 → children 索引链` 定位父节点，而前端要剪树
 * （`SkippedNoPermission` 撤销、删除后剪枝），一旦某层删掉元素，后续兄弟的索引整体前移、
 * 所有以该索引开头的链全部失效，之后到达的 entry 会被插到错误的父下。对象引用对同层增删免疫，
 * 故前端按 `Map<path, node>` 索引。**不要**把这两份实现说成"等价"——剪枝安全性本就不同。
 *
 * 职责边界：本模块只做**导航与展示**用的树。任何**判据性**能力——大文件阈值、safety 分类、
 * 跳过项剪枝的权威版本、删除授权——一律仍走 core 入口，不下移到 TS（见 `analyze.rs` 的
 * `large_files` 文档注释：同一能力经同一 core 入口，不各自实现）。
 */
import type { AnalyzeEntry, DirNode } from "./ipc";

/** 取路径的父目录。根（无父）返回 `null`。 */
function parentOf(path: string): string | null {
  const idx = path.lastIndexOf("/");
  // 没有 `/`，或 `/` 就在开头（父是根 `/`）时另行处理。
  if (idx < 0) return null;
  if (idx === 0) return path === "/" ? null : "/";
  return path.slice(0, idx);
}

/** 取路径最后一段作为显示名；根用整条路径。 */
function baseName(path: string): string {
  const idx = path.lastIndexOf("/");
  if (idx < 0 || path === "/") return path;
  return path.slice(idx + 1) || path;
}

/**
 * 增量树。持有根节点与「路径 → 节点」索引。
 *
 * 树本身是**普通对象**，不是 Svelte `$state`：`analyze ~` 可达百万节点，深代理的成本随被
 * 触碰的节点数永久累积（`sources` Map 只增不减）。更新靠调用方在 rAF 里递增一个 version
 * 信号触发重渲染（KTD2）。
 */
export class LiveTree {
  readonly root: DirNode;
  /** 路径 → 节点。目录与文件都登记，剪枝时才能整棵子树摘除。 */
  private readonly index = new Map<string, DirNode>();
  /** 父未到达的 entry，按父路径分组暂存，父到达后级联回填。 */
  private readonly orphans = new Map<string, AnalyzeEntry[]>();
  /** 已判定权限不足的路径：这些路径不得再被插入（skip 事件可能早于其 entry 到达）。 */
  private readonly skipped = new Set<string>();
  private fileCount = 0;

  /**
   * 两个遍历引擎都跳过根 entry 自身（`scanner.rs` 的 `path == root` continue、
   * `park_walk.rs` 交付的根是 size 0 占位），故根节点必须由前端合成，不能等它从流里来。
   */
  constructor(rootPath: string) {
    this.root = {
      path: rootPath,
      name: baseName(rootPath),
      size: 0,
      children: [],
      is_file: false,
    };
    this.index.set(rootPath, this.root);
  }

  /** 已并入的文件数。与后端 `Progress.file_count` 对账（KTD4）。 */
  get files(): number {
    return this.fileCount;
  }

  /** 按路径取节点，用于读当下的 size（标记汇总须取当下值而非标记时刻快照，R8）。 */
  nodeAt(path: string): DirNode | undefined {
    return this.index.get(path);
  }

  /**
   * 并入一批 entry。批内顺序即发现顺序；插入按路径键控，不依赖批边界与目录边界对齐。
   *
   * park 引擎保证父目录先于其子目录的批到达（`park_walk.rs` 的「先发批、后入队子目录」），
   * 但 `MC_WALK_ENGINE=jwalk` 无此保证，且批边界会与目录边界交错——故暂存回填是必需的兜底，
   * 不是死代码。
   */
  integrateBatch(entries: AnalyzeEntry[]): void {
    for (const entry of entries) {
      this.integrate(entry);
    }
  }

  private integrate(entry: AnalyzeEntry): void {
    // 跳过项及其后代一律不入树：skip 事件在 worker 线程发送，与 entry 无顺序保证，
    // 故两个方向都要幂等——先到 skip 时靠这道，后到 skip 时靠 removeSubtree（R10）。
    if (this.isUnderSkipped(entry.path)) return;
    // 同一路径重复到达是 upsert 而非累加：Entry 携带的是该 entry 自身的 size（一次性值），
    // 累加会让重放/重复投递把体积翻倍。
    if (this.index.has(entry.path)) return;

    const parentPath = parentOf(entry.path);
    if (parentPath === null) return;
    const parent = this.index.get(parentPath);
    if (!parent) {
      // 父未到达：暂存，父到达时级联回填。
      const pending = this.orphans.get(parentPath);
      if (pending) pending.push(entry);
      else this.orphans.set(parentPath, [entry]);
      return;
    }

    const node: DirNode = {
      path: entry.path,
      name: entry.name || baseName(entry.path),
      size: entry.is_file ? entry.size : 0,
      children: [],
      is_file: entry.is_file,
    };
    parent.children.push(node);
    this.index.set(node.path, node);
    if (entry.is_file) {
      this.fileCount += 1;
      this.propagateSize(parent, entry.size);
    }
    // 该节点到达可能解锁一串等待它的孤儿；用显式队列而非递归，深链不爆栈。
    this.drainOrphans(node.path);
  }

  /** 父到达后回填等待它的孤儿，并级联处理孤儿自身解锁的下一层。 */
  private drainOrphans(startPath: string): void {
    const queue = [startPath];
    while (queue.length > 0) {
      const path = queue.pop();
      if (path === undefined) break;
      const pending = this.orphans.get(path);
      if (!pending) continue;
      this.orphans.delete(path);
      for (const entry of pending) {
        // 复用 integrate：孤儿的父此刻已在 index 中，故不会再次入暂存。
        this.integrate(entry);
        if (!entry.is_file) queue.push(entry.path);
      }
    }
  }

  /** 把文件大小沿祖先链累加到根。 */
  private propagateSize(from: DirNode, size: number): void {
    let node: DirNode | undefined = from;
    while (node) {
      node.size += size;
      const parentPath = parentOf(node.path);
      node = parentPath === null ? undefined : this.index.get(parentPath);
    }
  }

  private isUnderSkipped(path: string): boolean {
    let current: string | null = path;
    while (current !== null) {
      if (this.skipped.has(current)) return true;
      current = parentOf(current);
    }
    return false;
  }

  /**
   * 标记一个路径为权限不足并把它连同后代从树上摘除，返回被摘掉的全部路径
   * （调用方据此撤销标记，R10）。
   *
   * 摘除后从保留 children 自底向上重算祖先大小——与后端 `prune_skipped` 同一做法，
   * 否则前端体积会与后端权威树漂移。
   */
  markSkipped(path: string): string[] {
    this.skipped.add(path);
    // 暂存里等待该路径的孤儿也要丢弃，否则父到达时又被填回来。
    this.orphans.delete(path);
    return this.removeSubtree(path);
  }

  /**
   * 按路径摘除子树，返回被摘掉的全部路径（含该路径自身）。不在树中则返回空数组。
   */
  removeSubtree(path: string): string[] {
    const node = this.index.get(path);
    if (!node) return [];
    const parentPath = parentOf(path);
    const parent = parentPath === null ? null : this.index.get(parentPath);
    if (parent) {
      parent.children = parent.children.filter((child) => child.path !== path);
    }

    // 收集整棵子树的路径并从 index 摘除；同时统计要回减的大小与文件数。
    const removed: string[] = [];
    let removedSize = 0;
    let removedFiles = 0;
    const stack = [node];
    while (stack.length > 0) {
      const current = stack.pop();
      if (!current) break;
      removed.push(current.path);
      this.index.delete(current.path);
      this.orphans.delete(current.path);
      if (current.is_file) {
        removedSize += current.size;
        removedFiles += 1;
      }
      stack.push(...current.children);
    }

    if (parent && removedSize > 0) this.propagateSize(parent, -removedSize);
    this.fileCount -= removedFiles;
    return removed;
  }
}
