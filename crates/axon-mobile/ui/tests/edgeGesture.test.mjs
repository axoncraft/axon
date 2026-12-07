import test from 'node:test';
import assert from 'node:assert/strict';
import {
  classifyDrawerDrag,
  resolveDrawerSwipeAction,
  shouldStartDrawerSwipe,
} from '../src/layout/edgeGesture.ts';

test('Android 全面屏手势导航模式下避让左侧系统返回热区并支持左半屏呼出', () => {
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 16,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'gesture',
      gestureLeftPx: 24,
      viewportWidth: 393,
    }),
    false,
  );
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 30,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'gesture',
      gestureLeftPx: 24,
      viewportWidth: 393,
    }),
    false,
  );
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 44,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'gesture',
      gestureLeftPx: 24,
      viewportWidth: 393,
    }),
    true,
  );
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 160,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'gesture',
      gestureLeftPx: 24,
      viewportWidth: 393,
    }),
    true,
  );
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 320,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'gesture',
      gestureLeftPx: 24,
      viewportWidth: 393,
    }),
    false,
  );
});

test('三键导航、横向滚动区块与扩展宽屏的边界判断', () => {
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 48,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'buttons',
      gestureLeftPx: 0,
      viewportWidth: 390,
    }),
    true,
  );
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 44,
      drawerOpen: false,
      windowClass: 'compact',
      navMode: 'gesture',
      gestureLeftPx: 24,
      insideHorizontalScroller: true,
    }),
    false,
  );
  assert.equal(
    shouldStartDrawerSwipe({
      clientX: 18,
      drawerOpen: false,
      windowClass: 'expanded',
      navMode: 'buttons',
      gestureLeftPx: 0,
    }),
    false,
  );
});

test('方向锁优先放行纵向滚动，水平滑动才跟手驱动抽屉', () => {
  assert.equal(classifyDrawerDrag(4, 3, false), 'pending');
  assert.equal(classifyDrawerDrag(16, 22, false), 'vertical');
  assert.equal(classifyDrawerDrag(-24, 2, false), 'vertical');
  assert.equal(classifyDrawerDrag(24, 4, false), 'horizontal');
  assert.equal(classifyDrawerDrag(-24, 4, true), 'horizontal');
});

test('手势导航模式下要求更明确的横向位移比，避免斜滑误开抽屉', () => {
  assert.equal(
    resolveDrawerSwipeAction({ dx: 60, dy: 20, drawerOpen: false, navMode: 'gesture' }),
    null,
  );
  assert.equal(
    resolveDrawerSwipeAction({ dx: 72, dy: 20, drawerOpen: false, navMode: 'gesture' }),
    'open',
  );
  assert.equal(
    resolveDrawerSwipeAction({ dx: -64, dy: 12, drawerOpen: true, navMode: 'gesture' }),
    'close',
  );
});
