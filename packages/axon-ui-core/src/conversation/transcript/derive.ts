/*
 * 派生读取与纯工具函数。
 *
 * 这一层不持有任何状态：全部输入来自订阅流归约出的会话状态或工具载荷，
 * 输出是可直接渲染的值。后端没有事实来源的东西一律不在这里凭空空造。
 */

import { formatDurationMillisCompact } from '../format';
import { mergeStructuredInput } from '../references';
import { LOCAL_STEER_PREFIX, type AttachmentRef, type ConversationState, type JobRow, type TurnState } from './state';

/**
 * 派生：后台作业行。
 *
 * 读的是会话级台账（`state.jobs`），不再现场扫单元：折叠会把过程单元整段释放，而
 * 「这条会话跑过哪些后台作业」是会话事实，必须随会话活着。台账由帧归约在作业发起处
 * 写入，历史回放走同一条路径，因此重开会话时清单能原样回来。
 */
export function deriveJobs(state: ConversationState): JobRow[] {
  return state.jobs;
}

/**
 * 一个工具单元对应的作业行；不是后台作业时返回 null。
 *
 * 三条成员规则都在这里，归约与派生只认这一份：
 * - 只有回执带回 `jobId` 的调用才是后台作业（前台 shell 与交互式会话都不是）；
 * - 作业读取类工具（`job_output` / `job_kill`）读的是别的作业，本身不是后台任务；
 * - 行状态优先反映**作业**：启动回执返回后调用已经收口，用它当状态会让行永远停在 running。
 */
export function jobRowOf(cell: TurnState['cells'][number]): JobRow | null {
  if (cell.role !== 'tool') return null;
  if (!isJobTool(cell.toolKind, cell.toolName)) return null;
  if (cell.jobId === null) return null;
  return {
    id: cell.id,
    command: cell.command.length > 0 ? cell.command : cell.summary,
    status: cell.jobStatus ?? cell.status,
    output: cell.output,
    /*
     * 发起后台作业的那次调用几乎立刻返回，工具耗时测的是这条回执（常见为 0 秒），
     * 不是作业本身。把它当作业耗时，收口后的行会顶着「已结束 0秒」。
     * 作业自己的耗时只有两处可依：在跑时按服务端记录的启动时刻走秒，
     * 收口后取后端实测值（名册的收口事实与会话历史清单同源）。
     */
    durationMs: null,
    startedAtMs: cell.startedAtMs,
    exitCode: cell.exitCode,
    jobId: cell.jobId,
    jobStatus: cell.jobStatus,
    fullOutputAvailable: cell.fullOutputAvailable,
  };
}

/** 会话级索引补位的作业行前缀：同一个作业在帧与索引里各有一行。 */
export const SESSION_JOB_ROW_PREFIX = 'session-job:';

/**
 * 合并作业台账：同一条作业只保留一行。
 *
 * 两处来源会给同一条作业各写一行：帧行（按 tool part 标识）带命令与输出，索引行
 * （`session-job:` 前缀）带后端收口读数。行标识不同，只按标识合并会让列表里出现两条
 * 同作业的行（一条「运行中」、一条「已结束」），因此这里再按作业标识收敛一次：
 * 留帧行，状态与实测耗时取索引那份。
 */
export function mergeJobRows(current: JobRow[], incoming: readonly JobRow[]): JobRow[] {
  if (incoming.length === 0) return current;
  const next = [...current];
  const byId = new Map(next.map((row, position) => [row.id, position]));
  for (const row of incoming) {
    const known = byId.get(row.id);
    if (known !== undefined) {
      next[known] = row;
      continue;
    }
    const sameJob =
      row.jobId === null ? -1 : next.findIndex((candidate) => candidate.jobId === row.jobId);
    if (sameJob >= 0) {
      next[sameJob] = foldSameJob(next[sameJob], row);
      continue;
    }
    byId.set(row.id, next.length);
    next.push(row);
  }
  return next;
}

/**
 * 同一条作业的两行合成一行。
 *
 * 帧行是内容的来源（命令、输出、可展开的终端卡），索引行是收口读数的来源（状态、实测
 * 耗时、退出码）。合成后沿用帧行的行标识，避免「点开却没有输出」的空壳行。
 */
function foldSameJob(left: JobRow, right: JobRow): JobRow {
  const leftIsIndex = left.id.startsWith(SESSION_JOB_ROW_PREFIX);
  const frame = leftIsIndex ? right : left;
  const indexed = leftIsIndex ? left : right;
  return {
    ...frame,
    status: indexed.status,
    durationMs: indexed.durationMs ?? frame.durationMs,
    exitCode: indexed.exitCode ?? frame.exitCode,
    jobStatus: indexed.jobStatus ?? frame.jobStatus,
  };
}

/**
 * 后台作业行此刻该显示的耗时。
 *
 * 三种证据按强度取用，绝不拿启动回执的工具耗时冒充作业耗时：
 * - 在跑：从服务端记录的启动时刻走到这一刻，读数随秒增长；
 * - 已收口且拿到后端实测值（名册的收口事实，或历史清单里的 `elapsedMs`）：用它；
 * - 一条证据都没有：返回 null，界面不画耗时。
 */
export function jobElapsedMs(
  job: JobRow,
  running: boolean,
  nowMs: number,
  measuredMs: number | null,
): number | null {
  if (running) {
    const start = job.startedAtMs;
    return start !== null && Number.isFinite(start) ? Math.max(0, nowMs - start) : null;
  }
  return measuredMs ?? job.durationMs;
}

/** 作业读取类工具：它们读的是**别的**作业，本身不是后台任务。 */
const JOB_READER_TOOLS = new Set(['job_output', 'job_kill']);

/** 该工具是否属于后台作业类。 */
function isJobTool(toolKind: string, toolName: string): boolean {
  const name = toolName.toLowerCase();
  const bare = name.slice(name.lastIndexOf('.') + 1);
  // `job_output` / `job_kill` 只是作业的读写入口：把它们也列成后台任务，会让同一个
  // 作业在列表里重复出现多次，并且带着「未正常退出」这类只对有退出码的作业成立的
  // 结论（读取工具本来就没有退出码）。作业行只由发起作业的那一次调用代表。
  if (JOB_READER_TOOLS.has(bare)) return false;
  const kind = toolKind.toLowerCase();
  if (kind === 'shell' || kind === 'job') return true;
  return name.includes('shell') || name.includes('job_') || name.endsWith('.job');
}

/** 派生：紧凑时长文案。 */
export function compactDuration(durationMs: number | null): string {
  return durationMs === null ? '' : formatDurationMillisCompact(durationMs);
}

/**
 * 工作状态行文案。
 *
 * 两段口径：正文还在装载（打开会话、历史回放没落地）时确实一个请求都还没发，写
 * 「正在加载会话…」，也不给轮次前缀（此刻的轮次序号还没有可信来源）；装载完成后按本轮
 * 真实阶段排一句话，并以「第 N 轮 · 」打头（N 与「第 N 轮改动」同一份口径）。
 *
 * 阶段按强到弱取第一份成立的事实：有工具行在跑、思考流没收口、provider 阶段事实、
 * 正文还在流式，全都还没有才写中性的「正在准备本轮…」。工具与思考是 durable 事实，
 * 比 provider 阶段新：它们在跑时不能用上一段请求留下的「生成中」顶替，否则工具跑了一
 * 分钟，状态行还写着模型正在生成；provider 阶段帧是易失帧，工具执行期间根本不会到达，
 * 只认它就会在整段工具执行期间停在上一句甚至中性句上。
 *
 * 但阶段被顶替不等于渠道消失：这一行一律读作「供应商/模型 id 加阶段」，工具与思考期间
 * 渠道取本轮最后一条真实请求（`providerRoute`）。用户因此始终看得见这一轮跑在哪一家，
 * 又不会被一句已经过期的「生成中」误导。
 *
 * 这一段里做的是本轮自己的准备（记忆检索、payload 组装），一个供应商请求都还没发出，
 * 写「正在连接供应商」等于替一次还没发生的请求编造；也不拿配置投影出来的路由顶替，
 * 因为渠道是运行时按池、亲和与健康选出来的，配置里的第一条不一定就是真正被请求的那一家。
 * 中断提示由状态行自己拼装（`按 ESC 中断`），不混进主文案里。
 */
export function workingStatusPrimary(
  turn: TurnState | null,
  loading = false,
  turnNumber = 0,
  includeRoute = true,
): string {
  if (loading) return '正在加载会话…';
  const phase = turnPhase(turn, includeRoute);
  return turnNumber > 0 ? `第 ${turnNumber} 轮 · ${phase}` : phase;
}

/** 一个阶段事实都没有时的中性句：这一段里做的是本轮准备，一个请求都还没发出。 */
const PREPARING_PHASE = '正在准备本轮…';

/**
 * 还没有任何阶段事实时，等待超过这个时长就改写等待读数。
 *
 * 五秒是一次供应商请求的正常首字节区间：在此之前界面停在中性准备句上是准确的，
 * 过了这个点还在等，就该把「已经等了多久」说出来。
 */
const WAIT_HINT_MS = 5_000;

/**
 * 连接阶段停滞判据：状态行停在「已连接 / 正在连接」却迟迟没有后续帧的最短沉默时长。
 *
 * 半分钟是一次带推理的供应商请求常见的首字节区间；超过它仍在「已连接」，更可能是上游
 * 断流而界面没收到下一帧（订阅重连不补帧，或失败帧没有落成事件），而不是真的在正常等待。
 */
const PROVIDER_STALL_MS = 30_000;

/** 连接阶段沉默过久时的等待读数；不在连接阶段或还没到阈值时返回 null。 */
function stalledProviderPhase(turn: TurnState): string | null {
  const phase = turn.activityPhase;
  if (phase !== '已连接' && phase !== '正在连接') return null;
  if (
    turn.providerFrameAtMs === null ||
    turn.startedAtMs === null ||
    turn.elapsedMs === null
  ) {
    return null;
  }
  // 投影里拿不到墙钟：本轮当前时刻按「起点 + 已用时」取，这两个字段已足以定位现在。
  const nowMs = turn.startedAtMs + turn.elapsedMs;
  const silentMs = nowMs - turn.providerFrameAtMs;
  if (silentMs < PROVIDER_STALL_MS) return null;
  return `已等待 ${Math.floor(silentMs / 1000)} 秒，供应商未回应`;
}

/** 工具行「还在跑」的判据：与时间线上那一行同源（见 `Transcript` 的 `ToolBlock`）。 */
const TOOL_IN_FLIGHT: ReadonlySet<string> = new Set(['running', 'started', 'waiting']);

/** 本轮此刻的真实阶段；只有确实没有阶段事实时才退回中性句。 */
function turnPhase(turn: TurnState | null, includeRoute = true): string {
  if (turn === null) return PREPARING_PHASE;
  /*
   * 一次遍历取全三份阶段事实：这一行在流式期间每帧都要重算，因此既不建中间数组，
   * 也不对同一批单元扫三遍。工具序号边扫边数，与时间线上那几行的先后一致。
   */
  let toolOrdinal = 0;
  let runningTool: number | null = null;
  let reasoning = false;
  let streaming = false;
  for (const cell of turn.cells) {
    if (cell.role === 'tool') {
      toolOrdinal += 1;
      // 并行工具调用时取先出现的那一条，与时间线上先亮起的那一行一致。
      if (runningTool === null && TOOL_IN_FLIGHT.has(cell.status)) runningTool = toolOrdinal;
      continue;
    }
    if (cell.role === 'reasoning') {
      if (!cell.done) reasoning = true;
      continue;
    }
    if (cell.role === 'assistant' && cell.streaming) streaming = true;
  }
  const route = includeRoute ? turn.providerRoute : null;
  if (runningTool !== null) return routeWith(route, `工具执行中（第 ${runningTool} 个）`);
  if (reasoning) return routeWith(route, '思考中');
  const activity = includeRoute ? turn.activity : turn.activityPhase;
  if (activity !== null && activity.trim().length > 0) {
    /*
     * 连接阶段的帧可能永远等不到下一条：上游断流只写后台日志，或者订阅重连丢了那一帧。
     * 这时不能把「已连接」当成现况一直挂着；过了沉默阈值就把等待读数如实写出来。
     * 正文已经在流式增长时不做降级，那是有进展，不是停住。
     */
    if (!streaming) {
      const stalled = stalledProviderPhase(turn);
      if (stalled !== null) return routeWith(route, stalled);
    }
    return activity;
  }
  if (streaming) return '生成中';
  /*
   * 一个阶段事实都没有、但这一轮已经等过阈值：写等待时长，而不是让界面停在中性的
   * 准备句上。供应商首字节超时与随后重试有时只在后台日志里发生，界面这一行是用户
   * 唯一能看见「还在等」的地方，因此至少要如实写出已经等了多久。
   */
  if (turn.elapsedMs !== null && turn.elapsedMs >= WAIT_HINT_MS) {
    return `已等待 ${Math.floor(turn.elapsedMs / 1000)} 秒，尚未收到首字节`;
  }
  return PREPARING_PHASE;
}

/**
 * 把渠道拼在阶段前面。
 *
 * 这一行一律读作「供应商/模型 id 加阶段」：工具与思考期间不会有新的 provider 帧，
 * 渠道取本轮最后一条真实请求，因此 id 与阶段同时在场；一条渠道事实都没有时只写阶段，
 * 不拿配置投影出来的路由冒充。
 */
function routeWith(route: string | null, phase: string): string {
  return route === null || route.length === 0 ? phase : `${route} ${phase}`;
}

/** 输入坞工作状态行的完整载荷：文案、耗时、排队与能否中断。 */
export interface WorkingLine {
  /** 主文案。 */
  primary: string;
  /** 本轮已耗时；没有在跑的轮次时为空。 */
  elapsedMs: number | null;
  /** 另有几条消息在等安全边界注入。 */
  queued: number;
  /** 这一行能不能被打断：装载期间不能。 */
  interruptible: boolean;
}

/**
 * 派生：工作状态行的载荷。
 *
 * 四个读数同源：文案来自 `workingStatusPrimary`，中断提示与装载同源反转。因此
 * 「正在加载会话」与「按 ESC 中断」不可能同时出现。`turnNumber` 是这一轮在会话里的
 * 序号（从 1 起），由调用方按同一份 `state.turns` 的下标给出；未知时传 0，文案不带前缀。
 */
export function workingLineOf(
  turn: TurnState | null,
  queued: number,
  loading: boolean,
  turnNumber = 0,
  includeRoute = true,
): WorkingLine {
  return {
    primary: workingStatusPrimary(turn, loading, turnNumber, includeRoute),
    elapsedMs: turn?.elapsedMs ?? null,
    queued,
    interruptible: !loading,
  };
}

/**
 * 中断时可交给下一轮的消息。
 *
 * 与 TUI 的 pending steer 同义：运行中追加、本轮还没给出答复。中断之后它必须按
 * 原样重发，因此正文、附件与结构化输入块都要带上。
 */
export interface CarriedPrompt {
  /** 正文里有那一格；交接时按标识把它从旧轮次摘走。 */
  cellId: string;
  text: string;
  attachments: AttachmentRef[];
  structuredInput: string;
}

/**
 * 追加序号：用户敲下这些消息的先后。
 *
 * 认领会改写标识与时间，注入顺序也不保证与提交顺序一致，唯一靠得住的是这一条
 * 自己带上的号。渲染与转投都按它排，历史帧里没有序号的老单元按 0 处理。
 */
export function steerSequence(cell: TurnState['cells'][number]): number {
  return cell.role === 'user' ? (cell.steerSeq ?? 0) : 0;
}

/**
 * 派生：仍在等安全边界注入的消息条数。
 *
 * 判据是本地排队标识：服务端认领（已注入本轮）之后标识换成 partId，计数随之归零。
 * 已交给下一轮的不再计入，它已经不在等本轮这个边界了。
 */
export function pendingSteerCount(turns: TurnState[]): number {
  return appendedCells(turns).filter(
    (cell) =>
      cell.role === 'user' &&
      cell.id.startsWith(LOCAL_STEER_PREFIX) &&
      cell.undelivered !== true &&
      cell.requeued !== true,
  ).length;
}

/** 追加消息之后「模型已经接着干活」的单元：有它跟在后面就说明这条消息被接住了。 */
const CONTINUATION_ROLES = new Set<TurnState['cells'][number]['role']>([
  'reasoning',
  'tool',
  'assistant',
  'fileChange',
  'history',
]);

/** 运行中追加的用户消息。 */
export function appendedWhileRunning(cell: TurnState['cells'][number]): boolean {
  return cell.role === 'user' && cell.steer === true;
}

/** 最后一条真实工作的下标；整轮只有气泡与提示时为 -1。 */
export function lastWorkedIndex(cells: readonly TurnState['cells'][number][]): number {
  for (let index = cells.length - 1; index >= 0; index -= 1) {
    if (CONTINUATION_ROLES.has(cells[index].role)) return index;
  }
  return -1;
}

/**
 * 这条追加消息是否还没被模型接住。
 *
 * 判据与显示顺序同源：本地排队标识还在（等注入、未送达、待转投），或者它之后除了
 * 收口提示与分割线之外没有任何工作，都说明它还没被答复；反过来，认领之后已经有
 * 正文、思考或工具行排在它后面，说明模型已经接着干活了。
 *
 * 转投与排序必须读同一条事实：只按「运行中追加」这一身份转投，会把已经答复过的
 * 消息再送一遍，同一句话跑两轮。
 */
export function notYetPickedUp(
  cells: readonly TurnState['cells'][number][],
  index: number,
  lastWorked: number,
): boolean {
  const cell = cells[index];
  if (!appendedWhileRunning(cell)) return false;
  if (cell.id.startsWith(LOCAL_STEER_PREFIX)) return true;
  return index > lastWorked;
}

/**
 * 中断时可交给下一轮的消息，按用户先后排序。
 *
 * 判据是「这一条还没被模型接住」：本地排队标识还在的照旧转投；已经被认领、但本轮
 * 在它之后没有继续产出的（服务端注入了，模型还没来得及答复就中断），同样要接着跑；
 * 而它之后已经有正文、思考或工具行的，说明模型已经处理过这一条，再转投就是同一句话
 * 跑两轮。已经交出去的（requeued）不再出现，否则会被重复发送。
 */
export function requeueableSteers(turns: TurnState[]): CarriedPrompt[] {
  const running = lastRunningTurnIndex(turns);
  if (running < 0) return [];
  const cells = turns[running].cells;
  const lastWorked = lastWorkedIndex(cells);
  return cells
    .map((cell, index) => ({ cell, index }))
    .filter(
      ({ cell, index }) =>
        cell.role === 'user' &&
        cell.requeued !== true &&
        notYetPickedUp(cells, index, lastWorked),
    )
    .sort((left, right) => steerSequence(left.cell) - steerSequence(right.cell))
    .map(({ cell }) => toCarriedPrompt(cell));
}

/**
 * 最后一条仍在跑的轮次下标（从 0 起）；没有在跑的轮次时返回 -1。
 *
 * 不取「数组最后一条」：一条发送失败的本地轮次也会排在末尾。下标加一就是轮次序号，
 * 工作状态行的「第 N 轮」与时间线上的「第 N 轮改动」因此读同一条事实。
 */
export function lastRunningTurnIndex(turns: readonly TurnState[]): number {
  for (let index = turns.length - 1; index >= 0; index -= 1) {
    const status = turns[index].status;
    if (status === 'pending' || status === 'streaming') return index;
  }
  return -1;
}

/**
 * 正在跑的那一轮里「运行中追加」的那些单元。
 *
 * 只看最后一条未收口的轮次：早先轮次里的追加消息都已经有结论了。
 */
function appendedCells(turns: TurnState[]): TurnState['cells'] {
  const running = lastRunningTurnIndex(turns);
  if (running < 0) return [];
  return turns[running].cells.filter((cell) => cell.role === 'user' && cell.steer === true);
}

/** 把排队单元投影成可重发的载荷。 */
function toCarriedPrompt(cell: TurnState['cells'][number]): CarriedPrompt {
  const user = cell as Extract<TurnState['cells'][number], { role: 'user' }>;
  return {
    cellId: user.id,
    text: user.text,
    attachments: user.attachments,
    structuredInput: user.structuredInput ?? '',
  };
}

/**
 * 把这一批待转投的消息并成一次提交。
 *
 * 后端一次提交只接受一条消息，而往运行中的轮次注入又只在安全边界发生：逐条发送
 * 既不能保证到达顺序，也会让后面几条落在模型已经开始思考之后（读起来就是回复
 * 夹在气泡中间）。并成一条提交则是一次原子的输入，顺序、位置与「回复在下面」
 * 同时成立。
 *
 * 正文按用户敲的先后用空行拼接，附件按路径去重，引用行与附件行合成一段结构化输入。
 */
export function mergeCarriedPrompts(
  prompts: readonly CarriedPrompt[],
): { text: string; attachments: AttachmentRef[]; structuredInput: string } | null {
  if (prompts.length === 0) return null;
  const text = prompts
    .map((prompt) => prompt.text.trim())
    .filter((item) => item.length > 0)
    .join('\n\n');
  const attachments: AttachmentRef[] = [];
  for (const prompt of prompts) {
    for (const attachment of prompt.attachments) {
      if (attachments.some((known) => known.path === attachment.path)) continue;
      attachments.push(attachment);
    }
  }
  const structuredInput = mergeStructuredInput(
    prompts.map((prompt) => prompt.structuredInput).filter((block) => block.length > 0),
    text,
  );
  return { text, attachments, structuredInput };
}

/** 由附件路径推导展示信息：文件名与是否可预览；历史事件只带路径，因此没有体量。 */
export function attachmentsFromPaths(paths: string[]): AttachmentRef[] {
  return paths.map((path) => {
    const name = path.split(/[\\/]/).pop() ?? path;
    return { path, name, image: IMAGE_EXTENSIONS.has(extensionOf(name)), bytes: null };
  });
}

/**
 * 合并两份附件事实。
 *
 * 按路径去重、先到的优先：本地那一份带着真实文件名与体量，正文反解出来的那一份只有
 * 路径，因此本地在前。没有新增时原样返回同一份引用，调用方据此跳过无谓的状态替换。
 */
export function mergeAttachments(
  base: AttachmentRef[],
  extra: readonly AttachmentRef[],
): AttachmentRef[] {
  let merged: AttachmentRef[] | null = null;
  for (const attachment of extra) {
    const source = merged === null ? base : merged;
    if (attachment.path.length === 0 || source.some((known) => known.path === attachment.path)) {
      continue;
    }
    if (merged === null) merged = [...base];
    merged.push(attachment);
  }
  return merged === null ? base : merged;
}

/** 从工具参数摘要里取出命令行或文件路径。 */
export function previewCommand(argumentsSummary: string | undefined): string {
  if (argumentsSummary === undefined) return '';
  const trimmed = argumentsSummary.trim();
  if (!trimmed.startsWith('{')) return trimmed;
  try {
    const parsed = JSON.parse(trimmed) as Record<string, unknown>;
    const command = parsed.command;
    if (typeof command === 'string' && command.length > 0) return command;
    if (Array.isArray(command)) return command.map(String).join(' ');
    // 读写类工具的主文本是路径：它既是这一行最该看到的信息，
    // 也是右侧栏「点击打开文件」的入口。
    const path = parsed.path;
    if (typeof path === 'string' && path.length > 0) return path;
    return trimmed;
  } catch {
    return trimmed;
  }
}

/** 取一个已知为对象的嵌套字段。 */
export function nested(value: Record<string, unknown>, key: string): Record<string, unknown> | null {
  const inner = value[key];
  return typeof inner === 'object' && inner !== null ? (inner as Record<string, unknown>) : null;
}

/** 取非空字符串字段；空串与缺失同义。 */
export function stringField(value: Record<string, unknown>, key: string): string | null {
  const field = value[key];
  return typeof field === 'string' && field.length > 0 ? field : null;
}

/** 取数字字段；非数字返回 null。 */
export function numberField(value: Record<string, unknown>, key: string): number | null {
  const field = value[key];
  return typeof field === 'number' ? field : null;
}

/** 取布尔字段；只有显式 true 才算真。 */
export function booleanField(value: Record<string, unknown> | null, key: string): boolean {
  return value !== null && value[key] === true;
}

/** 可预览的图片扩展名。 */
const IMAGE_EXTENSIONS = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'svg']);

/** 文件名的小写扩展名；无扩展名返回空串。 */
function extensionOf(name: string): string {
  const index = name.lastIndexOf('.');
  return index < 0 ? '' : name.slice(index + 1).toLowerCase();
}
