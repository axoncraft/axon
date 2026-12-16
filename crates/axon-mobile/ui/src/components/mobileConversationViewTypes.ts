import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { SessionRuntimeFacts } from '@axon/ui-core/conversation/runtimeFacts';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import type { WorkspaceItem } from '@axon/ui-core/types';

/*
 * 移动端会话视图的对外契约：属性与「向原生顶栏回传的元数据」。
 *
 * 单独成篇的理由与视图本身无关：这两个类型是宿主（移动壳、首屏）与视图之间的
 * 唯一接口，抽出来后视图只剩下布局与提交链路，改动接口时也不必翻过整段 JSX。
 */

export interface MobileConversationMeta {
  /** 当前展示模型名。 */
  modelLabel: string;
  /** 本会话是否正在生成或运行中。 */
  working: boolean;
  /** 是否已进入具体会话详情（首屏或空白草稿为 false）。 */
  inSessionDetail: boolean;
  /** 当前会话是否允许提交文字消息（只读或未就绪会话为 false）。 */
  writable: boolean;
  /** 本会话产生的目标总数（含已结束，用于常驻展示判断）。 */
  goalCount: number;
  /** 当前仍处于运行中/等待中的目标数量（用于数字角标）。 */
  goalRunningCount: number;
  /** 已派生的子代理总数（含历史名册补齐，用于常驻展示判断）。 */
  subagentCount: number;
  /** 当前仍在运行中的子代理数量（用于数字角标）。 */
  subagentRunningCount: number;
  /** 本会话后台任务总数（含已结束，用于常驻展示判断）。 */
  jobCount: number;
  /** 当前仍在运行中的后台任务数量（用于数字角标）。 */
  jobRunningCount: number;
}

import type { MobileWindowClass } from '../layout/windowClass';

export interface MobileConversationViewProps {
  /** 当前选中的会话；为空时进入首屏提问引导。 */
  selection: SessionSelection | null;
  /** 窗口尺寸分级。 */
  windowClass?: MobileWindowClass;
  /** 是否允许裸按 Enter 提交（结合外接物理键盘与设置项得出）。 */
  enterSubmits?: boolean;
  /** 当前所属工作区。 */
  workspace: WorkspaceItem | null;
  /** 主机连接标识，连接切换或重连时刷新远端配置。 */
  connectionKey: string;
  /** 配置变更序号，变化时重读模型目录。 */
  configRevision: number;
  /** 切换会话回调。 */
  onSelectSession: (selection: SessionSelection) => void;
  /** 上报当前会话运行态事实。 */
  onRuntimeFacts?: (facts: SessionRuntimeFacts) => void;
  /** 把「开始语音」暴露给宿主：首屏顶栏的电话按钮用它触发同一条链路。 */
  voiceStartHook?: (start: () => void) => void;
  /** 宿主请求收线（挂断电话）：令牌交给输入坞，与 Esc 走同一条 closeToIdle。 */
  voiceStopHook?: (stop: () => void) => void;
  /** 把整页重开动作交给宿主：顶栏刷新键与「回到前台」共用，重置投影并重订阅。 */
  reloadSessionHook?: (reload: () => void) => void;
  /** 是否处于矮屏横屏视口（height < 480）。 */
  shortViewport?: boolean;
  /** 把打开指标详情弹窗动作暴露给宿主顶栏。 */
  metricsOpenHook?: (open: () => void) => void;
  /** 输入坞里的「打电话」：宿主负责把界面切到通话页，语音链路仍由输入坞启动。 */
  onStartCall?: () => void;
  /** 顶部应用栏控制的目标表单开关。 */
  goalsOpen: boolean;
  /** 关闭目标表单回调。 */
  onCloseGoals: () => void;
  /** 顶部应用栏控制的子代理表单开关。 */
  subagentsOpen: boolean;
  /** 关闭子代理表单回调。 */
  onCloseSubagents: () => void;
  /** 顶部应用栏控制的后台任务面板开关。 */
  jobsOpen: boolean;
  /** 关闭后台任务面板回调。 */
  onCloseJobs: () => void;
  /** 向单一原生顶栏回传模型与运行态元数据。 */
  onMetaChange?: (meta: MobileConversationMeta) => void;
  /** 来自系统 Share Sheet 或剪贴板的待确认文本。 */
  incomingShareText?: string | null;
  /** 待确认文本来源（系统分享或剪贴板）。 */
  incomingShareSource?: 'share' | 'clipboard';
  /** 来自系统 Share Sheet 的已暂存图片附件。 */
  incomingShareAttachment?: AttachmentRef | null;
  /** 消费系统分享文本回调。 */
  onClearIncomingShareText?: () => void;
  /** 消费系统分享图片回调。 */
  onClearIncomingShareAttachment?: () => void;
  /** 从系统剪贴板导入文本进入分享确认卡片（复用同一意图分发流）。 */
  onClipboardShareText?: (text: string) => void;
  /** 当前全局待确认提问数量（用于首屏迎候台「待确认」快捷入口）。 */
  heroPendingCount?: number;
  /** 首屏迎候台点击「待确认」时跳转到对应待答会话。 */
  onOpenHeroPendingQuestion?: () => void;
  /** 向宿主暴露纯文本提交钩子，供全屏语音通话内「文字插话」直接投递当前会话。 */
  textSubmitHook?: (submit: (text: string) => void) => void;
  /** 本视图当前是否在前台可见（通话收成微岛并切去其他栏目时为 false，暂停首屏活态微动效）。 */
  stageVisible?: boolean;
}
