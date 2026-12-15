import { lastRunningTurnIndex, workingStatusPrimary } from './transcript/derive';
import type { TurnState } from './transcript/state';

/*
 * 会话实时运行进展投影与非响应式轻总线（专为桌面灵动岛服务）。
 *
 * - `deriveTurnProgress` 为纯函数，直接复用 `transcript/derive` 的阶段判据，
 *   把「思考中 / 正在执行哪个工具及意图 / 正在回复的实时节选 / 计划进度 / 可中断位」
 *   提取成极轻量快照；
 * - 通过模块级 pub/sub 总线投递给 `useCompanionIslandBridge`，流式输出期间完全不触发
 *   `App.tsx` 与侧栏重渲染，零额外网络请求。
 */

export interface TurnProgressSnapshot {
  sessionId: string | null;
  working: boolean;
  /** 精炼阶段文案（如「思考中」「执行命令」「正在回复」）。 */
  stage: string | null;
  /** 实时细节摘要（正在调用的工具意图/命令，或流式正文/思考尾部节选）。 */
  detail: string | null;
  /** 计划步骤进度（如「2/4」）。 */
  planProgress: string | null;
  /** 本轮开始时间戳（毫秒），供灵动岛本地渲染实时耗时。 */
  startedAtMs: number | null;
  /** 当前会话是否允许原位中断。 */
  canInterrupt: boolean;
  /** 静息态最近一条助手回复的简短预览。 */
  lastReplyPreview: string | null;
}

const TOOL_IN_FLIGHT: ReadonlySet<string> = new Set(['running', 'started', 'waiting']);

const FRIENDLY_TOOL_NAMES: Readonly<Record<string, string>> = {
  shell: '执行命令',
  run_command: '执行命令',
  read_file: '读取文件',
  edit_file: '编辑文件',
  write_file: '写入文件',
  search_web: '联网搜索',
  web_search: '联网搜索',
  grep: '检索代码',
  glob: '查找文件',
  ask_user_question: '等待确认',
};

function friendlyToolStage(toolName: string): string {
  const key = toolName.trim().toLowerCase();
  if (key.length === 0) return '执行工具';
  const mapped = FRIENDLY_TOOL_NAMES[key];
  if (mapped !== undefined) return mapped;
  return `工具 · ${toolName.trim()}`;
}

function cleanSnippet(raw: string, maxChars: number, fromTail = false): string | null {
  const plain = raw
    .replace(/```[\s\S]*?```/g, ' [代码] ')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/\*\*|__|~~/g, '')
    .replace(/(^|\s)[#>*]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (plain.length === 0) return null;
  const chars = Array.from(plain);
  if (chars.length <= maxChars) return plain;
  if (fromTail) {
    return `…${chars.slice(chars.length - maxChars).join('').trimStart()}`;
  }
  return `${chars.slice(0, maxChars).join('').trimEnd()}…`;
}

function extractPlanProgress(turn: TurnState): string | null {
  for (let i = turn.cells.length - 1; i >= 0; i -= 1) {
    const cell = turn.cells[i];
    if (cell.role === 'plan' && cell.steps.length > 0) {
      let done = 0;
      for (const step of cell.steps) {
        if (step.status === 'done' || step.status === 'completed') done += 1;
      }
      if (done < cell.steps.length) {
        return `${done}/${cell.steps.length}`;
      }
    }
  }
  return null;
}

function extractLastReplyPreview(turns: readonly TurnState[]): string | null {
  for (let t = turns.length - 1; t >= 0; t -= 1) {
    const cells = turns[t].cells;
    for (let c = cells.length - 1; c >= 0; c -= 1) {
      const cell = cells[c];
      if (cell.role === 'assistant' && cell.text.trim().length > 0) {
        return cleanSnippet(cell.text, 84, false);
      }
    }
  }
  return null;
}

/** 从当前会话转录投影派生灵动岛实时进度与预览（纯函数）。 */
export function deriveTurnProgress(params: {
  sessionId: string | null;
  turns: readonly TurnState[];
  working: boolean;
  loadingHistory: boolean;
  canInterrupt: boolean;
}): TurnProgressSnapshot {
  const { sessionId, turns, working, loadingHistory, canInterrupt } = params;
  if (sessionId === null) {
    return {
      sessionId: null,
      working: false,
      stage: null,
      detail: null,
      planProgress: null,
      startedAtMs: null,
      canInterrupt: false,
      lastReplyPreview: null,
    };
  }

  const runningIndex = lastRunningTurnIndex(turns);
  const runningTurn = runningIndex >= 0 ? turns[runningIndex] : null;

  if (!working) {
    return {
      sessionId,
      working: false,
      stage: null,
      detail: null,
      planProgress: null,
      startedAtMs: null,
      canInterrupt: false,
      lastReplyPreview: extractLastReplyPreview(turns),
    };
  }

  let stage: string | null = null;
  let detail: string | null = null;
  let planProgress: string | null = null;

  if (runningTurn !== null) {
    planProgress = extractPlanProgress(runningTurn);
    let activeTool: Extract<TurnState['cells'][number], { role: 'tool' }> | null = null;
    let activeReasoning: Extract<TurnState['cells'][number], { role: 'reasoning' }> | null = null;
    let latestAssistant: Extract<TurnState['cells'][number], { role: 'assistant' }> | null = null;

    for (const cell of runningTurn.cells) {
      if (cell.role === 'tool' && activeTool === null && TOOL_IN_FLIGHT.has(cell.status)) {
        activeTool = cell;
      } else if (cell.role === 'reasoning' && !cell.done) {
        activeReasoning = cell;
      } else if (cell.role === 'assistant' && cell.text.trim().length > 0) {
        latestAssistant = cell;
      }
    }

    if (activeTool !== null) {
      stage = friendlyToolStage(activeTool.toolName);
      detail = cleanSnippet(activeTool.intent || activeTool.command || activeTool.summary || '', 88, false);
    } else if (activeReasoning !== null) {
      stage = '思考中';
      detail = cleanSnippet(activeReasoning.text, 88, true);
    } else if (latestAssistant !== null) {
      stage = '正在回复';
      detail = cleanSnippet(latestAssistant.text, 96, true);
    } else {
      stage = workingStatusPrimary(runningTurn, loadingHistory, 0, false);
    }
  } else {
    stage = loadingHistory ? '正在加载会话…' : '正在准备本轮…';
  }

  return {
    sessionId,
    working: true,
    stage,
    detail,
    planProgress,
    startedAtMs: runningTurn?.startedAtMs ?? null,
    canInterrupt: canInterrupt && !loadingHistory,
    lastReplyPreview: null,
  };
}

type TurnProgressListener = (snapshot: TurnProgressSnapshot) => void;

const EMPTY_PROGRESS: TurnProgressSnapshot = {
  sessionId: null,
  working: false,
  stage: null,
  detail: null,
  planProgress: null,
  startedAtMs: null,
  canInterrupt: false,
  lastReplyPreview: null,
};

let latestProgress: TurnProgressSnapshot = EMPTY_PROGRESS;
const listeners = new Set<TurnProgressListener>();

function sameProgress(a: TurnProgressSnapshot, b: TurnProgressSnapshot): boolean {
  return (
    a.sessionId === b.sessionId &&
    a.working === b.working &&
    a.stage === b.stage &&
    a.detail === b.detail &&
    a.planProgress === b.planProgress &&
    a.startedAtMs === b.startedAtMs &&
    a.canInterrupt === b.canInterrupt &&
    a.lastReplyPreview === b.lastReplyPreview
  );
}

/** 发布最新会话实时进展快照（无变化时静默跳过）。 */
export function publishTurnProgress(next: TurnProgressSnapshot): void {
  if (sameProgress(latestProgress, next)) return;
  latestProgress = next;
  for (const listener of listeners) {
    listener(next);
  }
}

/** 读取当前缓存的会话实时进展快照。 */
export function currentTurnProgress(): TurnProgressSnapshot {
  return latestProgress;
}

/** 订阅会话实时进展快照。 */
export function subscribeTurnProgress(listener: TurnProgressListener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
