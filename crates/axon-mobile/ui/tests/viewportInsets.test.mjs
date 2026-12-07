import test from 'node:test';
import assert from 'node:assert/strict';
import {
  computeKeyboardInset,
  isImeComposingKey,
  resolveEffectiveKeyboardInset,
} from '../src/layout/useViewportInsets.ts';

test('软键盘抬起超过阈值时计算底部避让高度，微小变化返回 0', () => {
  assert.equal(computeKeyboardInset(900, 580, 0), 320);
  assert.equal(computeKeyboardInset(900, 620, 20), 260);
  assert.equal(computeKeyboardInset(900, 870, 0), 0);
  assert.equal(computeKeyboardInset(Number.NaN, 500, 0), 0);
});

test('Android adjustResize 已压缩 WebView 时不再重复垫高，同时标记 keyboardVisible', () => {
  const res = resolveEffectiveKeyboardInset({
    windowInnerHeight: 605,
    viewportHeight: 605,
    viewportOffsetTop: 0,
    nativeImeBottom: 310,
    nativeRootHeight: 915,
  });
  assert.equal(res.keyboardInset, 0);
  assert.equal(res.nativeExtra, 0);
  assert.equal(res.keyboardVisible, true);
});

test('Android 未压缩 WebView（Edge-to-Edge 重叠 IME）时按原生 IME 高度扣除', () => {
  const res = resolveEffectiveKeyboardInset({
    windowInnerHeight: 915,
    viewportHeight: 915,
    viewportOffsetTop: 0,
    nativeImeBottom: 320,
    nativeRootHeight: 915,
  });
  assert.equal(res.keyboardInset, 320);
  assert.equal(res.nativeExtra, 320);
  assert.equal(res.keyboardVisible, true);
});

test('浏览器 visualViewport 压缩场景正常输出键盘避让值，收起后全部归零', () => {
  const opened = resolveEffectiveKeyboardInset({
    windowInnerHeight: 852,
    viewportHeight: 540,
    viewportOffsetTop: 0,
    nativeImeBottom: 0,
    nativeRootHeight: 0,
  });
  assert.equal(opened.keyboardInset, 312);
  assert.equal(opened.nativeExtra, 0);
  assert.equal(opened.keyboardVisible, true);

  const closed = resolveEffectiveKeyboardInset({
    windowInnerHeight: 852,
    viewportHeight: 852,
    viewportOffsetTop: 0,
    nativeImeBottom: 24,
    nativeRootHeight: 852,
  });
  assert.equal(closed.keyboardInset, 0);
  assert.equal(closed.nativeExtra, 0);
  assert.equal(closed.keyboardVisible, false);
});

test('中文等 IME 组词按键判定不受误伤', () => {
  assert.equal(isImeComposingKey({ isComposing: true }), true);
  assert.equal(isImeComposingKey({ nativeEvent: { isComposing: true } }), true);
  assert.equal(isImeComposingKey({ keyCode: 229 }), true);
  assert.equal(isImeComposingKey({ isComposing: false, keyCode: 13 }), false);
});
