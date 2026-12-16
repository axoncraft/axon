import { useEffect, useRef } from 'react';
import type React from 'react';
import {
  classifyDrawerDrag,
  resolveDrawerSwipeAction,
  shouldStartDrawerSwipe,
} from '../layout/edgeGesture';
import { triggerHaptic } from '../layout/nativeBridge';
import type { MobileWindowClass } from '../layout/windowClass';

export interface UseDrawerSwipeOptions {
  windowClass: MobileWindowClass;
  drawerOpen: boolean;
  navMode: 'gesture' | 'buttons' | 'unknown';
  gestureLeft: number;
  onSetDrawerOpen: React.Dispatch<React.SetStateAction<boolean>>;
  /**
   * 实时把跟手偏移（-290..0，null 表示收手复位）直接写入抽屉 DOM 合成层，
   * 避免手势拖动每像素触发整个 MobileWorkspaceLayout 重渲染。
   */
  onDragOffset?: (offsetX: number | null) => void;
}

function findTouchById(list: React.TouchList, id: number): React.Touch | undefined {
  for (let i = 0; i < list.length; i += 1) {
    const item = list[i];
    if (item !== undefined && item.identifier === id) {
      return item;
    }
  }
  return undefined;
}

/** 左侧抽屉边缘/左半屏实时跟手拖动与全面屏返回热区避让（拖动期间零 React 重渲染）。 */
export function useDrawerSwipe({
  windowClass,
  drawerOpen,
  navMode,
  gestureLeft,
  onSetDrawerOpen,
  onDragOffset,
}: UseDrawerSwipeOptions) {
  const swipeStartRef = useRef<{
    id: number;
    x: number;
    y: number;
    lock: 'pending' | 'horizontal' | 'vertical';
  } | null>(null);
  const onDragOffsetRef = useRef(onDragOffset);
  onDragOffsetRef.current = onDragOffset;

  useEffect(() => {
    if (windowClass === 'expanded') {
      swipeStartRef.current = null;
      onDragOffsetRef.current?.(null);
    }
  }, [windowClass]);

  const handleTouchStart = (event: React.TouchEvent<HTMLDivElement>): void => {
    if (event.touches.length !== 1) {
      swipeStartRef.current = null;
      onDragOffsetRef.current?.(null);
      return;
    }
    const touch = event.touches[0];
    if (touch === undefined) return;
    const target = event.target instanceof Element ? event.target : null;
    if (
      target?.closest(
        'input, textarea, select, [contenteditable], [role="slider"], [role="menu"], [role="dialog"], [role="listbox"]',
      ) !== null
    ) {
      swipeStartRef.current = null;
      return;
    }
    const sel = window.getSelection();
    if (sel !== null && !sel.isCollapsed) {
      swipeStartRef.current = null;
      return;
    }
    const insideHorizontalScroller =
      target?.closest('pre, table, .mobile-scroll-x, [data-horizontal-scroll]') !== null;
    if (
      shouldStartDrawerSwipe({
        clientX: touch.clientX,
        drawerOpen,
        windowClass,
        navMode,
        gestureLeftPx: gestureLeft,
        viewportWidth: window.innerWidth,
        insideHorizontalScroller,
      })
    ) {
      swipeStartRef.current = {
        id: touch.identifier,
        x: touch.clientX,
        y: touch.clientY,
        lock: 'pending',
      };
    } else {
      swipeStartRef.current = null;
    }
  };

  const handleTouchMove = (event: React.TouchEvent<HTMLDivElement>): void => {
    const state = swipeStartRef.current;
    if (state === null) return;
    if (event.touches.length > 1) {
      swipeStartRef.current = null;
      onDragOffsetRef.current?.(null);
      return;
    }
    const touch = findTouchById(event.touches, state.id);
    if (touch === undefined) return;
    const dx = touch.clientX - state.x;
    const dy = touch.clientY - state.y;
    if (state.lock === 'pending') {
      const next = classifyDrawerDrag(dx, dy, drawerOpen);
      if (next === 'vertical') {
        swipeStartRef.current = null;
        onDragOffsetRef.current?.(null);
        return;
      }
      if (next === 'pending') return;
      state.lock = 'horizontal';
    }
    const base = drawerOpen ? 0 : -290;
    const nextOffset = Math.max(-290, Math.min(0, base + dx));
    onDragOffsetRef.current?.(nextOffset);
  };

  const handleTouchEnd = (event: React.TouchEvent<HTMLDivElement>): void => {
    const start = swipeStartRef.current;
    if (start === null) {
      onDragOffsetRef.current?.(null);
      return;
    }
    const touch = findTouchById(event.changedTouches, start.id);
    if (touch === undefined) return;
    swipeStartRef.current = null;
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    const action = resolveDrawerSwipeAction({
      dx,
      dy,
      drawerOpen,
      navMode,
    });
    if (action === 'open') {
      triggerHaptic('selection');
      onSetDrawerOpen(true);
      // 交由 MobileDrawerOverlay 的 useLayoutEffect([open]) 在类名切换同帧清掉内联位移，杜绝单帧回跳闪烁。
      return;
    }
    if (action === 'close') {
      triggerHaptic('selection');
      onSetDrawerOpen(false);
      return;
    }
    onDragOffsetRef.current?.(null);
  };

  const handleTouchCancel = (): void => {
    swipeStartRef.current = null;
    onDragOffsetRef.current?.(null);
  };

  return {
    swipeHandlers: {
      onTouchStart: handleTouchStart,
      onTouchMove: handleTouchMove,
      onTouchEnd: handleTouchEnd,
      onTouchCancel: handleTouchCancel,
    },
  };
}
