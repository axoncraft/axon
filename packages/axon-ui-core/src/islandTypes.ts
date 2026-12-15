/*
 * 独立系统级桌面灵动岛与语音唤醒偏好的跨端类型定义。
 *
 * 从 `types.ts` 按领域拆出，保持类型模块内聚并严格控制在单文件行数上限内。
 */

/** 独立系统级桌面灵动岛停靠边缘。 */
export type IslandEdge = 'top' | 'bottom' | 'left' | 'right';

/** 灵动岛接收消息时的本地提示音风格。 */
export type IslandNotificationSound = 'knock' | 'chime' | 'bubble' | 'bell' | 'off';

/** 灵动岛消息语义色调。 */
export type IslandNotificationTone = 'ok' | 'warning' | 'danger' | 'info';

/** 灵动岛接管系统通知时收到的实时消息载荷。 */
export interface IslandNotificationPayload {
  /** 单调递增序号，用于每次新消息重播接收微动画与去重。 */
  seq: number;
  /** 消息类别：`turn` / `question` / `update` / `test`。 */
  kind: string;
  /** 语义色调：`ok` / `warning` / `danger` / `info`。 */
  tone: IslandNotificationTone;
  /** 通知标题。 */
  title: string;
  /** 通知摘要正文。 */
  body: string;
  /** 关联会话标识（点击卡片直达对应会话）。 */
  sessionId?: string | null;
  /** 非会话类动作（如 `open_settings`）。 */
  action?: string | null;
  /** 目标设置分区（如 `about`）。 */
  settingsSection?: string | null;
  /** 为真时仅播放接收微动画而不重复发声（如设置页已先播音的试听场景）。 */
  silent?: boolean;
  /** 投递时刻（毫秒时间戳）。 */
  atMs?: number;
}

/** 桌面灵动岛与唤醒词客户端偏好。 */
export interface IslandPreferences {
  /** 是否启用独立系统级桌面灵动岛浮窗。 */
  enabled: boolean;
  /** 停靠边缘：`top` / `bottom` / `left` / `right`。 */
  edge: IslandEdge;
  /** 沿停靠边缘的相对位置（万分比 `1000..=9000`，默认 `5000` 居中）。 */
  offsetPermille: number;
  /** 是否允许鼠标拖拽切换停靠边与位置。 */
  draggable: boolean;
  /** 待机静息时是否自动贴边微缩隐身。 */
  autoSleep: boolean;
  /** 灵动岛接收消息时的本地提示音风格。 */
  notificationSound?: IslandNotificationSound;
  /** 是否启用语音唤醒词直通灵动岛通话。 */
  wakeWordEnabled: boolean;
  /** 唤醒词列表（每行一个）。 */
  wakeWords: string[];
}

/** 当前桌面平台的独立浮窗能力探测结果。 */
export interface IslandCapability {
  /** 是否支持独立透明置顶浮窗精确定位。 */
  supported: boolean;
  /** 平台或显示协议标识。 */
  platform: string;
  /** 不支持时的中文说明。 */
  reason: string | null;
}
