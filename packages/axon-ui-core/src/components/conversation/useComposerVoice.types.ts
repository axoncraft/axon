import type { VoicePhase } from '../../speech/voiceProtocol';
import type { ComposerPermissionPrompt, VoiceMode } from './useVoicePermission';

/** 语音会话的落点：工作区、回复目的地，以及要写进去的那条会话。 */
export interface VoiceEntry {
  workspaceId: string;
  replyDestination: string;
  /** 目标会话标识：语音入站与文本入口共用同一条会话。 */
  sessionId: string;
}

export type { ComposerPermissionPrompt, VoiceMode } from './useVoicePermission';

export interface ComposerVoiceOptions {
  /** 输入坞是否可提交；不可提交时语音也不可用。 */
  enabled: boolean;
  /** 新建会话后能力事实尚在装载中；此过渡窗口内不因 `enabled` 短暂为假而误杀已起手的语音。 */
  capabilityPending?: boolean;
  /** 当前工作区；缺失时不能建立语音会话。 */
  workspaceId: string | null;
  /** 当前会话的回复目的地；首屏为空时交给 `ensureSession`。 */
  replyDestination: string;
  /** 当前会话标识；首屏为空时交给 `ensureSession`。 */
  sessionId: string;
  /** 当前草稿；有文字或附件时 Space 不拦截打字。 */
  text: string;
  /** 当前是否有已挂起的附件；有附件时 Space 同样不拦截。 */
  hasAttachments?: boolean;
  /** 既有编辑控制器写入入口（听写模式使用）。 */
  commit: (next: string) => void;
  /** 会话模式；默认连续对话。 */
  mode?: VoiceMode;
  /** 连续对话模式下是否让回复由语音流直接朗读。 */
  readAloud?: boolean;
  /** 单轮收音上限；听写默认 60 秒，连续对话沿用 120 秒。 */
  maxRecordingMs?: number;
  /** 首次授权确认后是否自动开麦；听写由按住手势驱动，不需要弹窗代开。 */
  autoStartOnConfirm?: boolean;
  /** 首屏没有会话时先建一条，返回可用的会话目标。 */
  ensureSession?: () => Promise<VoiceEntry | null>;
  /** 连续对话模式：网关为本轮分配了 Interaction。 */
  onTurn?: (interactionId: string, utterance: string, sessionId?: string) => void;
  /** 主会话异步委派的显式模型标识（可选）。 */
  model?: string;
  /** 主会话异步委派的显式推理强度（可选）。 */
  reasoningEffort?: string | null;
  /** 独立浮窗免提通话：窗口失焦时不自动挂断，仍可通过 Esc 或挂断键结束。 */
  keepAliveOnBlur?: boolean;
  /** 禁用桌面 Space 长按 3 秒唤醒（移动端仅走通话按钮与按住说话触控入口）。 */
  disableSpaceHold?: boolean;
}

export interface ComposerVoice {
  /** 麦克风入口是否可用。 */
  available: boolean;
  /** 界面六态。 */
  phase: VoicePhase;
  /** 服务端中间识别结果；空串表示没有。 */
  partial: string;
  /** 一次性失败结论。 */
  error: string | null;
  /** 语音会话是否处于活跃状态。 */
  active: boolean;
  /** 起呼准备中（麦克风授权、运行时校验或建会话在途），防止外部通话壳提前判定空闲而收线。 */
  starting: boolean;
  /** 连续语音对话是否已静默麦克风上行。 */
  muted: boolean;
  /** 当前相位已持续多久；待机为零。 */
  elapsedMs: number;
  /** Space 长按蓄力进度，0 到 1；未在长按时为 0。 */
  holdProgress: number;
  /** 授权引导；为空时不显示。 */
  permission: ComposerPermissionPrompt | null;
  /** 开关连续语音：待机时唤醒，活跃时关闭并落回 idle。 */
  toggle: () => void;
  /** 切换麦克风静音（不断开连续语音会话）。 */
  toggleMute: () => void;
  /** 停止并落回 idle（听写模式会等定稿写入草稿）。 */
  finish: () => void;
  /** 连续对话聆听期已有实时转写时，立即结束当前句并提交（不断开语音会话）。 */
  commitUtterance: () => void;
  /** 播报中打断：停止当前播放并立即回到聆听，继续连续对话。 */
  interrupt: () => void;
  /** 取消本次语音并立即落回 idle，丢弃未提交结果。 */
  cancel: () => void;
  /** 用户在首次说明里确认允许。 */
  confirmPermission: () => void;
  /** 关掉授权引导。 */
  dismissPermission: () => void;
  /** 打开系统麦克风隐私设置。 */
  openSettings: () => void;
  /** 重新检测系统权限。 */
  retryPermission: () => void;
}
