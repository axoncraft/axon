import type { ConnectionFact } from '@axon/ui-core/connectionState';
import type { ViewportInsetsState } from '../layout/useViewportInsets';
import type { MobileWindowClass, ViewportState } from '../layout/windowClass';

/*
 * 移动端主工作台的对外契约：宿主注入的连接事实、布局分级与建档入口。
 *
 * 单独成篇的理由与视图无关：这三项是移动壳与工作台之间唯一的接口面，
 * 抽出来后工作台文件只留布局与交互。
 */

export interface MobileWorkspaceHomeProps {
  /** 当前连接事实源。 */
  fact: ConnectionFact;
  /** 三档自适应布局分级。 */
  windowClass: MobileWindowClass;
  /** 完整五态与外设视口状态（未传时按 windowClass 兜底）。 */
  viewportState?: ViewportState;
  /** 由根壳层统一订阅的安全区、软键盘与输入法状态。 */
  viewportInsets?: ViewportInsetsState;
  /** 切换到新增连接建档页面。 */
  onOpenConnect: () => void;
}
