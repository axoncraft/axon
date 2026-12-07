import { useRef, useState } from 'react';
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
}

/** 左侧抽屉边缘/左半屏实时跟手拖动与全面屏返回热区避让。 */
export function useDrawerSwipe({
  windowClass,
  drawerOpen,
  navMode,
  gestureLeft,
  onSetDrawerOpen,
}: UseDrawerSwipeOptions) {
  const swipeStartRef = useRef<{
    x: number;
    y: number;
    lock: 'pending' | 'horizontal' | 'vertical';
  } | null>(null);
  const [drawerDragOffset, setDrawerDragOffset] = useState<number | null>(null);

  const handleTouchStart = (event: React.TouchEvent<HTMLDivElement>): void => {
    const touch = event.touches[0];
    if (touch === undefined) return;
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest('[role="dialog"], [role="listbox"]') !== null) {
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
      swipeStartRef.current = { x: touch.clientX, y: touch.clientY, lock: 'pending' };
    } else {
      swipeStartRef.current = null;
    }
  };

  const handleTouchMove = (event: React.TouchEvent<HTMLDivElement>): void => {
    const state = swipeStartRef.current;
    const touch = event.touches[0];
    if (state === null || touch === undefined) return;
    const dx = touch.clientX - state.x;
    const dy = touch.clientY - state.y;
    if (state.lock === 'pending') {
      const next = classifyDrawerDrag(dx, dy, drawerOpen);
      if (next === 'vertical') {
        swipeStartRef.current = null;
        setDrawerDragOffset(null);
        return;
      }
      if (next === 'pending') return;
      state.lock = 'horizontal';
    }
    const base = drawerOpen ? 0 : -290;
    const nextOffset = Math.max(-290, Math.min(0, base + dx));
    setDrawerDragOffset(nextOffset);
  };

  const handleTouchEnd = (event: React.TouchEvent<HTMLDivElement>): void => {
    const start = swipeStartRef.current;
    swipeStartRef.current = null;
    setDrawerDragOffset(null);
    const touch = event.changedTouches[0];
    if (start === null || touch === undefined) return;
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    const action = resolveDrawerSwipeAction({
      dx,
      dy,
      drawerOpen,
      navMode,
    });
    if (action === 'open' || (!drawerOpen && start.lock === 'horizontal' && dx > 100)) {
      triggerHaptic('selection');
      onSetDrawerOpen(true);
    } else if (action === 'close' || (drawerOpen && start.lock === 'horizontal' && dx < -100)) {
      triggerHaptic('selection');
      onSetDrawerOpen(false);
    }
  };

  const handleTouchCancel = (): void => {
    swipeStartRef.current = null;
    setDrawerDragOffset(null);
  };

  return {
    drawerDragOffset,
    swipeHandlers: {
      onTouchStart: handleTouchStart,
      onTouchMove: handleTouchMove,
      onTouchEnd: handleTouchEnd,
      onTouchCancel: handleTouchCancel,
    },
  };
}
