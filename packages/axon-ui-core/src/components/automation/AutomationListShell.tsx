import React from "react";
import { Panel } from "../ui/surfaces";

export interface AutomationListShellProps {
  /** 固定在顶部的工具区：搜索、筛选、任务选择。 */
  toolbar: React.ReactNode;
  /** 工具区与列表之间的页级回执（动作失败等）。 */
  banner?: React.ReactNode;
  /** 行区：只在这里滚动，不把整页拖走。 */
  children: React.ReactNode;
  /** 固定在底部的分页条。 */
  footer?: React.ReactNode;
  className?: string;
}

/**
 * 自动化页两个列表（任务与会话）共用的列表壳。
 *
 * 搜索、筛选、滚动与分页是同一套交互：工具区与分页条固定，只有行区在面板内
 * 滚动。两处各写一份容器，就会出现「一处能滚、一处滚不动」的漂移，因此这里
 * 收口成唯一实现，行区无条件 `overflow-y-auto`，不依赖容器查询。
 */
export const AutomationListShell: React.FC<AutomationListShellProps> = ({
  toolbar,
  banner,
  children,
  footer,
  className = "",
}) => (
  <Panel clip className={`@container flex min-h-0 flex-1 flex-col ${className}`}>
    <div className="shrink-0 space-y-2.5 p-3">{toolbar}</div>
    {banner !== undefined && <div className="shrink-0 px-3 pb-2">{banner}</div>}
    <div className="min-h-0 flex-1 overflow-y-auto scroll-visible">{children}</div>
    {footer}
  </Panel>
);
