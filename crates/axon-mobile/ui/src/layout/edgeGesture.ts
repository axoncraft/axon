import type { MobileWindowClass } from './windowClass';

export interface DrawerSwipeCheckInput {
  clientX: number;
  drawerOpen: boolean;
  windowClass: MobileWindowClass;
  navMode?: 'gesture' | 'buttons' | 'unknown';
  gestureLeftPx?: number;
  viewportWidth?: number;
  insideHorizontalScroller?: boolean;
}

/** 系统左侧返回手势额外保留的安全保护边距（逻辑像素）。 */
export const SYSTEM_GESTURE_EXCLUSION_PADDING = 8;

/**
 * 判断触摸起点是否允许接管侧栏抽屉开关。
 *
 * Android 全面屏手势导航下避开左侧系统返回热区，同时把允许启动区间放宽至左半屏，
 * 避免与代码块/表格横向滚动冲突，让单手拇指从正文左半区域也能顺滑呼出抽屉。
 */
export function shouldStartDrawerSwipe({
  clientX,
  drawerOpen,
  windowClass,
  navMode = 'unknown',
  gestureLeftPx = 0,
  viewportWidth = 390,
  insideHorizontalScroller = false,
}: DrawerSwipeCheckInput): boolean {
  if (insideHorizontalScroller) {
    return false;
  }
  if (drawerOpen) {
    return true;
  }
  if (windowClass === 'expanded') {
    return false;
  }
  const safeViewportW = Number.isFinite(viewportWidth) ? Math.max(240, viewportWidth) : 390;
  const safeGestureLeft = Number.isFinite(gestureLeftPx) ? Math.max(0, gestureLeftPx) : 0;
  if (navMode === 'gesture') {
    const minSwipeX = (safeGestureLeft > 0 ? safeGestureLeft : 24) + SYSTEM_GESTURE_EXCLUSION_PADDING;
    const maxSwipeX = Math.max(minSwipeX + 120, Math.round(safeViewportW * 0.55));
    return clientX > minSwipeX && clientX <= maxSwipeX;
  }
  const maxButtonStart = Math.max(48, Math.round(safeViewportW * 0.25));
  return clientX <= maxButtonStart;
}

export type DrawerDragDirection = 'pending' | 'horizontal' | 'vertical';

/** 识别手指滑动意图，优先让位给页面纵向滚动。 */
export function classifyDrawerDrag(
  dx: number,
  dy: number,
  drawerOpen: boolean,
): DrawerDragDirection {
  const absX = Math.abs(dx);
  const absY = Math.abs(dy);
  if (absX < 10 && absY < 10) {
    return 'pending';
  }
  if (absY >= absX * 0.8) {
    return 'vertical';
  }
  if (!drawerOpen && dx < 0) {
    return 'vertical';
  }
  if (drawerOpen && dx > 0) {
    return 'vertical';
  }
  return 'horizontal';
}

export interface DrawerSwipeDeltaInput {
  dx: number;
  dy: number;
  drawerOpen: boolean;
  navMode?: 'gesture' | 'buttons' | 'unknown';
}

/** 判断滑屏结束时是否达到切换抽屉阈值。 */
export function resolveDrawerSwipeAction({
  dx,
  dy,
  drawerOpen,
  navMode = 'unknown',
}: DrawerSwipeDeltaInput): 'open' | 'close' | null {
  const ratio = navMode === 'gesture' ? 2.0 : 1.4;
  if (Math.abs(dx) <= Math.abs(dy) * ratio) {
    return null;
  }
  if (!drawerOpen && dx > (navMode === 'gesture' ? 64 : 56)) {
    return 'open';
  }
  if (drawerOpen && dx < -56) {
    return 'close';
  }
  return null;
}
