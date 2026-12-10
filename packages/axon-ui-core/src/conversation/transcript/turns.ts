/*
 * 轮次与单元的原语。
 *
 * 归约的每一步都经由这里的不可变更新函数：替换某一轮、追加或原位覆盖单元、
 * 收口轮次终态。所有更新都返回新对象，界面拿到的是新引用，因此不需要额外的
 * 变更标记，也不会出现同一份事实被就地改写的第二份副本。
 */

import { EMPTY_USAGE, LOCAL_STEER_PREFIX, LOCAL_USER_PREFIX, totalTokens, type ConversationState, type TokenUsage, type TranscriptCell, type TurnState } from './state';
import { EMPTY_TURN_CHANGES } from './changes';
import { jobRowOf, mergeJobRows } from './derive';

/** 新建一个空轮次。 */
export function emptyTurn(turnId: string, nowMs: number): TurnState {
  return {
    id: turnId,
    interactionId: null,
    cells: [],
    index: {},
    status: 'streaming',
    usage: { ...EMPTY_USAGE },
    usageFolded: { ...EMPTY_USAGE },
    usageStream: null,
    startedAtMs: nowMs,
    elapsedMs: null,
    firstTokenAvgMs: null,
    generationTpsX10: null,
    decodeMs: null,
    generationOutputTokens: null,
    generationReasoningTokens: null,
    activity: null,
    activityPhase: null,
    providerRoute: null,
    providerFrameAtMs: null,
    firstEventAtMs: null,
    lastEventAtMs: null,
    settledAt: null,
    changes: EMPTY_TURN_CHANGES,
    pendingAttachments: [],
    pendingChannel: null,
    folded: false,
    summary: '',
    keepExpanded: false,
  expanded: false,
  };
}

/** 本地乐观插入的用户消息身份。 */
export function localUserId(turnId: string): string {
  return `${LOCAL_USER_PREFIX}${turnId}`;
}

/**
 * 本地占位格：还没被服务端认领的用户消息。
 *
 * 索引骨架（`local-user:`）与运行中排队的乐观格（`local-steer:`）是同一件事的两种来源，
 * 认领、计数与去重都只认这一条判据，不再各写一遍前缀比较。
 */
export function isLocalPlaceholder(cell: TranscriptCell): boolean {
  return (
    cell.role === 'user' &&
    (cell.id.startsWith(LOCAL_USER_PREFIX) || cell.id.startsWith(LOCAL_STEER_PREFIX))
  );
}

/** 按单元顺序重建下标表；摘掉或换掉单元之后必须走一次。 */
export function indexCells(cells: readonly TranscriptCell[]): Record<string, number> {
  const index: Record<string, number> = {};
  cells.forEach((cell, position) => {
    index[cell.id] = position;
  });
  return index;
}

/**
 * 新开一轮时清掉旧轮次里遗留的未送达占位。
 *
 * 未送达是「这次提交没到后端」的结论，后端不知道它；用户继续发下一条之后它既不会被任何
 * 帧认领，也会一直挂在时间线尾部（重载历史时本来就会被丢掉）。这里与重载对齐：只摘
 * 未送达的本地占位，整轮只剩占位时连轮次一起摘掉，避免留下一条永远不动的空轮。
 */
export function dropStaleUndelivered(state: ConversationState, keepTurnId: string): ConversationState {
  let changed = false;
  const turns: TurnState[] = [];
  for (const turn of state.turns) {
    if (turn.id === keepTurnId) {
      turns.push(turn);
      continue;
    }
    const stale = turn.cells.filter(
      (cell) => cell.role === 'user' && isLocalPlaceholder(cell) && cell.undelivered === true,
    );
    if (stale.length === 0) {
      turns.push(turn);
      continue;
    }
    changed = true;
    const kept = turn.cells.filter((cell) => !stale.includes(cell));
    if (kept.length === 0) continue;
    turns.push(detachCells(turn, stale.map((cell) => cell.id)));
  }
  return changed ? { ...state, turns } : state;
}

/** 开一条新轮次；已存在同标识轮次时原样返回。 */
export function openTurn(state: ConversationState, turnId: string, nowMs: number): ConversationState {
  if (state.turns.some((turn) => turn.id === turnId)) return state;
  return {
    ...state,
    turns: [...state.turns, emptyTurn(turnId, nowMs)],
    connection: 'connecting',
    failure: null,
  };
}

/** 按 Interaction 标识倒序查找对应轮次（同时兼容仅设 `id` 的索引骨架与已绑 `interactionId` 的本地轮）。 */
export function findTurnIndexByInteraction(state: ConversationState, interactionId: string): number {
  const target = interactionId.trim();
  if (target.length === 0) return -1;
  for (let position = state.turns.length - 1; position >= 0; position -= 1) {
    const turn = state.turns[position];
    if (turn.id === target || turn.interactionId === target) return position;
  }
  return -1;
}

/**
 * 帧/状态归属落点：携带非空 `interactionId` 时严格按归属定位（找不到返回 -1），
 * 仅无归属标识的兼容载荷回落到当前活跃轮次。
 */
export function targetTurnIndex(
  state: ConversationState,
  interactionId: string | null | undefined,
): number {
  const target = (interactionId ?? '').trim();
  return target.length === 0 ? activeTurnIndex(state) : findTurnIndexByInteraction(state, target);
}

/** 当前活跃轮次：最后一条尚未收口的轮次，缺省时用最后一条真实轮次。 */
export function activeTurnIndex(state: ConversationState): number {
  for (let position = state.turns.length - 1; position >= 0; position -= 1) {
    const status = state.turns[position].status;
    if (status === 'pending' || status === 'streaming') return position;
  }
  // 未送达的轮次从未到达后端，不会有属于它的帧：迟到帧要落到最后一条真实轮次上，
  // 否则一次发送失败会把随后的服务端结论写到一条后端根本不知道的消息上。
  for (let position = state.turns.length - 1; position >= 0; position -= 1) {
    if (state.turns[position].status !== 'undelivered') return position;
  }
  return state.turns.length - 1;
}

/** 以不可变方式替换某一轮。 */
export function withTurn(
  state: ConversationState,
  position: number,
  update: (turn: TurnState) => TurnState,
): ConversationState {
  if (position < 0 || position >= state.turns.length) return state;
  const turns = [...state.turns];
  turns[position] = update(turns[position]);
  return { ...state, turns };
}

/** 追加或原位覆盖一个单元。 */
export function upsertCell(turn: TurnState, cell: TranscriptCell): TurnState {
  const known = turn.index[cell.id];
  if (known !== undefined) {
    const cells = [...turn.cells];
    cells[known] = cell;
    return { ...turn, cells };
  }
  return {
    ...turn,
    cells: [...turn.cells, cell],
    index: { ...turn.index, [cell.id]: turn.cells.length },
  };
}

/**
 * 找出提问单元：它是提问状态的长期记忆。
 *
 * 待答位只保留还没答完的条目，答完即离场，因此「这条已经结算过」这一事实只能
 * 由单元记住；重放历史帧时按它把状态夹住，才不会被更旧的帧改回待答态。
 */
export function findQuestionCell(
  turns: readonly TurnState[],
  callId: string,
): Extract<TranscriptCell, { role: 'question' }> | undefined {
  for (const turn of turns) {
    for (const cell of turn.cells) {
      if (cell.role === 'question' && cell.callId === callId) return cell;
    }
  }
  return undefined;
}

/**
 * 这条提问是否已经有权威的「已结算」结论。
 *
 * 两个来源都要看：时间线上的单元（结算帧或早先的对账写过它），以及对账台账
 * （结论先于回放到达时留下的那一份）。只看单元会漏掉后者：对账先到、单元还没
 * 被回放出来，随后到达的挂起帧就会在时间线上重新长出一张「已挂起」的单元。
 */
export function questionSettled(
  state: Pick<ConversationState, 'turns' | 'resolvedQuestions'>,
  callId: string,
): boolean {
  if (state.resolvedQuestions[callId] !== undefined) return true;
  return findQuestionCell(state.turns, callId)?.status === 'settled';
}

/** 就地改写一个已知单元；单元不存在时原样返回。 */
export function patchCell(
  turn: TurnState,
  cellId: string,
  patch: (cell: TranscriptCell) => TranscriptCell,
): TurnState {
  const known = turn.index[cellId];
  if (known === undefined) return turn;
  const cells = [...turn.cells];
  cells[known] = patch(cells[known]);
  return { ...turn, cells };
}

/** 让运行中的轮次耗时持续走字。 */
export function refreshLiveElapsed(turn: TurnState, nowMs: number): TurnState {
  // `pending` 也要走字：提交之后、首个流式帧到达之前的等待同样属于「这次请求
  // 已经发出多久」，只认 `streaming` 会让工作状态行的耗时空着一段才出现。
  if (
    (turn.status !== 'pending' && turn.status !== 'streaming') ||
    turn.startedAtMs === null
  ) {
    return turn;
  }
  return { ...turn, elapsedMs: nowMs - turn.startedAtMs };
}

/** 相对某个起点的耗时。 */
export function elapsedSince(startedAtMs: number | null, nowMs: number): number | null {
  return startedAtMs === null ? null : Math.max(0, nowMs - startedAtMs);
}

/**
 * 从 durable 事件时间戳推导本轮耗时。
 *
 * 回放一条历史会话时，帧是在毫秒内集中到达的，用本地墙钟会把真实耗时算成几十毫秒；
 * 事件自带的记录时间才是这一轮真正花了多久。缺任一端时回落到墙钟。
 */
export function durationFromEvents(turn: TurnState, nowMs: number): number | null {
  if (turn.firstEventAtMs !== null && turn.lastEventAtMs !== null) {
    const duration = turn.lastEventAtMs - turn.firstEventAtMs;
    if (duration > 0) return duration;
  }
  return elapsedSince(turn.startedAtMs, nowMs);
}

/** 本轮是否已经有收尾分割线。 */
export function hasTurnSummary(turn: TurnState): boolean {
  return turn.cells.some((cell) => cell.role === 'summary');
}

/**
 * 收口一个轮次：写终态字段，并把还没被服务端认领的乐观排队消息标为未送达。
 *
 * 这类消息只有三种归宿：被注入本轮（durable 事件按正文认领它，标识早已换掉）、
 * 落 durable 队列等下一轮（那条 Interaction 会作为新一轮重放出来），或随着本轮
 * 一起被取消。第三种情况下内容是找不回来的，因此**不删除这一格**：留在正文里
 * 标成未送达，用户看得见、也点得到「重新发送」，而不是让消息静默消失。
 */
export function settleTurn(
  turn: TurnState,
  status: TurnState['status'],
  elapsedMs: number | null,
): TurnState {
  const settled = closeRunningCells(markUnclaimedSteersUndelivered(turn), status);
  return {
    ...settled,
    status,
    activity: null,
    activityPhase: null,
    elapsedMs,
    // 收口事实只写一次：迟到帧不会把这一轮的收口时刻往后推。
    settledAt: settled.settledAt ?? settleTimestamp(settled, elapsedMs),
  };
}

/**
 * 收口时刻取服务端记录时间，不取本地墙钟。
 *
 * 折叠只关心「有没有收口」，但这一项会落进投影里参与整轮比较：用 `Date.now()` 会让
 * 同一轮在整批回放与逐条增量两条路径上差出几毫秒，状态比较因此永远不相等。优先用
 * 最后一条 durable 事件的记录时间；没有事件时按起点加耗时；连耗时都没有就用起点。
 */
function settleTimestamp(turn: TurnState, elapsedMs: number | null): number | null {
  if (turn.lastEventAtMs !== null) return turn.lastEventAtMs;
  if (turn.startedAtMs === null) return null;
  return elapsedMs === null ? turn.startedAtMs : turn.startedAtMs + Math.max(0, elapsedMs);
}

/** 把仍在等待注入的本地乐观用户消息标成未送达；没有时原样返回。 */
function markUnclaimedSteersUndelivered(turn: TurnState): TurnState {
  let changed = false;
  const cells = turn.cells.map((cell) => {
    if (
      cell.role !== 'user' ||
      !cell.id.startsWith(LOCAL_STEER_PREFIX) ||
      cell.undelivered ||
      // 已经交给转投队列的那几条不算未送达：它们马上会作为下一条消息送出。
      cell.requeued
    ) {
      return cell;
    }
    changed = true;
    return { ...cell, undelivered: true };
  });
  return changed ? { ...turn, cells } : turn;
}

/**
 * 只保留指定助手单元的流式光标。
 *
 * 一轮里 agent 会交替输出「正文 → 工具 → 正文 → 工具」，光标必须只跟着正在书写的那
 * 一段走：`partId` 有值时只保留它，传 null（发生了工具调用、思考等非正文事件）时全部
 * 关掉。否则每写完一段就留下一根常亮竖线，一轮下来正文后面挂满光标。
 */
export function streamOnlyAssistant(turn: TurnState, partId: string | null): TurnState {
  let changed = false;
  const cells = turn.cells.map((cell) => {
    if (cell.role !== 'assistant' || !cell.streaming) return cell;
    if (partId !== null && cell.id === partId) return cell;
    changed = true;
    return { ...cell, streaming: false };
  });
  return changed ? { ...turn, cells } : turn;
}

/**
 * 收口仍在「运行中」的单元。
 *
 * 轮次结束之后不会再有增量到达：助手正文要停掉流式光标，思考要停掉转圈。
 * 被中断的轮次里还没落定结果的工具行同理：服务端对未启动的调用给出的结论就是
 * 「已中断」，留着转圈等于永远在跑（中断后残留的那根光标就是这么来的）。
 */
function closeRunningCells(turn: TurnState, status: TurnState['status']): TurnState {
  let changed = false;
  const cells = turn.cells.map((cell) => {
    if (cell.role === 'assistant' && cell.streaming) {
      changed = true;
      return { ...cell, streaming: false };
    }
    if (cell.role === 'reasoning' && !cell.done) {
      changed = true;
      return { ...cell, done: true };
    }
    if (cell.role === 'tool' && cell.status === 'running' && status === 'interrupted') {
      changed = true;
      return { ...cell, status: 'interrupted' };
    }
    return cell;
  });
  return changed ? { ...turn, cells } : turn;
}

/**
 * 摘掉指定单元并重建索引。
 *
 * 只有「这一格已经离开本轮」时才用：它必须连同索引一起消失，否则同一标识
 * 再插回来会命中旧下标，正文里那一格就永远不会被替换。
 */
export function detachCells(turn: TurnState, cellIds: readonly string[]): TurnState {
  const dropping = new Set(cellIds);
  const cells = turn.cells.filter((cell) => !dropping.has(cell.id));
  if (cells.length === turn.cells.length) return turn;
  const index: Record<string, number> = {};
  cells.forEach((cell, position) => {
    index[cell.id] = position;
  });
  return { ...turn, cells, index };
}

/**
 * 同一条消息只留一格：把别的轮次里已被服务端登记的那条消息的本地占位摘掉。
 *
 * 运行中追加的消息先以 `local-steer:` 的乐观格立起。服务端若没有把它注入当时那一轮、
 * 而是另开一条 Interaction，那条轮次会整轮从索引投影进来（`append-turns` /
 * `replace-turn`），走不到按正文认领占位的 `applyUserMessage`：上一轮的乐观格原地留着，
 * 收口时被标成未送达，正文里同一条消息就成了两格气泡（一条「未送达」、一条带来源标签）。
 *
 * 判定与认领同一条口径：只比可见正文。会把这轮摘空的占位不摘：只剩一格占位的轮次一旦
 * 被摘空，就会以「运行中」永远留在时间线上（再没有帧推进它），因此宁可留一格气泡，
 * 也不造一个空轮。
 */
export function absorbClaimedUserCells(
  state: ConversationState,
  incoming: readonly TurnState[],
): ConversationState {
  const claimed = new Set<string>();
  for (const turn of incoming) {
    for (const cell of turn.cells) {
      if (cell.role !== 'user' || isLocalPlaceholder(cell)) continue;
      claimed.add(cell.text.trim());
    }
  }
  if (claimed.size === 0) return state;
  let changed = false;
  const turns = state.turns.map((turn) => {
    const dropping = turn.cells
      .filter((cell) => cell.role === 'user' && isLocalPlaceholder(cell) && claimed.has(cell.text.trim()))
      .map((cell) => cell.id);
    if (dropping.length === 0 || dropping.length >= turn.cells.length) return turn;
    changed = true;
    return detachCells(turn, dropping);
  });
  return changed ? { ...state, turns } : state;
}

/**
 * 索引给出的逐轮读数：没有帧的轮次也要在指标条上给出首字、速率与用量。
 *
 * 用量只带 token 分桶；窗口占用是「最近一次请求」的快照，索引里没有，因此这里不填，
 * 等该轮回放时由收尾负载补上。
 */
export interface IndexReadings {
  /** 本轮墙钟用时（毫秒）。 */
  activeMs: number;
  /** 首字延迟；未测得时为空。 */
  ttftMs: number | null;
  /** 生成速率（0.1 tok/s）；未测得时为空。 */
  generationTpsX10: number | null;
  /** 本轮用量；一次观测都没有时为空。 */
  usage: TokenUsage | null;
}

/**
 * 把索引读数落到一轮上：只补这一轮还没有观测的字段，已有观测的帧不动。
 *
 * 历史会话的首屏只有索引，没有帧；若不在这里落一次，指标条的首字、速率与用量只能等
 * 某一轮被回放才出现，而更早的轮次永远不会有帧。索引里的 `turn_metrics` 与帧同源，
 * 落进来不会引入第二套口径。
 */
export function seedTurnReadings(turn: TurnState, readings: IndexReadings | null): TurnState {
  if (readings === null) return turn;
  const measured = totalTokens(turn.usage) > 0 ? turn.usage : readings.usage;
  return {
    ...turn,
    usage: measured ?? turn.usage,
    elapsedMs: turn.elapsedMs ?? (readings.activeMs > 0 ? readings.activeMs : null),
    firstTokenAvgMs: turn.firstTokenAvgMs ?? readings.ttftMs,
    generationTpsX10: turn.generationTpsX10 ?? readings.generationTpsX10,
  };
}

/**
 * 在轮次收口时补一条摘要行。
 *
 * 与 TUI 同口径：只有真的产生过工作（工具、思考或正文）才补，纯问答不补，
 * 否则每一轮都会多出一条没有信息量的分隔线。
 */
export function appendTurnSummary(turn: TurnState, elapsedMs: number | null): TurnState {
  const total = totalTokens(turn.usage);
  return applyTurnSummary(turn, {
    durationMs: elapsedMs,
    usage: total > 0 ? turn.usage : null,
    firstTokenAvgMs: turn.firstTokenAvgMs,
    generationTpsX10: turn.generationTpsX10,
  });
}

/** 收尾分割线的读数：一轮的用时、用量与生成性能。 */
export interface TurnSummaryFacts {
  /** 本轮墙钟用时；读不到时为空。 */
  durationMs: number | null;
  /** 本轮用量；一次观测都没有时为空。 */
  usage: TokenUsage | null;
  /** 首字延迟；未测得时为空。 */
  firstTokenAvgMs: number | null;
  /** 生成速率（0.1 tok/s）；未测得时为空。 */
  generationTpsX10: number | null;
}

/** 这一轮是否真的产生过工作：纯问答轮不立分割线。 */
function hasWorkedCells(turn: TurnState): boolean {
  return turn.cells.some(
    (cell) =>
      cell.role === 'tool' ||
      cell.role === 'reasoning' ||
      cell.role === 'fileChange' ||
      cell.role === 'assistant',
  );
}

/**
 * 立起（或刷新）这一轮的分割线。
 *
 * 生成中与收口后共用同一份口径：用量一旦有观测就立刻上一行，耗时随节拍走字，收口时
 * 再用终态字段覆盖一次。这样读者不必等整轮结束才看到「这一轮花了多少」。
 */
export function applyTurnSummary(turn: TurnState, facts: TurnSummaryFacts): TurnState {
  if (!hasWorkedCells(turn)) return turn;
  return upsertCell(turn, {
    id: `turn-summary:${turn.id}`,
    role: 'summary',
    durationMs: facts.durationMs,
    usage: facts.usage,
    firstTokenAvgMs: facts.firstTokenAvgMs,
    generationTpsX10: facts.generationTpsX10,
  });
}

/**
 * 生成中刷新分割线：读数是活的，不等收口。
 *
 * 只对真的跑起来、且已经有用量观测的轮次生效；还没观测到用量时不出这一行，避免把
 * 「一次都还没报」写成一份全零读数。
 */
export function refreshLiveSummary(turn: TurnState, nowMs: number): TurnState {
  if (turn.status !== 'pending' && turn.status !== 'streaming') return turn;
  if (!hasWorkedCells(turn) || totalTokens(turn.usage) === 0) return turn;
  return applyTurnSummary(turn, {
    durationMs: turn.elapsedMs ?? durationFromEvents(turn, nowMs),
    usage: turn.usage,
    firstTokenAvgMs: turn.firstTokenAvgMs,
    generationTpsX10: turn.generationTpsX10,
  });
}

/** 收口助手正文：流式增量缺失时用轮次终态的权威正文补齐。 */
export function closeAssistant(
  turn: TurnState,
  response: string | null,
  recordedAtMs: number,
): TurnState {
  const assistantIds = turn.cells.filter((cell) => cell.role === 'assistant').map((cell) => cell.id);
  let next = turn;
  for (const id of assistantIds) {
    next = patchCell(next, id, (cell) =>
      cell.role === 'assistant' ? { ...cell, streaming: false } : cell,
    );
  }
  if (assistantIds.length > 0 || response === null || response.trim().length === 0) {
    return next;
  }
  return upsertCell(next, {
    id: `turn-response:${turn.id}`,
    role: 'assistant',
    text: response,
    streaming: false,
    // 收口补齐的正文没有更细的时间事实：用收口这一刻的记录时间。
    atMs: recordedAtMs,
  });
}

/**
 * 把刚落到单元上的作业事实记进会话台账。
 *
 * 台账与单元分开存：折叠会把过程单元整段释放，而「这条会话跑过哪些后台作业」是会话
 * 事实。历史回放走同一条帧路径，因此重开会话时清单能原样回来。
 */
export function withJobLedger(
  state: ConversationState,
  position: number,
  partId: string,
): ConversationState {
  const cell = state.turns[position]?.cells.find((candidate) => candidate.id === partId);
  const row = cell === undefined ? null : jobRowOf(cell);
  if (row === null) return state;
  // 与索引补位的那一行按作业标识收敛：同一条作业在台账里只能有一行（规则见
  // `mergeJobRows`），否则标题栏会把一条作业数成两条。
  return { ...state, jobs: mergeJobRows(state.jobs, [row]) };
}
