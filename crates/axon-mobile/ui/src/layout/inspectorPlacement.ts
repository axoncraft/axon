export type InspectorPlacement = 'dock' | 'sheet';

export type InspectorTab = 'preview' | 'goals' | 'subagents' | 'jobs';

/** 主区右侧停靠面板的最小安全宽度（对话列 >= 400px 且面板 >= 340px + 分割余量）。 */
export const INSPECTOR_DOCK_MIN_WIDTH = 760;
export const INSPECTOR_MIN_WIDTH = 340;
export const INSPECTOR_MAX_WIDTH = 540;

/** 判断当前对话主区宽度是否允许以右侧停靠面板展开副视图。 */
export function resolveInspectorPlacement(containerWidth: number): InspectorPlacement {
  if (!Number.isFinite(containerWidth)) return 'sheet';
  return containerWidth >= INSPECTOR_DOCK_MIN_WIDTH ? 'dock' : 'sheet';
}

/** 根据容器实时宽度安全夹取停靠面板宽度，始终为正文区保留 >= 400px。 */
export function clampInspectorWidth(containerWidth: number, desiredWidth: number): number {
  if (!Number.isFinite(containerWidth) || containerWidth <= 0) {
    return INSPECTOR_MIN_WIDTH;
  }
  const maxByConversation = Math.max(INSPECTOR_MIN_WIDTH, Math.floor(containerWidth - 400));
  const upper = Math.min(INSPECTOR_MAX_WIDTH, Math.round(containerWidth * 0.48), maxByConversation);
  const target = Number.isFinite(desiredWidth) ? desiredWidth : Math.round(containerWidth * 0.44);
  return Math.max(INSPECTOR_MIN_WIDTH, Math.min(upper, Math.round(target)));
}
