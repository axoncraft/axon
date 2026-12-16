import type { AttachmentRef } from '../../conversation/transcript';
import type { AnswerItem, PendingQuestion } from '../../conversation/questions';
import type { McpCommandReceipt } from '../../conversation/mcpReading';
import type { VoicePhase } from '../../speech/voiceProtocol';
import type { VoiceEntry } from './useComposerVoice';
import type { VoiceDockControls } from './useVoiceDockBridge';

/*
 * 输入坞的对外契约。
 *
 * 类型与实现分开放：输入坞的实现已经很长，而这份契约的读者主要是调用方，
 * 单独成文之后两边都不必在对方的行数里找自己关心的那一段。
 */
export interface InputDockProps {
  /** 当前工作区根目录；`@` 文件引用按它做作用域索引。 */
  workspaceRoot: string | null;
  /** 当前工作区标识；语音会话首帧需要它。 */
  workspaceId?: string | null;
  /** 当前会话的回复目的地；语音会话首帧需要它。 */
  replyDestination?: string;
  /**
   * 当前会话标识；语音会话首帧需要它。
   *
   * 语音定稿与文本输入落进同一条会话，因此这里必须是真实会话标识：
   * 网关缺这一项直接拒绝首帧，界面不派生、也不回落到「最近一条」。
   */
  sessionId?: string;
  /**
   * 语音连续对话入口的会话目标与接管回调：
   * 首屏没有会话时先建一条，网关提交语音轮次后由上层接管进对话流。
   */
  voiceTarget?: {
    /** 首屏起语音时先建会话，返回可用的工作区、目的地与会话标识。 */
    ensureSession?: () => Promise<VoiceEntry | null>;
    /** 连续语音对话模式：网关分配 Interaction 后接管并订阅该轮增量（携带绑定会话标识）。 */
    onTurn?: (interactionId: string, utterance: string, sessionId?: string) => void;
    /** 新建会话后能力事实仍在加载中（尚未确定只读或未登记）。 */
    capabilityPending?: boolean;
  };
  /**
   * 通话页字幕出口：ASR 中间识别结果每次变化写一次，空串表示这条散场。
   * 桌面端不传；写入端是输入坞本身，订阅端只有通话页的字幕块。
   */
  voiceCaptionSink?: (text: string) => void;
  /**
   * 通话页语音阶段出口：聆听、思考、播报或待机变化时同步一次。
   * 桌面端不传；写入端是输入坞本身，订阅端只有通话页。
   */
  voicePhaseSink?: (phase: VoicePhase) => void;
  /** 通话页静音状态出口。 */
  voiceMutedSink?: (muted: boolean) => void;
  /** 通话页起呼准备态出口（权限弹窗、运行时探测或建会话在途为真）。 */
  voiceStartingSink?: (starting: boolean) => void;
  /** 向外部注册语音实时控制句柄（打断/静音/立即提交）。 */
  voiceControlsSink?: (controls: VoiceDockControls | null) => void;
  /** 移动端按住说话手势触觉反馈回调（仅原生移动壳传入）。 */
  onHoldHaptic?: (kind: 'selection' | 'long_press' | 'confirm') => void;
  /** 是否可提交。 */
  enabled: boolean;
  /**
   * 只读会话。
   *
   * 目标执行这类后台会话由后台驱动，模型选择器整块不渲染：留下一个点不动的下拉，
   * 等于把「这里能换模型」写在屏幕上。只读判定由调用方读网关能力位后传下来。
   */
  readOnly?: boolean;
  /** 正在提交。 */
  busy: boolean;
  /**
   * 紧凑变体：子代理输入条共用这一份实现。
   *
   * 只关掉与主会话无关的两项（模型选择与附件），输入、提交、键盘与历史全部沿用，
   * 因此不会再出现第三套字号与发送按钮。
   */
  compact?: boolean;
  /** 键盘提示是否显示：列宽不足时收起，避免那一行先折行再被裁。 */
  hintVisible?: boolean;
  /** 输入框占位文案。 */
  placeholder?: string;
  /**
   * 禁用态占位文案。
   *
   * 后台执行的会话是只读的：输入坞仍然在位，但它不是在等用户输入，
   * 因此这里要写明为什么不能输入，而不是笼统地写「会话未就绪」。
   */
  disabledPlaceholder?: string;
  /** 卡片下方提示文案覆盖。 */
  hint?: string;
  /** 当前主模型；紧凑变体不需要。 */
  model?: string;
  /** 可选模型清单。 */
  models?: string[];
  /** 配置写入期间暂停模型与推理等级切换。 */
  configBusy?: boolean;
  configLocked?: boolean;
  /** 当前推理等级。 */
  reasoningEffort?: string | null;
  /** 切换主模型。 */
  onModelChange?: (value: string) => void;
  /** 切换推理等级。 */
  onReasoningEffortChange?: (value: string) => void;
  /**
   * 执行一条内置指令（`/mcp` 这类不进会话的本机动作），返回回执与可展开的清单。
   *
   * 不接这根线时指令不会被吞掉，正文原样留给会话。
   */
  onRunCommand?: (name: string) => Promise<McpCommandReceipt>;
  /** 提交正文。 */
  onSubmit: (text: string, attachments: AttachmentRef[], structuredInput: string) => void;
  /** 外部错误提示。 */
  error: string | null;
  /** 工作状态行：与 TUI 的 composer dock 同位置同口径；为空时不渲染。 */
  working: {
    primary: string;
    elapsedMs: number | null;
    queued: number;
    /** 这一行能不能被打断：正文装载期间不能，因此不承诺 ESC。 */
    interruptible: boolean;
  } | null;
  /** 中断正在运行的一轮。 */
  onInterrupt: () => void;
  /**
   * 当前会话标识（工作区与会话拼成）。
   *
   * 问答占座卡只在「这一次进来」里听从收起：换一条会话再回来，还没答完的提问
   * 要自己回到占位位，因此卡片状态需要认出会话换没换。
   */
  sessionKey?: string | null;
  /** 当前待决或挂起的模型提问。 */
  activeQuestion?: PendingQuestion | null;
  /** 提交问答作答。 */
  onAnswerQuestion?: (callId: string, answers: AnswerItem[]) => void;
  /**
   * 重新打开卡片的请求：外部入口（时间线上的「重新打开」）每点一次就递增一次，
   * 卡片据此从收起态回到输入坞的主展示位。
   */
  reopenToken?: number;
  /**
   * 作答提交失败的原因（例如提问已在别处结算）。
   *
   * 这类失败是服务端对一次操作的拒绝，不是输入坞的常态提示，因此用弹窗告知，
   * 不占用输入框上方的错误位。
   */
  questionError?: string | null;
  /** 关闭作答失败弹窗。 */
  onDismissQuestionError?: () => void;
  /** 移动端触控模式：隐藏桌面热麦与右键菜单并放大按钮触控面积；回车提交默认关闭（可由 enterSubmits 显式覆写）。 */
  mobile?: boolean;
  /** 显式覆盖回车提交策略；未传时桌面端为 true、移动端为 false。 */
  enterSubmits?: boolean;
  /** 外部入口（附件面板的「打电话」）请求切换连续语音：每次自增触发一次。 */
  voiceStartToken?: number;
  /** 外部入口请求结束连续语音（挂断电话等）：令牌每次自增收一次线，与 Esc 走同一收口。 */
  voiceStopToken?: number;
  /** 自定义附件选择回调；未传时回退桌面内置 picker。 */
  onPickAttachment?: () => void;
}
