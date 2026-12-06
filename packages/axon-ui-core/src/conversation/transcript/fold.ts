/*
 * 整轮折叠：把一轮的过程从正文里撤下，只留一根过程控件。
 *
 * 折叠不搬动任何一句话。过程单元（思考、工具、改动、历史、计划）整段撤下并释放正文，
 * 用户气泡与助手回复原位保留：控件插在开场输入之后，因此「叙述 A → 工具 → 叙述 B」
 * 折叠后读作「叙述 A → 叙述 B」，工具只由控件表达「存在」，不表达位置。
 *
 * 只折「过程不会再变」的轮次：有收口事实，或最后一条 durable 事件已经静默足够久。
 * 运行中的一轮不折；中断、失败与被拒绝的结论保持展开，另由 [`conclusionMarkerOf`]
 * 补一条结论标记；过程行之后又出现用户消息的轮次同样保持展开，把输入压到过程之前
 * 会让这一轮读成另一种顺序。
 *
 * 重新打开会话时更早的轮次只有索引（用户那一句、工具名串、最终交付正文），因此按索引
 * 立起同一形态：用户气泡 + 控件 + 最终答案。中间叙述要等点开回放才补齐，界面不声称它有。
 */

import type { TranscriptCell, TurnState } from './state';
import { indexCells } from './turns';

/** 过程单元：折叠时整段撤下，正文随即失去引用。 */
const PROCESS_ROLES: ReadonlySet<TranscriptCell['role']> = new Set([
  'reasoning',
  'tool',
  'fileChange',
  'history',
  'plan',
]);

/**
 * 内容单元：折叠后原位保留。
 *
 * 收尾分割线也在其中：它承载这一轮的用量与速率，而过程抬头的行尾只放用时。把分割线
 * 跟过程一起折掉，读者就再也看不到这一轮花了多少 token；更早的索引轮又是照着分割线
 * 立起来的，同一屏里会出现「老轮有读数、新轮没有」两套形态。
 */
const CONTENT_ROLES: ReadonlySet<TranscriptCell['role']> = new Set([
  'user',
  'assistant',
  'notice',
  'failure',
  'question',
  'summary',
]);

/** 摘要里最多列几个动作短语，其余并进「等」。 */
const SUMMARY_PHRASE_LIMIT = 3;

/**
 * 工具类别到摘要短语的映射。
 *
 * 词表沿用工作台折叠组标题的既有契约：同一件事只该有一种说法，两边不必换算措辞。
 * 认不出来的工具统一并进 `tools`。
 */
const TOOL_CATEGORIES: Record<string, string> = {
  // 读取
  read: 'read',
  read_file: 'read',
  read_dir: 'read',
  read_image: 'readImage',
  view_image: 'readImage',
  read_mcp_resource: 'read',
  list_mcp_resources: 'read',
  notes_read_file: 'read',
  notes_list_files_by_prefix: 'read',
  history_list_items: 'read',
  history_list_windows: 'read',
  history_read_item: 'read',
  // 检索
  search: 'search',
  search_code: 'search',
  grep: 'search',
  glob: 'search',
  history_search_contents: 'search',
  notes_search_contents: 'search',
  // 写入与编辑
  write: 'write',
  write_file: 'write',
  notes_write_file: 'write',
  notes_append_to_file: 'write',
  edit: 'edit',
  apply_patch: 'edit',
  apply_diff: 'edit',
  hashline: 'edit',
  hashline_edit: 'edit',
  // 命令与代码
  shell: 'commands',
  shell_command: 'commands',
  exec_command: 'commands',
  write_stdin: 'commands',
  run_code: 'code',
  // 网页
  web_search: 'webSearch',
  web_fetch: 'webFetch',
  // 子代理与协作
  subagent: 'subagents',
  spawn_agent: 'subagents',
  delegate_to_fast: 'subagents',
  send_message: 'subagents',
  list_agents: 'subagents',
  // 计划与目标
  update_plan: 'plan',
  goal_create: 'goalCreate',
  goal_update: 'goal',
  goal_start: 'goal',
  goal_cancel: 'goal',
  goal_get: 'read',
  goal_list: 'read',
  // Axon 特有的记忆与技能面
  memory_search: 'memory',
  memory_write: 'memory',
  invoke_skill: 'skill',
  // 提问
  ask_user_question: 'questions',
  request_user_input: 'questions',
};

/** 类别到已结束摘要短语（工作台既有措辞，逐字沿用）。 */
const CATEGORY_PHRASES: Record<string, string> = {
  read: '已读取文件',
  readImage: '已读取图片',
  search: '已搜索代码',
  write: '已写入文件',
  edit: '修改了文件',
  commands: '执行了命令',
  code: '运行了代码',
  webSearch: '已搜索网页',
  webFetch: '已访问网页',
  subagents: '已协调子智能体',
  plan: '更新了计划',
  goalCreate: '创建了目标',
  goal: '更新了目标',
  questions: '向用户提出了问题',
  memory: '已使用记忆',
  skill: '已调用技能',
  tools: '已调用工具',
};

/** 没有任何工具类别时的摘要：这一轮只想了没动手。 */
const THINKING_PHRASE = '已完成分析';

/** 两个短语共用的前缀：都以它开头时，第二个前缀省略。 */
const SHARED_PREFIX = '已';

/** 单个工具名到类别。 */
function toolCategory(toolName: string): string {
  const bare = toolName.includes('.')
    ? toolName.slice(toolName.lastIndexOf('.') + 1)
    : toolName;
  return TOOL_CATEGORIES[bare] ?? 'tools';
}
/** 这一格是不是过程。 */
function isProcessCell(cell: TranscriptCell): boolean {
  return PROCESS_ROLES.has(cell.role);
}

/** 这一格是不是要原位保留的内容。 */
function isContentCell(cell: TranscriptCell): boolean {
  return CONTENT_ROLES.has(cell.role);
}

/** 开场输入的条数：从第一条起连续的用户消息，控件插在它们之后。 */
function leadingUserCount(cells: readonly TranscriptCell[]): number {
  let count = 0;
  while (count < cells.length && cells[count].role === 'user') count += 1;
  return count;
}

/**
 * 过程之后的用户输入：控件只能落在开场输入之后，因此这类轮次不折叠。
 *
 * 判据是「第一条过程单元之后还有用户消息」，与它是否已被模型接住无关：位置本身就是
 * 读者要的先后，折叠会让它排到过程之前。
 */
function inputAfterProcess(turn: TurnState): boolean {
  let seenProcess = false;
  for (const cell of turn.cells) {
    if (isProcessCell(cell)) {
      seenProcess = true;
      continue;
    }
    if (seenProcess && cell.role === 'user') return true;
  }
  return false;
}

/**
 * 这一轮有没有值得折叠的过程。
 *
 * 判据是「想过」或「动过手」：只有压缩标记、计划或文件改动的轮次不折，纯问答轮更不折。
 * 没有过程的轮次折起来只是一根没有信息的行，点开也看不到新内容。
 */
function hasProcess(turn: TurnState): boolean {
  return turn.cells.some(
    (cell) => cell.role === 'reasoning' || cell.role === 'tool',
  );
}

/**
 * 摘要收口：沿用工作台既有的组合规则。
 *
 * 一条直接用它自己；两条用「并」连，且都以「已」开头时第二条省略前缀（读作
 * `已读取文件并搜索代码`）；三条用顿号并列；超过三条只留前三条并补「等」。
 */
function phraseSummary(phrases: readonly string[]): string {
  if (phrases.length === 0) return '';
  const first = phrases[0];
  if (phrases.length === 1) return first;
  const second = phrases[1];
  if (phrases.length === 2) {
    const shared = first.startsWith(SHARED_PREFIX) && second.startsWith(SHARED_PREFIX);
    return `${first}并${shared ? second.slice(SHARED_PREFIX.length) : second}`;
  }
  const title = phrases.slice(0, SUMMARY_PHRASE_LIMIT).join('，');
  return phrases.length > SUMMARY_PHRASE_LIMIT ? `${title}等` : title;
}

/**
 * 过程段的摘要。
 *
 * 类别按出现次数排名、同次数按首次出现顺序；三端读同一份事实就该给同一句话，
 * 因此排序与措辞都照工作台折叠组标题的既有契约来。只有思考没有工具时给「已完成分析」，
 * 两者都没有时为空（调用方据此不立折叠行）。
 */
export function processSummary(cells: readonly TranscriptCell[]): string {
  const counts = new Map<string, number>();
  for (const cell of cells) {
    if (cell.role !== 'tool') continue;
    const category = toolCategory(cell.toolName);
    counts.set(category, (counts.get(category) ?? 0) + 1);
  }
  const thinking = cells.some((cell) => cell.role === 'reasoning');
  if (counts.size === 0) {
    if (thinking) return THINKING_PHRASE;
    if (cells.some((cell) => cell.role === 'fileChange')) return '修改了文件';
    if (cells.some((cell) => cell.role === 'plan')) return '更新了计划';
    if (cells.some((cell) => cell.role === 'history')) return '已完成分析';
    return '';
  }
  // Map 保留首次插入顺序：先按次数降序，同次数保持首次出现顺序。
  const ranked = [...counts.entries()].sort((left, right) => right[1] - left[1]);
  return phraseSummary(ranked.map(([category]) => CATEGORY_PHRASES[category] ?? '已调用工具'));
}
/** 过程控件的标识：一轮一根，标识稳定不随折叠次数变化。 */
function controlId(turnId: string): string {
  return `${turnId}:control`;
}

/**
 * 只看工具名时的动作摘要（索引轮用）。
 *
 * 与帧算出来的那份共用同一套类别词表与组合规则，因此「索引轮」与「已回放的轮」读起来
 * 是同一句话。索引给不出工具名时返回空串，由调用方退回中性标签。
 */
export function summaryFromToolNames(names: readonly string[]): string {
  if (names.length === 0) return '';
  const counts = new Map<string, number>();
  for (const name of names) {
    const category = toolCategory(name);
    counts.set(category, (counts.get(category) ?? 0) + 1);
  }
  const ranked = [...counts.entries()].sort((left, right) => right[1] - left[1]);
  return phraseSummary(ranked.map(([category]) => CATEGORY_PHRASES[category] ?? '已调用工具'));
}

/**
 * 只有索引事实时的过程摘要。
 *
 * 工具名给得出动作短语就用动作短语；这一轮没有工具、但有推理输出时写「已完成分析」，
 * 否则留空，由折叠行写中性的标签。历史轮只有索引，不能因为没读到帧就丢掉摘要。
 */
export function summaryFromIndexFacts(
  names: readonly string[],
  reasoningTokens: number | null | undefined,
): string {
  const fromTools = summaryFromToolNames(names);
  if (fromTools.length > 0) return fromTools;
  return (reasoningTokens ?? 0) > 0 ? THINKING_PHRASE : '';
}

/**
 * 只有索引、还没读帧的那一轮的折叠行。
 *
 * 历史轮次在打开会话时只有「用户说了什么、最后答了什么」，过程要等点开才读整轮；
 * 这一行就是那个入口。索引能给出这一轮用过的工具名时，抬头直接写成与实时同一句动作
 * 摘要；给不出时写中性的「过程」。此刻确实还没有过程证据，不编造。
 */
export function outlineControl(
  turnId: string,
  interactionId: string,
  atMs: number | null,
  elapsedMs: number | null,
  summary = '',
): TranscriptCell {
  return {
    id: controlId(turnId),
    role: 'folded',
    interactionId,
    summary: summary.length > 0 ? summary : OUTLINE_CONTROL_LABEL,
    elapsedMs,
    atMs,
  };
}

/** 未读帧那一轮的折叠行标题。 */
const OUTLINE_CONTROL_LABEL = '过程';

/**
 * 静默阈值：最后一条 durable 事件过去这么久之后，把这一轮按已收口处理。
 *
 * 长会话里终态帧常常缺失，轮次会永远停在运行中。位置规则已经保证最新一轮不折，
 * 因此这里的静默只作用于「后面还有轮次」的历史轮：服务端已经推进到下一轮，
 * 这一轮再产出工作的可能性极低，过程可以收起了。
 */
export const FOLD_SILENCE_MS = 5 * 60_000;

/**
 * 保持展开的异常结论：折叠会把过程撤下，而这些结论正是读者要看清的东西。
 *
 * 产品裁决：中断、失败与被拒绝的轮次不折，改为在正文末尾给一条结论标记。
 */
const CONCLUSION_STATUSES: ReadonlySet<TurnState['status']> = new Set([
  'interrupted',
  'failed',
  'rejected',
]);

/** 这一轮最后一条 durable 事件距今的静默时长；没有任何时间事实时为 0。 */
function quietMs(turn: TurnState, nowMs: number): number {
  const last = turn.lastEventAtMs ?? turn.startedAtMs;
  return last === null ? 0 : Math.max(0, nowMs - last);
}

/**
 * 这一轮是否该折。
 *
 * 判据是「过程不会再变」，而不是「状态恰好等于已完成」：
 *
 * - 位置先决：最新一轮永远展开（它是正在读的那一段）；
 * - 待接手（`pending`）的轮次不折：服务端还没接手，折起来等于替它宣布结论；
 * - 中断、失败、被拒绝的结论保持展开，并由 [`conclusionMarkerOf`] 补一条标记；
 * - 收口事实（`settledAt`）缺失时退回静默时长判定。`streaming` 不足以证明在跑：
 *   终态帧丢失时投影会一直写着运行中，只认状态会让这些轮次永远折不起来。真正在跑的
 *   那一轮永远是最后一轮，位置规则加静默阈值两道都挡在它前面。
 *
 * 其余条件都是「折了会读错」的情形，宁可让它继续展开。
 */
export function shouldFold(
  turn: TurnState,
  position: number,
  total: number,
  nowMs: number = Date.now(),
): boolean {
  if (position >= total - 1) return false;
  if (turn.folded || turn.keepExpanded) return false;
  if (turn.status === 'pending') return false;
  if (CONCLUSION_STATUSES.has(turn.status)) return false;
  if (!hasProcess(turn)) return false;
  if (inputAfterProcess(turn)) return false;
  return turn.settledAt !== null || quietMs(turn, nowMs) >= FOLD_SILENCE_MS;
}

/** 结论标记：保持展开的异常轮次在正文末尾给出的那一句话。 */
export interface TurnConclusionMarker {
  /** 行首标签。 */
  title: string;
  /** 标签之后的一句话结论。 */
  summary: string;
  /** 与既有提示行同档的语义色：中断是过程性结论，失败与拒绝是危险结论。 */
  tone: 'info' | 'danger';
}

/** 服务端可能写下的中断结论正文；任一条已在气泡里就不再补标记。 */
const SERVER_INTERRUPT_STATEMENTS = [
  '本轮已由用户中断。',
  '首次响应超时，系统已中断本轮。',
  '执行租约失效，系统已中断本轮。',
  '执行进程中断，系统已中断本轮。',
  '排队超时，系统已中断本轮。',
  '本轮已中断。',
];

/**
 * 这一轮是否已经在正文里给出过结论。
 *
 * 只认真正的结论单元：失败卡、中断提示、失败提示与运行时错误行。用量预警、上下文轮转、
 * 过程不完整这类提示不是结论，它们不能把结论标记顶掉。
 */
function conclusionStated(turn: TurnState): boolean {
  return turn.cells.some(
    (cell) =>
      cell.role === 'failure' ||
      (cell.role === 'notice' &&
        (cell.id.startsWith('turn-interrupted:') ||
          cell.id.startsWith('turn-failed:') ||
          cell.id.startsWith('turn-failure:') ||
          cell.id.startsWith('turn-uncertain:') ||
          cell.id.endsWith(':error'))),
  );
}

/**
 * 异常结论轮次要不要补一条视觉标记。
 *
 * 只在这三类终态上成立，且正文里还没有结论单元时给出：失败卡与中断提示本身就是
 * 标记，再补一条会让一轮出现两个结论（设计系统 §6.1.4 的「一轮只留一条结论」）。
 * 标记沿用提示行形态，因此不新增状态形态。
 */
export function conclusionMarkerOf(turn: TurnState): TurnConclusionMarker | null {
  if (!CONCLUSION_STATUSES.has(turn.status)) return null;
  if (conclusionStated(turn)) return null;
  if (turn.status === 'interrupted') {
    /*
     * 服务端有时把中断结论直接写成一条助手正文；原因不同文案不同（用户中断、系统超时、
     * 租约失效等）。那句话已经在正文里，再补一行同义提示就是第二次宣布同一件事。
     */
    const stated = turn.cells.some(
      (cell) =>
        cell.role === 'assistant' &&
        SERVER_INTERRUPT_STATEMENTS.some((statement) => cell.text.includes(statement)),
    );
    if (stated) return null;
    // 界面不知道真实原因：只标「已中断」，不替服务端断定是用户操作。
    return { title: '已中断', summary: '本轮已中断。', tone: 'info' };
  }
  if (turn.status === 'rejected') {
    return { title: '已拒绝', summary: '服务端拒绝了这一轮，过程保持展开。', tone: 'danger' };
  }
  /*
   * 失败但没有任何回执的轮次不再立结论标记。
   * 这一行没有可执行的归因，只会在正文里留一段看不懂的红字占位，
   * 用户既不能据此重试，也不能据此判断哪一步坏了；真正的失败卡（带 report）仍然照常展示。
   */
  return null;
}

/**
 * 折叠一轮：撤下全部过程单元，在开场输入之后插一根过程控件。
 *
 * 这一步就是「释放」本身：返回的新轮次不再引用任何工具输出与推理正文。内容单元的相对
 * 顺序完全不变，因此折叠前后读者看到的那几句话顺序一致。
 */
export function foldTurn(turn: TurnState): TurnState {
  if (turn.folded) return turn;
  const process = turn.cells.filter(isProcessCell);
  if (process.length === 0) return turn;
  const content = turn.cells.filter(isContentCell);
  const summary = processSummary(process);
  const control: TranscriptCell = {
    id: controlId(turn.id),
    role: 'folded',
    // 回放出来的轮次以 Interaction 标识为轮次标识；本地乐观轮次用 id 兜底。
    interactionId: turn.interactionId ?? turn.id,
    summary: summary.length > 0 ? summary : '过程已收起',
    elapsedMs: turn.elapsedMs,
    atMs: turn.startedAtMs,
  };
  const lead = leadingUserCount(content);
  const cells = [...content.slice(0, lead), control, ...content.slice(lead)];
  return {
    ...turn,
    folded: true,
    summary: control.summary,
    cells,
    index: indexCells(cells),
  };
}

/**
 * 展开一轮：换回重新算出来的单元，并在开头留一根可折叠的抬头。
 *
 * 展开态仍保留过程控件（箭头朝下）：用户能一口气看完全过程，也能再点一下把它收回去。
 * 收起不是「隐藏」而是「释放」：`collapseTurn` 会把过程单元整段丢掉，只留内容单元。
 */
export function replaceTurnCells(turn: TurnState, cells: TranscriptCell[]): TurnState {
  /*
   * 没有过程就不立控件。
   *
   * 纯问答轮展开后与折叠前完全一致；给它插一根「过程已收起」的空抬头，就是把一次
   * 没有过程可看的问答伪装成一轮跑过东西的回合（实测历史里每条纯文本轮都多出这一行）。
   */
  const process = cells.filter(isProcessCell);
  if (process.length === 0) {
    return {
      ...turn,
      folded: false,
      keepExpanded: true,
      expanded: true,
      summary: '',
      cells,
      index: indexCells(cells),
    };
  }
  const summary = turn.summary.length > 0 ? turn.summary : processSummary(cells);
  const control: TranscriptCell = {
    id: controlId(turn.id),
    role: 'folded',
    interactionId: turn.interactionId ?? turn.id,
    summary: summary.length > 0 ? summary : '过程已收起',
    elapsedMs: turn.elapsedMs,
    atMs: turn.startedAtMs,
    expanded: true,
  };
  const content = cells.filter(isContentCell);
  const lead = leadingUserCount(content);
  const withControl = [control, ...cells];
  const insertAt = lead === 0 ? 0 : lead;
  const ordered = [...cells.slice(0, insertAt), control, ...cells.slice(insertAt)];
  void withControl;
  return {
    ...turn,
    folded: false,
    keepExpanded: true,
    expanded: true,
    summary: control.summary,
    cells: ordered,
    index: indexCells(ordered),
  };
}

/**
 * 收起一轮：撤下过程单元并释放正文，回到「一根抬头 + 内容」的形态。
 *
 * 这条路径与自动折叠共用同一份释放语义：收完之后轮次不再引用任何工具输出与推理正文。
 */
export function collapseTurn(turn: TurnState): TurnState {
  const process = turn.cells.filter(isProcessCell);
  const content = turn.cells.filter(isContentCell);
  const summary =
    turn.summary.length > 0
      ? turn.summary
      : processSummary(process).length > 0
        ? processSummary(process)
        : '过程已收起';
  const control: TranscriptCell = {
    id: controlId(turn.id),
    role: 'folded',
    interactionId: turn.interactionId ?? turn.id,
    summary,
    elapsedMs: turn.elapsedMs,
    atMs: turn.startedAtMs,
  };
  const lead = leadingUserCount(content);
  const cells = [...content.slice(0, lead), control, ...content.slice(lead)];
  return {
    ...turn,
    folded: true,
    keepExpanded: false,
    expanded: false,
    summary,
    cells,
    index: indexCells(cells),
  };
}
