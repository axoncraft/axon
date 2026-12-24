/*
 * 一条 Interaction 的历史帧读取。
 *
 * 正文的事实源只有一条：durable 帧。分页回放、展开与增量接管都从这里取帧，取回来一律
 * 交给与实时流同一个归约器（`applyFrames`），因此不存在第二套单元构造。
 *
 * 四件事在这里定死：
 *
 * 1. **两种读法，都按 durable 顺序交出帧**。首屏（打开会话、接管新轮）走「尾窗先行」：
 *    先用一次往返取该轮尾窗出屏，再在后台从头部按页补齐、整轮重投，超大轮次的首屏因此
 *    不再等串行往返；展开与折叠行仍走「从头按页推进」或只读一段，两处都要确定性而不是
 *    速度。无论哪条路，帧都按序号升序交出，缺段如实标记。
 * 2. **用量快照按流压缩**。一条 provider 流会连发几百上千条同形快照，而归约器只在流
 *    收口时读最后一条；逐帧投递等于把九成以上的解压与归约成本花在会被立刻覆盖的数据上。
 * 3. **页数有上限，且按轮次体量自适应**。补前段时先按「尾窗起点之前有多少帧」估出页数，
 *    再夹进硬上限；估算不足时如实标记中段被略过，绝不假装这一轮只有这些内容。
 * 4. **代次在每页之后复核**。目标已经切走时立刻放弃，半截正文不会落进新目标。
 *
 * 这一层不持有状态、不碰 React，分页口径由 `tests/interaction-replay.test.mjs` 钉住。
 */

import * as ipc from '../ipc';
import { cursorSequence } from './durableCursor';
import type { ConversationStreamEvent } from './wire';

/**
 * 一次读的帧数。
 *
 * 与网关 `?limit` 的上限同值（2000）：取小值等于把尾窗砍半，长轮次会更早进入「尾窗 +
 * 补前段」的路径，更容易撞上页数上限并打出「过程不完整」。
 */
export const HISTORY_PAGE_FRAMES = 2_000;

/**
 * 首屏尾窗一次读多少帧。
 *
 * 比整页小一档：首屏要的是这一轮的收尾与**最近**的过程行（界面只直接展开最近 10 行），
 * 更早的前段由后台按 [`HISTORY_PAGE_FRAMES`] 一页页补齐，两段读法共用同一套合并逻辑。
 *
 * 一帧里绝大多数是 `usageUpdate` 快照（实测约占 96%），因此帧数不能按「一行过程 = 一帧」
 * 折算：八百帧大约换来三十条真正带内容的帧，足够立起收尾与最近的过程行。整页口径读
 * 一条一万多帧的长轮次实测约 1.3 MB 与两百毫秒，砍到八百帧后首屏载荷与耗时同比例下降，
 * 而正文的完整性由补齐那一段保证。
 */
const TAIL_WINDOW_FRAMES = 800;

/**
 * 单轮最多读多少页。
 *
 * 事件流里绝大多数帧是 `usageUpdate` 快照：实测一条 9.7 秒的轮次共 14543 帧，其中
 * 14006 帧（96.3%）是它，真正带正文的不足 4%。快照在本层按流压缩成最后一帧之后，
 * 页数才是仅剩的成本边界。四十页足够覆盖一条极长的轮次；超过就不再多读，改用
 * 「首页 + 尾窗」，绝不重演「只交尾窗、开头整段消失」。
 */
/**
 * 顺序补齐的页数上限。
 *
 * 一轮真的超过这个页数时，只交「已读的页 + 尾窗」并如实标记截断。旧实现按 40 页读满
 * 再丢掉中段，超长轮次的首屏因此被几十个串行往返拖住；这个上限把往返次数钉在
 * 上限 + 1 次（含尾窗），同时保住开头与结论。
 */
export const SEQUENTIAL_REPLAY_PAGES = 5;

/**
 * 补前段时允许的页数硬上限。
 *
 * 自适应的估算（见 [`replayPageBudget`]）在病态长轮次上会算出很大的页数；这个上限保证
 * 后台补读的往返次数有界，触顶时如实标记中段被略过。它只在后台发生，不挡首屏。
 */
export const REPLAY_MAX_PAGES = 12;

/**
 * 补前段要读多少页。
 *
 * 判据是「尾窗起点之前有多少帧」：事件序号是会话内单调的，尾窗首帧的序号就是它之前的
 * 帧数上界（这一轮的帧是其中的子集），除以页大小即所需页数。估算只是页数预算：
 * 多估不会多花往返（读到尾窗起点就停），少估才会撞上硬上限并如实标记截断。
 */
export function replayPageBudget(framesBeforeTail: number, pageSize: number): number {
  if (pageSize <= 0) return 1;
  const pages = Math.ceil(Math.max(0, framesBeforeTail) / pageSize);
  return Math.min(REPLAY_MAX_PAGES, Math.max(1, pages));
}

/**
 * 从 durable 游标里取事件序号；老记录的游标缺失或不是 JSON 时为空。
 *
 * 实现收在 `durableCursor`：纯投影层与续读判定也要用它，而本文件带着 IPC 依赖。
 * 这里原样再导出，调用方与既有测试的引用不必改。
 */
export { cursorSequence } from './durableCursor';

/** 用量快照帧在 wire 契约里的类型名。 */
const USAGE_WIRE_TYPE = 'usageUpdate';

/// 网关补在历史页末尾的合成终态帧类型：它不是这一轮的 durable 帧。
const INTERACTION_STATUS_EVENT = 'interaction.status';

/**
 * 用量快照帧的载荷标记。
 *
 * 分页一页就是上千帧，逐帧 `JSON.parse` 只为判断类型是净亏；wire 信封里类型只以
 * `"type":"usageUpdate"` 这一种写法出现，用标记直接判掉。判错的后果（漏压缩或误压缩）
 * 由 `interaction-replay` 的压缩等价用例兜住：压缩前后过同一个归约器必须深相等。
 */
const USAGE_PAYLOAD_MARKER = `"${USAGE_WIRE_TYPE}"`;

/** 历史帧页的来源；缺省走 IPC，测试注入替身以钉住分页口径。 */
export type HistoryPageFetcher = (
  interactionId: string,
  after: number,
  limit: number,
  tail: boolean,
) => Promise<ipc.HistoryPage>;

/** 终态帧：只会在这一轮真正收口之后出现。 */
function isTerminal(eventType: string): boolean {
  return (
    eventType === 'turn_completed' ||
    eventType === 'turn_failed' ||
    eventType === 'interaction.status'
  );
}

/** 一帧历史帧换成事件通道上的同形帧：字段逐项对齐，前端只认一套解析。 */
function streamFrame(
  subscribeId: string,
  frame: ipc.HistoryFrame,
): ConversationStreamEvent {
  return {
    kind: 'frame',
    subscribeId,
    eventType: frame.eventType,
    payloadJson: frame.payloadJson,
    cursor: frame.cursor,
  };
}

/** 是否为用量快照帧。 */
export function isUsageSnapshot(frame: ConversationStreamEvent): boolean {
  if (frame.kind !== 'frame') return false;
  return frame.eventType === 'wire_event' && frame.payloadJson.includes(USAGE_PAYLOAD_MARKER);
}

/** 是否为终态帧；订阅确认一类非帧事件一律不算。 */
function isTerminalStreamEvent(frame: ConversationStreamEvent): boolean {
  return frame.kind === 'frame' && isTerminal(frame.eventType);
}

/**
 * 把连续的用量快照压成最后一帧。
 *
 * 归约器按流记账：流内的快照是覆盖语义，只在流收口（`StreamingStarted` /
 * `StreamingCompleted`）时读最后一条。因此同一段连续快照里只留最后一条，喂进归约器的
 * 结果逐字段相同，而被丢掉的全是被后一条覆盖掉的中间态。
 */
export function compactUsageSnapshots(
  frames: readonly ConversationStreamEvent[],
): ConversationStreamEvent[] {
  const kept: ConversationStreamEvent[] = [];
  let pending: ConversationStreamEvent | null = null;
  for (const frame of frames) {
    if (isUsageSnapshot(frame)) {
      pending = frame;
      continue;
    }
    if (pending !== null) {
      kept.push(pending);
      pending = null;
    }
    kept.push(frame);
  }
  if (pending !== null) kept.push(pending);
  return kept;
}

/**
 * 首页与尾窗按游标合并。
 *
 * 两段正常情况下互不相交；窄轮次里尾窗会与首页重叠，因此按游标去重，绝不把同一帧
 * 投两遍（推理帧是追加语义，叠一遍就是重复正文）。
 */
function mergeWithoutOverlap(
  head: readonly ipc.HistoryFrame[],
  tail: readonly ipc.HistoryFrame[],
): ipc.HistoryFrame[] {
  const merged = [...head];
  const seen = new Set<string>();
  for (const frame of head) {
    if (frame.cursor !== null) seen.add(frame.cursor);
  }
  for (const frame of tail) {
    if (frame.cursor !== null) {
      if (seen.has(frame.cursor)) continue;
      seen.add(frame.cursor);
    }
    merged.push(frame);
  }
  return merged;
}

/** 一轮帧的读取结论。 */
export interface InteractionFrames {
  /** 可直接喂给 `applyFrames` 的帧，按 durable 顺序。 */
  frames: ConversationStreamEvent[];
  /** 订阅实时尾用的游标；没有可订阅的尾时为空。 */
  cursor: string | null;
  /** 这一轮是否已经收口。 */
  settled: boolean;
  /** 中段是否被页数上限略过：界面据此如实说明，而不是假装这一轮只有这些内容。 */
  truncated: boolean;
}

/** 读帧的接缝。 */
export interface ReadFramesOptions {
  /** 当前代次；与调用时的代次不一致即整次读取作废。 */
  generation: () => number;
  /** 历史帧页来源；缺省走 IPC。 */
  fetchPage?: HistoryPageFetcher;
  /**
   * 只读尾窗。
   *
   * 折叠行只要「这一轮最近发生过什么」：工具类别摘要与收口结论都在尾部，而整轮读会
   * 为一条折叠行付出几十次往返。展开才读整轮（`tailOnly` 为假）。首屏读法同样认它：
   * 非最新那几条在跑的新轮拿到尾窗就够，不必各自补一遍整轮。
   */
  tailOnly?: boolean;
  /** 只读第一页（含过程的头部）：折叠行只要工具类别，不把整轮拖回来。 */
  headOnly?: boolean;
  /** 单页帧数上限；缺省 `HISTORY_PAGE_FRAMES`。 */
  limit?: number;
}

// 单条 Interaction 的帧读取接缝在下面：尾窗先行（首屏）与从头推进（展开）共用一处取数口径。

/** 尾窗先行的选项。 */
export interface TailFirstReadOptions extends ReadFramesOptions {
  /**
   * 尾窗读回来时立刻回调：调用方在这里先出一屏。
   *
   * 回调里的帧只覆盖这一轮的最后一段；补齐之后同一个回调不会再被调用，整轮重投由
   * 返回值承担。
   */
  onTail: (read: InteractionFrames) => void;
  /**
   * 首页响应内联带回的尾页快照（可选）。
   *
   * 若存在且 `interactionId` 与当前目标一致，直接使用它作为尾窗，省去一次 `/events?tail=1`
   * 往返；不匹配或缺失时自动回退到常规 HTTP 取尾窗。
   */
  initialTailPage?: ipc.HistoryPage | null;
}

/**
 * 尾窗先行的两段句柄。
 *
 * `tail` 在尾窗落地（或失败）时结算，调用方据此撤掉过渡面、放出首屏；`full` 在前段补齐
 * 后结算，用于整轮重投。两段分开是这条读法的要害：把 `full` 也 await 掉，首屏就仍然
 * 被后台补齐的往返拖住，等于没做尾窗先行。
 */
export interface TailFirstRead {
  /** 尾窗读法；目标已切走或读取失败时为 null。 */
  tail: Promise<InteractionFrames | null>;
  /** 补齐后的整轮；无需补齐、目标切走或失败时为 null。 */
  full: Promise<InteractionFrames | null>;
}

/**
 * 首屏读法：先交尾窗，再在后台把前段补齐。
 *
 * 为什么这样做：超大轮次有上万帧，从头按页推进要让首屏等若干个串行往返（实测 1.5 至
 * 3.5 秒）；而读者打开会话时先要看的是**最近发生了什么**，更早的过程按需展开即可。
 * 尾窗一次往返就能把结论、终态与最近的工具行交出去，前段随后补齐并整轮重投，过程因此
 * 不再挡首屏。
 *
 * 尾窗不足一页说明这一轮的全部帧都在里面（网关按该轮自己的帧数保尾），此时不再补读，
 * 行为与一次整轮读完全一致。
 */
export function readInteractionFramesTailFirst(
  interactionId: string,
  generation: number,
  options: TailFirstReadOptions,
): TailFirstRead {
  const fetchPage: HistoryPageFetcher = options.fetchPage ?? ipc.conversationHistoryEvents;
  const stale = () => options.generation() !== generation;
  // 首窗与补齐页大小分开：首窗管「先看到收尾」，补齐页管「把前段搬回来」。
  // 调用方显式给出 `limit` 时两段都用它（那是「这次读取的页大小」的既有语义）。
  const pageSize = options.limit ?? HISTORY_PAGE_FRAMES;
  const windowFrames = options.limit ?? TAIL_WINDOW_FRAMES;
  const subscribeId = `interaction:${interactionId}`;
  let settleTail: (read: InteractionFrames | null) => void = () => {};
  const tailHandle = new Promise<InteractionFrames | null>((resolve) => {
    settleTail = resolve;
  });

  const full = (async (): Promise<InteractionFrames | null> => {
    const inlineTail = options.initialTailPage;
    const tail =
      inlineTail !== null &&
      inlineTail !== undefined &&
      inlineTail.interactionId === interactionId
        ? inlineTail
        : await fetchPage(interactionId, 0, windowFrames, true);
    if (stale()) {
      settleTail(null);
      return null;
    }
    const tailRead: InteractionFrames = {
      frames: compactUsageSnapshots(tail.events.map((frame) => streamFrame(subscribeId, frame))),
      cursor: tail.tailCursor,
      settled: tail.events.some((frame) => isTerminal(frame.eventType)),
      truncated: skippedArchived(tail) > 0,
    };
    options.onTail(tailRead);
    settleTail(tailRead);

    /*
     * 只读尾窗的调用方到此为止：非最新那几条在跑的轮停在折叠形态，整轮回放等于为一段
     * 根本不渲染的过程付几十次串行往返。展开时另有 `unfoldTurn` 走整轮读。
     */
    if (options.tailOnly === true) return tailRead;

    /*
     * 尾窗没被填满：这一轮的所有帧都已经在这里，不必再补前段。
     *
     * 服务端开启连续 `usageUpdate` 压缩后，返回事件数可能小于 `windowFrames` 但窗口前仍有
     * 更早帧；此时以服务端给出的 `hasEarlier` 为准，兼容老网关（未下发 `hasEarlier`）时回退
     * 到 `durableCount < windowFrames`。
     *
     * 计数时剔除网关补在末尾的合成终态帧：它不是这一轮的 durable 帧，算进去会让
     * 「真实帧数恰好等于 limit-1」的完整轮次被误判成「还有前段」。
     */
    const durableCount = tail.events.filter(
      (frame) => frame.eventType !== INTERACTION_STATUS_EVENT,
    ).length;
    if (tail.hasEarlier === false || (tail.hasEarlier !== true && durableCount < windowFrames)) {
      return tailRead;
    }
    const firstSequence = cursorSequence(tail.events[0]?.cursor ?? null);
    if (firstSequence === null) return tailRead;

    const initialBudget = replayPageBudget(firstSequence, pageSize);
    let pageBudget = initialBudget;
    let pageAfter = 0;
    let head: ipc.HistoryFrame[] = [];
    let current = await fetchPage(interactionId, 0, pageSize, false);
    if (stale()) return null;
    let pages = 0;
    let complete = false;
    let skipped = skippedArchived(tail);
    for (;;) {
      pages += 1;
      head = head.concat(current.events);
      skipped += skippedArchived(current);
      // 已读到尾窗起点：前段与尾窗首尾相接，整轮齐了。
      if (current.nextAfter >= firstSequence) {
        complete = true;
        break;
      }
      const advance = current.nextAfter - pageAfter;
      if (!current.hasMore || advance <= 0 || pages >= pageBudget) break;
      /*
       * 服务端按响应字节预算提前封页时，单页推进的原始序号会少于 pageSize：只按
       * 「尾窗起点 / pageSize」估出的页数会把中段误判成截断。按实测步幅重估剩余
       * 页数并放大预算；游标不前进或触到 REPLAY_MAX_PAGES 时照旧收口并如实标记。
       */
      const remaining = firstSequence - current.nextAfter;
      const projected =
        pages + Math.ceil(remaining / Math.max(1, Math.min(pageSize, advance)));
      pageBudget = Math.min(REPLAY_MAX_PAGES, Math.max(initialBudget, projected));
      pageAfter = current.nextAfter;
      current = await fetchPage(interactionId, current.nextAfter, pageSize, false);
      if (stale()) return null;
    }

    const merged = mergeWithoutOverlap(head, tail.events);
    const streamed = compactUsageSnapshots(
      merged.map((frame) => streamFrame(subscribeId, frame)),
    );
    return {
      frames: streamed,
      cursor: tail.tailCursor,
      settled: streamed.some(isTerminalStreamEvent),
      // 归档回收同样算「这一段没读到」：界面要如实说明，而不是让这一轮看起来没跑过过程。
      truncated: !complete || skipped > 0,
    };
  })();
  // 尾窗第一段永远要结算：`full` 抛错时也要把首屏从「正在加载」里放出来。
  void full.catch(() => settleTail(null));
  return { tail: tailHandle, full };
}

/** 一页里因正文归档已回收被跳过的帧数；老网关没有该字段时为 0。 */
function skippedArchived(page: ipc.HistoryPage): number {
  return page.skippedArchivedFrames ?? 0;
}

/**
 * 读一条 Interaction 的帧。
 *
 * 两种读法共用一处取数口径：整轮（首屏最新一轮与展开）按页推进到它自己的 durable 尾，
 * 尾窗（折叠行）只取最后一小段。帧一律换成事件通道同形帧，调用方直接喂 `applyFrames`。
 */
export async function readInteractionFrames(
  interactionId: string,
  generation: number,
  options: ReadFramesOptions,
): Promise<InteractionFrames | null> {
  const fetchPage: HistoryPageFetcher = options.fetchPage ?? ipc.conversationHistoryEvents;
  const stale = () => options.generation() !== generation;
  const limit = options.limit ?? HISTORY_PAGE_FRAMES;
  const subscribeId = `interaction:${interactionId}`;

  if (options.tailOnly === true) {
    const tail = await fetchPage(interactionId, 0, limit, true);
    if (stale()) return null;
    const frames = compactUsageSnapshots(
      tail.events.map((frame) => streamFrame(subscribeId, frame)),
    );
    return {
      frames,
      cursor: tail.tailCursor,
      settled: frames.some(isTerminalStreamEvent),
      truncated: tail.hasMore || skippedArchived(tail) > 0,
    };
  }

  if (options.headOnly === true) {
    const head = await fetchPage(interactionId, 0, limit, false);
    if (stale()) return null;
    const frames = compactUsageSnapshots(
      head.events.map((frame) => streamFrame(subscribeId, frame)),
    );
    return {
      frames,
      cursor: head.tailCursor,
      settled: frames.some(isTerminalStreamEvent),
      truncated: head.hasMore || skippedArchived(head) > 0,
    };
  }

  const page = await fetchPage(interactionId, 0, limit, false);
  if (stale()) return null;
  let frames = [...page.events];
  let cursor = page.tailCursor;
  let truncated = skippedArchived(page) > 0;
  if (page.hasMore) {
    /*
     * 按页顺序补齐，到上限即停：到那时还没有读完，就再取一次尾窗，把「开头 + 已经读过
     * 的部分 + 结论」一起交出去，中段如实标记被略过。往返次数因此有上界，且不依赖
     * 会话级尾序号（那是整条会话的尾，不是这一轮自己的尾，拿来判断会把旧轮次误判成
     * 缺口过大而直接截断）。
     */
    let current = page;
    let pages = 1;
    while (current.hasMore && pages < SEQUENTIAL_REPLAY_PAGES) {
      current = await fetchPage(interactionId, current.nextAfter, limit, false);
      if (stale()) return null;
      frames = frames.concat(current.events);
      truncated = truncated || skippedArchived(current) > 0;
      pages += 1;
    }
    cursor = current.tailCursor;
    if (current.hasMore) {
      const tail = await fetchPage(interactionId, 0, limit, true);
      if (stale()) return null;
      frames = mergeWithoutOverlap(frames, tail.events);
      cursor = tail.tailCursor;
      truncated = true;
    }
  }
  const streamed = compactUsageSnapshots(
    frames.map((frame) => streamFrame(subscribeId, frame)),
  );
  return {
    frames: streamed,
    cursor,
    settled: streamed.some(isTerminalStreamEvent),
    truncated,
  };
}
