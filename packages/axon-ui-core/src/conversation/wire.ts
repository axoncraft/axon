/*
 * 会话网关协议类型。
 *
 * 字段名逐字段对齐后端源码，不做本地改名：
 * - 提交与订阅请求帧是 camelCase；
 * - 服务端事件帧的 eventType / payloadJson 外层是 snake_case，载荷内部才是 camelCase。
 *
 * 判别字段只有一处：事件帧的 eventType 决定载荷归属，wire 事件内部再由 kind.type 二次判别。
 */

/**
 * 网关推送给前端的会话流消息。
 *
 * 一条 Tauri 事件通道承载全部订阅的帧，因此每条都带 `subscribeId`：
 * 调用方按它过滤，属于别的目标的帧直接丢弃。
 */
/** 轮次头订阅的对齐锚点：订阅建立那一刻服务端已经知道的最新一轮。 */
export interface SessionTurnsBaseline {
  latestInteractionId: string;
  latestInteractionStatus: InteractionStatus;
  latestInteractionReceivedAtMs: number;
}

/**
 * 基线是否指向本视图还没读到的轮次。
 *
 * 只认标识：标识不在已知集合里，说明这一轮在索引读完、订阅建立之间到达，
 * 不会再作为 interaction.created 播报，必须补读一次索引。
 */
export const baselineNeedsRefresh = (
  baseline: SessionTurnsBaseline | null | undefined,
  knownTurnIds: readonly string[],
): boolean => {
  const latest = baseline?.latestInteractionId;
  if (latest === undefined || latest === '') return false;
  return !knownTurnIds.includes(latest);
};

export type ConversationStreamEvent =
  | {
      kind: 'subscribed';
      subscribeId: string;
      baseline?: SessionTurnsBaseline | null;
      /**
       * 这次 durable 回放是否没有追到尾巴。
       *
       * 真表示前端手上的历史是残缺的：界面必须如实标注，并按 `resumeCursor` 续读，
       * 不得把它当完整历史渲染。旧网关缺省为假。
       */
      replayTruncated?: boolean;
      /** 截断时的真实续读位置（durable 游标 JSON 文本）。 */
      resumeCursor?: string | null;
    }
  | {
      kind: 'frame';
      subscribeId: string;
      eventType: string;
      payloadJson: string;
      cursor: string | null;
    }
  | { kind: 'failure'; subscribeId: string; message: string; retryable: boolean };

/**
 * 一条下行载荷：单帧，或桌面宿主攒批后的一次投递。
 *
 * 历史回放一次可能上万帧，逐帧投递会让宿主跟不上，因此桌面端按 16ms 窗口合并。
 * 批量只合并、不重排，展开后与逐帧投递同序。
 */
export type ConversationStreamPayload =
  | ConversationStreamEvent
  | { batch: ConversationStreamEvent[] };

/** 把一条下行载荷展开成按顺序逐帧的数组；调试桥的单帧载荷原样返回。 */
export function expandStreamPayload(
  payload: ConversationStreamPayload,
): ConversationStreamEvent[] {
  return 'batch' in payload ? payload.batch : [payload];
}

/** 服务端事件帧上出现的 durable 事件类型。 */
export const EVENT_TYPE_WIRE = 'wire_event';
export const EVENT_TYPE_TURN_COMPLETED = 'turn_completed';
export const EVENT_TYPE_TURN_FAILED = 'turn_failed';
/** 执行结果不确定（进程中断、租约失效这类无法证明外部副作用的终态）。 */
export const EVENT_TYPE_TURN_UNCERTAIN = 'turn_uncertain';
export const EVENT_TYPE_INTERACTION_STATUS = 'interaction.status';
export const EVENT_TYPE_RUNTIME_OBSERVATION = 'runtime_observation';

/** 交互处理状态。 */
export type InteractionStatus =
  | 'received'
  | 'processing'
  | 'understood'
  | 'rejected'
  | 'interrupted';

/** 正文订阅标识的前缀：`interaction:<交互标识>`，与会话级的 `session-turns:` 分开。 */
export const INTERACTION_SUBSCRIBE_PREFIX = 'interaction:';

/**
 * 帧归属的 Interaction 标识。
 *
 * 订阅标识是帧上唯一的归属事实：`interaction.status` 这类载荷只带一个状态字符串，
 * 没有可以读的轮次标识；会话级订阅（轮次头）则不属于任何一条 Interaction。
 * 认不出来时返回空串，调用方据此退回「只认当前活跃轮次」的旧口径。
 */
export function subscribedInteractionId(subscribeId: string | undefined): string {
  if (typeof subscribeId !== 'string') return '';
  return subscribeId.startsWith(INTERACTION_SUBSCRIBE_PREFIX)
    ? subscribeId.slice(INTERACTION_SUBSCRIBE_PREFIX.length)
    : '';
}

/** 生命周期阶段。 */
export type WireLifecyclePhase = 'regularTurn' | 'compact' | 'review' | 'userShell' | 'governance';

/** 生命周期状态。 */
export type WireLifecycleStatus =
  | 'started'
  | 'running'
  | 'waiting'
  | 'completed'
  | 'failed'
  | 'cancelled'
  | 'aborted'
  | 'blocked';

/** wire 事件信封。 */
export interface WireEventEnvelope {
  schemaVersion: string;
  eventId: string;
  correlationId: string;
  /** 这一帧所属的 Interaction；后台注入轮（cron、目标回调）靠它与索引轮对齐。 */
  interactionId?: string;
  /**
   * 所属会话；旧载荷才有这一块。
   *
   * 帧归属以 `interactionId` 为准，这里是可选事实：子代理的逐轮正文只带归属列，
   * 载荷里没有 `session`，任何把它当必填的读法都会把这类帧整批丢掉。
   */
  session?: { sessionId: string; runId?: string; parentSessionId?: string };
  sequence: number;
  recordedAtMs: number;
  kind: { type: string; payload?: unknown };
}

/** 轮次生命周期事件。 */
export interface WireTurnLifecycle {
  partId: string;
  turnId: string;
  phase: WireLifecyclePhase;
  status: WireLifecycleStatus;
  title: string;
  kind?: string;
  uiPhase?: string;
  toolName?: string;
  attemptIndex?: number;
  summary?: string;
  /** 本轮降级告警（含人格装配告警）；为空时不出现。 */
  warnings?: string[];
  durationMs?: number;
  startedAtMs?: number;
  totalTokens?: number;
  cacheHitRateBasisPoints?: number;
}

/** Provider 请求实时状态。 */
export interface WireProviderStatus {
  provider: string;
  model: string;
  phase:
    | 'connecting'
    | 'connected'
    | 'generating'
    | 'retrying'
    | 'failed'
    | 'failover';
  transport: 'http' | 'webSocket';
  attemptIndex: number;
  httpStatus?: number;
  errorMessage?: string;
  nextProvider?: string;
  nextModel?: string;
}

/** 助手消息；delta 为真时 content 是片段，否则是整段快照。 */
export interface WireAssistantMessage {
  partId: string;
  messageId: string;
  content: string;
  delta?: boolean;
}

/** 思考增量。 */
export interface WireReasoningDelta {
  partId: string;
  reasoningId: string;
  delta: string;
}

/** 工具调用。 */
export interface WireToolCall {
  partId: string;
  toolCallId: string;
  requestId?: number;
  toolName: string;
  toolKind: string;
  summary: string;
  argumentsSummary?: string;
  /** 模型自述的调用目的概要；只用于折叠态展示。 */
  intent?: string;
  executionPermission?: string;
}

/** 工具结果。 */
export interface WireToolResult {
  partId: string;
  toolCallId: string;
  toolName?: string;
  toolKind?: string;
  status: WireLifecycleStatus;
  summary: string;
  outputPreview?: string;
  stream?: string;
  sequence?: number;
  progressPhase?: string;
  itemsCompleted?: number;
  itemsTotal?: number;
  currentItem?: string;
  durationMs?: number;
  metadata?: Record<string, unknown>;
  errorType?: string;
  filesystemWritePerformed?: boolean;
}

/** 文件变更。 */
export interface WireFileChange {
  partId: string;
  toolPartId?: string;
  toolCallId?: string;
  path: string;
  change:
    | { type: 'add'; content: string }
    | { type: 'delete'; content: string }
    | { type: 'update'; unified_diff: string; move_path?: string };
}

/** 计划更新。 */
export interface WirePlanUpdate {
  partId: string;
  title: string;
  explanation?: string;
  steps: { step: string; status: string; cycle?: number }[];
}

/** 用量更新。 */
export interface WireUsageUpdate {
  inputTokens: number;
  outputTokens: number;
  cachedInputTokens: number;
  cacheWriteInputTokens?: number;
  reasoningOutputTokens?: number;
  currentContextTokens?: number;
  /** 上下文构成估算：注入的系统提示词与上下文 fragment。 */
  systemPromptTokens?: number;
  /** 上下文构成估算：模型可见的工具定义。 */
  toolDefinitionTokens?: number;
  /** 上下文构成估算：真实对话消息（含工具回执）。 */
  conversationTokens?: number;
}

/** 运行时失败事实。 */
export interface WireRuntimeFailure {
  category: string;
  code: string;
  redactedMessage: string;
  httpStatus?: number;
  retryable: boolean;
  timestamp: number;
  /** 渠道链已执行的尝试次数。 */
  attemptCount?: number;
  /** 触发失败的供应商终态事件类型（如 `response.failed`）。 */
  providerEventType?: string;
  /** 供应商或边缘网关返回的请求 ID。 */
  upstreamRequestId?: string;
  /** Provider 协议编码（如 `anthropic`）。 */
  providerProtocol?: string;
  /** 失败细分类型（`incomplete` / `invalid_response` 等）。 */
  failureKind?: string;
  /** 协议失败时缺失的字段名。 */
  missingField?: string;
  /** 不完整工具调用在响应中的索引。 */
  callIndex?: number;
  /** 供应商原生错误类型（如 `invalid_request_error`）。 */
  providerErrorType?: string;
  /** 供应商指出的问题参数名。 */
  providerErrorParam?: string;
}

/** Token 预算预警。 */
export interface WireTokenBudgetReminder {
  turnId: number;
  tokensRemaining: number;
  reminderMessage: string;
}

/** 上下文代际窗口轮转。 */
export interface WireContextRollover {
  windowNumber: number;
  windowId: string;
  previousWindowId?: string;
  archivedMessagesCount: number;
  notesInjected: boolean;
}

/** 用户问答事件载荷。 */
export interface WireUserQuestion {
  partId: string;
  callId: string;
  status: import('./questions').QuestionStatus;
  questions: import('./questions').QuestionItem[];
  answers?: import('./questions').AnswerItem[];
  handoff?: string | null;
  deadlineAtMs: number;
}

/** 轮次完成事件载荷。 */
export interface TurnCompletedPayload {
  interactionId?: string;
  response?: string;
}

/** 生成性能快照。 */
export interface GenerationMetrics {
  ttftMs?: number;
  decodeMs?: number;
  generationSpeedTps?: number;
  totalInputTokens: number;
  cacheReadInputTokens: number;
  cacheWriteInputTokens: number;
  outputTokens: number;
  reasoningOutputTokens: number;
  cacheHitRateBasisPoints: number;
  costMicros?: number;
}

/** 回合分阶段耗时。 */
export interface TurnTimingMetrics {
  planningMs: number;
  providerMs: number;
  toolExecutionMs: number;
  totalTurnMs: number;
}

/** LSP 快照。 */
export interface LspMetricsSnapshot {
  activeClients: number;
  pendingRequests: number;
  diagnosticsCount: number;
  lastLatencyMs: number;
}

/** 网关运行指标。 */
export interface GatewayMetrics {
  activeTurnCount: number;
}

/** 运行态观测帧；不含正文，只承载指标。 */
export interface RuntimeObservationFrame {
  generatedAtMs: number;
  sessionId: string;
  turnId: string;
  /** 生成性能快照；后端未采集时为 null，与缺字段同义。 */
  generation?: GenerationMetrics | null;
  /** 回合分阶段耗时；后端未采集时为 null。 */
  timing?: TurnTimingMetrics | null;
  /** LSP 快照；后端未采集时为 null。 */
  lsp?: LspMetricsSnapshot | null;
  /** 网关运行指标；后端未采集时为 null。 */
  gateway?: GatewayMetrics | null;
}

/** 解析事件帧载荷；载荷不是合法 JSON 时返回 null。 */
export function parsePayload<T>(payloadJson: string): T | null {
  try {
    return JSON.parse(payloadJson) as T;
  } catch {
    return null;
  }
}

/** 按 kind.type 收窄 wire 事件载荷。 */
export function wirePayload<T>(kind: { type: string; payload?: unknown }, type: string): T | null {
  return kind.type === type ? ((kind.payload as T) ?? null) : null;
}