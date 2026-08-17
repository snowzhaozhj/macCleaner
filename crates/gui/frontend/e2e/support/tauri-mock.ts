/**
 * Tauri IPC 边界 mock（U1 / KTD1 / KTD2）。
 *
 * 通过 `page.addInitScript` 在 app bootstrap 前把假的 `window.__TAURI_INTERNALS__` 装入页面：
 * `@tauri-apps/api` v2 的 `invoke` 经 `__TAURI_INTERNALS__.invoke(cmd, args)` 路由，`Channel`
 * 构造时调 `__TAURI_INTERNALS__.transformCallback`——两者都被我们接管。流式命令直接调
 * `args.onEvent.onmessage(evt)` 回放事件流（app 在 invoke 前已 `channel.onmessage = onEvent`，
 * 故该 handler 已就位）。真实后端/真实删除一概不走（本轮范围）。
 *
 * 设计要点：
 * - handler spec 是**纯数据**（events/result/error/pending/deferred/sequence），可经 addInitScript
 *   序列化注入；deferred 由 releaseDeferred 精确释放，sequence 按调用次序消费。
 * - 每次 invoke 记入 `window.__TAURI_MOCK__.calls`（Channel 参数脱敏为 "[Channel]"），供测试
 *   断言「按钮触发了正确命令 + 正确参数」（R3）。
 * - **未注册命令 reject 并带诊断**（计划 U1 契约）：漏 mock 的调用暴露为清晰失败，而非静默 undefined。
 * - 协作式取消：`pending:true` 的 spec 返回悬挂 Promise；`cancel_scan` 被调用时 reject 所有悬挂项，
 *   模拟真实 scan_clean/analyze 在取消时抛错（Clean/Analyze 组件 catch 后回到 results/ready）。
 */
import type { Page } from "@playwright/test";
import type {
  AnalyzeEvent,
  AnalyzeOutcome,
  AppInfo,
  CleanResponse,
  FdaStatus,
  HistoryListing,
  ProbeEntry,
  LargeFileReport,
  NodeAttribution,
  PathSafety,
  ProbeSummary,
  ProgressEvent,
  RestoreReport,
  ScanResult,
} from "../../src/lib/ipc";

/**
 * 已封装 Tauri 命令的返回类型。命令集合仍由 `contract.test.ts` 从 Rust 注册表与 `ipc.ts`
 * 交叉校验；这里仅约束 e2e 夹具的返回形状，避免命令返回类型变化后 `result: unknown`
 * 让所有旧夹具继续通过类型检查。
 */
type CommandResultMap = {
  scan_clean: ScanResult;
  clean: CleanResponse;
  cancel_scan: void | null;
  scan_purge: ScanResult;
  purge: CleanResponse;
  scan_uninstall: AppInfo[];
  resolve_leftovers: ScanResult;
  // 卸载与 clean/purge/orphans 同形回 CleanResponse（report + run_id 撤销锚点，U6/KTD6）。
  uninstall: CleanResponse;
  analyze: AnalyzeOutcome;
  cancel_analyze: boolean;
  classify_marked: PathSafety[];
  attribute_nodes: NodeAttribution[];
  large_files: LargeFileReport;
  // 分析器删除同样回 CleanResponse（U7/KTD6）：run_id 是历史页放回的锚点，但**不用于**
  // 就地撤销——分析器回执只给一句指向历史页的事实提示（R21）。
  delete_marked: CleanResponse;
  scan_orphans: ScanResult;
  clean_orphans: CleanResponse;
  check_fda: FdaStatus;
  open_fda_settings: void | null;
  open_trash: void | null;
  undo: RestoreReport;
  reveal_in_finder: void | null;
  list_history: HistoryListing;
  probe_run: ProbeSummary;
  probe_runs: ProbeEntry[];
  "plugin:dialog|open": string | null;
  "plugin:path|resolve_directory": string;
};

type CommandEventMap = {
  scan_clean: ProgressEvent;
  clean: ProgressEvent;
  scan_purge: ProgressEvent;
  purge: ProgressEvent;
  uninstall: ProgressEvent;
  analyze: AnalyzeEvent;
  delete_marked: ProgressEvent;
  clean_orphans: ProgressEvent;
};

/** 一条命令的 mock 行为（纯数据，可序列化注入）。 */
export type HandlerSpec<Result = unknown, Event = unknown> = {
  /**
   * 依次经 Channel.onmessage 回放的事件流（ProgressEvent / AnalyzeEvent 形状）。
   *
   * 序列中可含**事件门** `{ __gate: "<id>" }`：投递到门即停，测试用 `releaseGate` 放行下一段。
   * 没有门时全部事件在 invoke 返回前同步投完，故「中间态」不存在——测 analyzing 期可导航
   * 必须能停在中途。
   */
  events?: Event[];
  /** invoke resolve 的最终值（如 ScanResult / CleanResponse / AnalyzeOutcome / FdaStatus）。 */
  result?: Result;
  /** 置位则 invoke reject（Error(message)），模拟命令层失败（区别于流内的 Error 事件）。 */
  error?: string;
  /** 置位则 invoke 返回悬挂 Promise，直到 cancel_scan 到来才 reject（取消测试用）。 */
  pending?: boolean;
  /**
   * 置位则本次调用保持悬挂，直到测试用 `releaseDeferred` 精确释放该 id。
   * 与 `pending` 的取消语义分开，专用于可重复的异步竞态回归。
   */
  deferred?: string;
  /**
   * 同一命令逐次调用的确定性行为；耗尽后明确 reject，避免意外调用复用最后结果。
   * sequence 子项不能再嵌套 sequence。
   */
  sequence?: Omit<HandlerSpec<Result, Event>, "sequence">[];
};

/** 事件门标记：放在 `events` 序列中，投递到此即暂停。 */
export type EventGate = { __gate: string };

type KnownCommand = keyof CommandResultMap;
type EventFor<Command extends KnownCommand> = Command extends keyof CommandEventMap
  ? CommandEventMap[Command] | EventGate
  : EventGate;

type HandlerFor<Command extends KnownCommand> = HandlerSpec<
  CommandResultMap[Command],
  EventFor<Command>
>;

/** 构造一个事件门。 */
export function gate(id: string): EventGate {
  return { __gate: id };
}

export type Handlers = {
  [Command in KnownCommand]?: HandlerFor<Command>;
};

/** 一条被记录的 invoke 调用（Channel 参数已脱敏）。 */
export type RecordedCall = { cmd: string; args: Record<string, unknown> };

type PendingSlot = { resolve: (value: unknown) => void; reject: (error: unknown) => void };
type DeferredSlot = PendingSlot & { result: unknown; error?: string };
/** 一条被门暂停的事件流：剩余事件 + 它的 channel handler。 */
type GateSlot = { remaining: unknown[]; onmessage: (e: unknown) => void };
/** 留存的 channel 句柄，供测试在 invoke 返回后继续向它推事件。 */
type ChannelSlot = { cmd: string; invocation: number; onmessage: (e: unknown) => void };
type TauriMockState = {
  handlers: Handlers;
  calls: RecordedCall[];
  pending: PendingSlot[];
  invocationCounts: Record<string, number>;
  deferred: Record<string, DeferredSlot>;
  gates: Record<string, GateSlot>;
  channels: ChannelSlot[];
};

/**
 * 安装 mock。必须在 `page.goto` 之前调用（addInitScript 在页面脚本前运行）。
 * `handlers` 应含被测流程启动即会触发的命令默认值（如 check_fda），否则 app 挂载即报未注册。
 */
export async function installTauriMock(page: Page, handlers: Handlers): Promise<void> {
  await page.addInitScript((initial: Handlers) => {
    const w = window as unknown as {
      __TAURI_MOCK__: TauriMockState;
      __TAURI_INTERNALS__: unknown;
    };
    const mock: TauriMockState = {
      handlers: initial || {},
      calls: [],
      pending: [],
      invocationCounts: {},
      deferred: {},
      gates: {},
      channels: [],
    };
    w.__TAURI_MOCK__ = mock;

    let cbId = 0;
    w.__TAURI_INTERNALS__ = {
      // Channel 构造会调它拿一个回调 id；我们用不到真实回传（直接驱动 onmessage），返回自增 id 即可。
      transformCallback(_cb: unknown) {
        cbId += 1;
        return cbId;
      },
      async invoke(cmd: string, args: Record<string, unknown> | undefined) {
        const a = args || {};
        const recorded: Record<string, unknown> = {};
        for (const k of Object.keys(a)) {
          const v = a[k];
          const isChannel = k === "onEvent" || (!!v && typeof v === "object" && "onmessage" in (v as object));
          recorded[k] = isChannel ? "[Channel]" : v;
        }
        mock.calls.push({ cmd, args: recorded });

        const handler = mock.handlers[cmd as KnownCommand];
        if (!handler) throw new Error(`Unmocked command: ${cmd}`);
        const invocation = mock.invocationCounts[cmd] ?? 0;
        mock.invocationCounts[cmd] = invocation + 1;
        const spec = handler.sequence
          ? handler.sequence[invocation]
          : handler;
        if (!spec) throw new Error(`Mock sequence exhausted: ${cmd} invocation ${invocation + 1}`);

        if (spec.events) {
          const ch = a.onEvent as { onmessage?: (e: unknown) => void } | undefined;
          if (ch && typeof ch.onmessage === "function") {
            const onmessage = ch.onmessage.bind(ch);
            // 留存句柄：测试可在 invoke 返回后继续推事件（测上一轮迟到批次污染本轮的唯一途径）。
            mock.channels.push({ cmd, invocation, onmessage });
            // 逐条投递，遇门即停并把剩余事件挂到该门上。
            const queue = spec.events.slice();
            while (queue.length > 0) {
              const evt = queue.shift();
              const gateId =
                evt && typeof evt === "object" && "__gate" in (evt as object)
                  ? String((evt as { __gate: unknown }).__gate)
                  : null;
              if (gateId !== null) {
                if (mock.gates[gateId]) {
                  throw new Error(`Duplicate gate id: ${gateId}`);
                }
                mock.gates[gateId] = { remaining: queue.slice(), onmessage };
                break;
              }
              onmessage(evt);
            }
          }
        }

        // 取消：reject 所有悬挂的 pending 操作（模拟协作式取消致 scan/analyze 抛错）。
        if (cmd === "cancel_scan") {
          const waiting = mock.pending.splice(0);
          for (const p of waiting) p.reject(new Error("cancelled"));
        }

        if (spec.deferred) {
          if (mock.deferred[spec.deferred]) {
            throw new Error(`Duplicate deferred id: ${spec.deferred}`);
          }
          return await new Promise((resolve, reject) => {
            mock.deferred[spec.deferred!] = {
              resolve,
              reject,
              result: spec.result,
              error: spec.error,
            };
          });
        }
        if (spec.error) throw new Error(spec.error);
        if (spec.pending) {
          return await new Promise((resolve, reject) => mock.pending.push({ resolve, reject }));
        }
        return spec.result;
      },
    };
  }, handlers);
}

/**
 * 释放一个已进入 invoke 的 deferred 行为。默认使用 spec 中预置的 result/error；
 * id 不存在时明确失败，使测试不会靠时序侥幸通过。
 */
export async function releaseDeferred(page: Page, id: string): Promise<void> {
  await page.evaluate((deferredId) => {
    const w = window as unknown as { __TAURI_MOCK__?: TauriMockState };
    const mock = w.__TAURI_MOCK__;
    const slot = mock?.deferred[deferredId];
    if (!slot) throw new Error(`Deferred mock is not waiting: ${deferredId}`);
    delete mock.deferred[deferredId];
    if (slot.error) slot.reject(new Error(slot.error));
    else slot.resolve(slot.result);
  }, id);
}

/**
 * 在**同一个微任务批次内**先放行事件门、紧接着释放 deferred。
 *
 * 为什么需要它：`releaseGate` 与 `releaseDeferred` 是两次 `page.evaluate` 往返，其间浏览器
 * 已经跑过若干帧，rAF 提交必然完成。于是「取消时是否保留未跨帧提交的批次」这条护栏
 * 无法被压迫——撤销实现后测试依旧绿（本仓亲历的假绿）。本函数把两个动作放进一次 evaluate，
 * 事件投递与 promise resolve 之间不给 rAF 任何机会，才真正复现那个窗口。
 */
export async function releaseGateThenDeferred(
  page: Page,
  gateId: string,
  deferredId: string,
): Promise<void> {
  await page.evaluate(
    ({ gateId: g, deferredId: d }) => {
      const w = window as unknown as { __TAURI_MOCK__?: TauriMockState };
      const mock = w.__TAURI_MOCK__;
      if (!mock) throw new Error("Tauri mock is not installed");
      const gateSlot = mock.gates[g];
      if (!gateSlot) throw new Error(`Event gate is not waiting: ${g}`);
      delete mock.gates[g];
      const queue = gateSlot.remaining.slice();
      while (queue.length > 0) {
        const evt = queue.shift();
        const nextGate =
          evt && typeof evt === "object" && "__gate" in (evt as object)
            ? String((evt as { __gate: unknown }).__gate)
            : null;
        if (nextGate !== null) {
          mock.gates[nextGate] = { remaining: queue.slice(), onmessage: gateSlot.onmessage };
          break;
        }
        gateSlot.onmessage(evt);
      }
      const deferredSlot = mock.deferred[d];
      if (!deferredSlot) throw new Error(`Deferred mock is not waiting: ${d}`);
      delete mock.deferred[d];
      if (deferredSlot.error) deferredSlot.reject(new Error(deferredSlot.error));
      else deferredSlot.resolve(deferredSlot.result);
    },
    { gateId, deferredId },
  );
}

/**
 * 放行一个事件门：投递该门之后的剩余事件（若其中又有门，则停在下一个门）。
 *
 * 门不存在或尚未到达时**显式抛错**（照 `releaseDeferred` 的姿势）：静默 no-op 会让测试
 * 靠时序侥幸通过——那正是「护栏写了不等于生效」的同族缺陷。
 */
export async function releaseGate(page: Page, id: string): Promise<void> {
  await page.evaluate((gateId) => {
    const w = window as unknown as { __TAURI_MOCK__?: TauriMockState };
    const mock = w.__TAURI_MOCK__;
    const slot = mock?.gates[gateId];
    if (!slot || !mock) throw new Error(`Event gate is not waiting: ${gateId}`);
    delete mock.gates[gateId];
    const queue = slot.remaining.slice();
    while (queue.length > 0) {
      const evt = queue.shift();
      const nextGate =
        evt && typeof evt === "object" && "__gate" in (evt as object)
          ? String((evt as { __gate: unknown }).__gate)
          : null;
      if (nextGate !== null) {
        mock.gates[nextGate] = { remaining: queue.slice(), onmessage: slot.onmessage };
        break;
      }
      slot.onmessage(evt);
    }
  }, id);
}

/**
 * 向某命令某次调用留存的 channel 主动推事件。
 *
 * `invocation` 是 0 起的调用序号；用它可以向**上一轮**的 channel 推事件，测「上一轮的迟到
 * 批次不得污染本轮的树」——这条竞态没有别的途径可测。
 */
export async function emitTo(
  page: Page,
  cmd: string,
  invocation: number,
  events: unknown[],
): Promise<void> {
  await page.evaluate(
    ({ cmd: command, invocation: idx, events: evts }) => {
      const w = window as unknown as { __TAURI_MOCK__?: TauriMockState };
      const slot = w.__TAURI_MOCK__?.channels.find(
        (c) => c.cmd === command && c.invocation === idx,
      );
      if (!slot) throw new Error(`No retained channel for ${command} invocation ${idx}`);
      for (const e of evts) slot.onmessage(e);
    },
    { cmd, invocation, events },
  );
}

/** 读取迄今所有被记录的 invoke 调用。 */
export async function getCalls(page: Page): Promise<RecordedCall[]> {
  return page.evaluate(() => {
    const w = window as unknown as { __TAURI_MOCK__?: { calls: RecordedCall[] } };
    return w.__TAURI_MOCK__?.calls ?? [];
  });
}

/** 某命令最近一次调用（无则 null）。 */
export async function lastCall(page: Page, cmd: string): Promise<RecordedCall | null> {
  const calls = await getCalls(page);
  for (let i = calls.length - 1; i >= 0; i -= 1) {
    if (calls[i].cmd === cmd) return calls[i];
  }
  return null;
}

/** 某命令的全部调用。 */
export async function callsFor(page: Page, cmd: string): Promise<RecordedCall[]> {
  return (await getCalls(page)).filter((c) => c.cmd === cmd);
}
