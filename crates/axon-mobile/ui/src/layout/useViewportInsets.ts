import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { NativeInsetsPayload } from '@axon/ui-core/ipc';
import {
  fetchDeviceCapabilities,
  registerBackgroundHandler,
  registerNativeInsetsHandler,
} from './nativeBridge';

const KEYBOARD_THRESHOLD_PX = 48;

/**
 * 计算移动端软键盘抬起导致的底部避让高度（逻辑像素）。
 *
 * 使用 `window.innerHeight - visualViewport.height - visualViewport.offsetTop`，
 * 仅在合理键盘高度差（>= 48px）时生效，避免浏览器地址栏抖动引起误触。
 */
export function computeKeyboardInset(
  windowInnerHeight: number,
  viewportHeight: number,
  viewportOffsetTop = 0,
): number {
  if (!Number.isFinite(windowInnerHeight) || !Number.isFinite(viewportHeight)) {
    return 0;
  }
  const safeOffset = Number.isFinite(viewportOffsetTop) ? Math.max(0, viewportOffsetTop) : 0;
  const delta = Math.round(windowInnerHeight - viewportHeight - safeOffset);
  return delta >= KEYBOARD_THRESHOLD_PX ? delta : 0;
}

export interface EffectiveKeyboardInsetInput {
  windowInnerHeight: number;
  viewportHeight: number;
  viewportOffsetTop?: number;
  nativeImeBottom?: number;
  nativeRootHeight?: number;
}

/**
 * 结合浏览器 `visualViewport` 与原生 `WindowInsetsCompat.ime()` 计算不重复垫高的有效避让值。
 *
 * Android 开启 `adjustResize` 时 WebView 本身会被系统压缩高度，此时 `nativeRootHeight - viewportHeight`
 * 已覆盖了部分或全部键盘高度，必须扣除以避免输入坞上方出现双倍空白。
 */
export function resolveEffectiveKeyboardInset({
  windowInnerHeight,
  viewportHeight,
  viewportOffsetTop = 0,
  nativeImeBottom = 0,
  nativeRootHeight = 0,
}: EffectiveKeyboardInsetInput): {
  keyboardInset: number;
  keyboardVisible: boolean;
  nativeExtra: number;
} {
  const vvDelta = computeKeyboardInset(windowInnerHeight, viewportHeight, viewportOffsetTop);
  const safeNativeIme = Number.isFinite(nativeImeBottom) ? Math.max(0, Math.round(nativeImeBottom)) : 0;
  const safeRootHeight = Number.isFinite(nativeRootHeight) ? Math.max(0, Math.round(nativeRootHeight)) : 0;

  let nativeExtra = 0;
  if (safeNativeIme >= KEYBOARD_THRESHOLD_PX) {
    const alreadyResized =
      safeRootHeight > 0 && Number.isFinite(viewportHeight)
        ? Math.max(0, Math.round(safeRootHeight - viewportHeight))
        : 0;
    const remainder = Math.max(0, safeNativeIme - alreadyResized);
    nativeExtra = remainder >= KEYBOARD_THRESHOLD_PX ? remainder : 0;
  }

  const keyboardInset = Math.max(vvDelta, nativeExtra);
  const keyboardVisible = keyboardInset > 0 || safeNativeIme >= KEYBOARD_THRESHOLD_PX;
  return { keyboardInset, keyboardVisible, nativeExtra };
}

/** 判定键盘事件是否仍处于中文/日文 IME 组合输入态。 */
export function isImeComposingKey(event: {
  isComposing?: boolean;
  keyCode?: number;
  nativeEvent?: { isComposing?: boolean };
}): boolean {
  return (
    event.isComposing === true ||
    event.nativeEvent?.isComposing === true ||
    event.keyCode === 229
  );
}

export interface ViewportInsetsState {
  /** 当前额外需要的软键盘避让高度（px）；收起或由原生 adjustResize 完全承载时为 0。 */
  keyboardInset: number;
  /** 软键盘当前是否处于弹起状态（即使由 adjustResize 承担高度也为 true）。 */
  keyboardVisible: boolean;
  /** 是否正处于中文等 IME 组词阶段。 */
  imeComposing: boolean;
  /** 左侧系统返回手势区宽度（px）。 */
  gestureLeft: number;
  /** 系统导航模式。 */
  navMode: 'gesture' | 'buttons' | 'unknown';
}

function applyNativeInsetVars(payload: NativeInsetsPayload): void {
  const style = document.documentElement.style;
  style.setProperty('--native-safe-top', `${Math.max(0, Math.round(payload.safeTop))}px`);
  style.setProperty('--native-safe-right', `${Math.max(0, Math.round(payload.safeRight))}px`);
  style.setProperty('--native-safe-bottom', `${Math.max(0, Math.round(payload.safeBottom))}px`);
  style.setProperty('--native-safe-left', `${Math.max(0, Math.round(payload.safeLeft))}px`);
  style.setProperty('--native-ime-bottom', `${Math.max(0, Math.round(payload.imeBottom))}px`);
  style.setProperty('--native-gesture-left', `${Math.max(0, Math.round(payload.gestureLeft))}px`);
  style.setProperty('--native-gesture-right', `${Math.max(0, Math.round(payload.gestureRight))}px`);
}

/**
 * 订阅 `visualViewport` 尺寸变化、原生 WindowInsets 与 IME 组词事件、页面前后台可见态。
 *
 * 通过 `visualViewport.onscroll` 复位意外偏移，不注册全局窗口滚动监听器。
 */
export function useViewportInsets(): ViewportInsetsState {
  const [keyboardInset, setKeyboardInset] = useState(0);
  const [keyboardVisible, setKeyboardVisible] = useState(false);
  const [imeComposing, setImeComposing] = useState(false);
  const [gestureLeft, setGestureLeft] = useState(0);
  const [navMode, setNavMode] = useState<'gesture' | 'buttons' | 'unknown'>('unknown');

  useEffect(() => {
    let latestNative: NativeInsetsPayload | null = null;

    const updateInset = (): void => {
      const vv = window.visualViewport;
      const viewportHeight =
        vv !== undefined && vv !== null ? vv.height : window.innerHeight;
      const offsetTop = vv !== undefined && vv !== null ? vv.offsetTop : 0;

      const resolved = resolveEffectiveKeyboardInset({
        windowInnerHeight: window.innerHeight,
        viewportHeight,
        viewportOffsetTop: offsetTop,
        nativeImeBottom: latestNative?.imeBottom ?? 0,
        nativeRootHeight: latestNative?.rootHeight ?? 0,
      });

      setKeyboardInset(resolved.keyboardInset);
      setKeyboardVisible(resolved.keyboardVisible);

      const appViewportHeight = Math.max(1, Math.round(viewportHeight - resolved.nativeExtra));
      const style = document.documentElement.style;
      style.setProperty('--keyboard-inset', `${resolved.keyboardInset}px`);
      style.setProperty(
        '--effective-safe-bottom',
        resolved.keyboardVisible ? '0px' : 'var(--safe-bottom)',
      );
      style.setProperty('--app-viewport-height', `${appViewportHeight}px`);
      document.documentElement.dataset.keyboardOpen = resolved.keyboardVisible
        ? 'true'
        : 'false';
    };

    const onViewportScroll = (): void => {
      if (window.scrollY !== 0 || window.scrollX !== 0) {
        window.scrollTo(0, 0);
      }
      updateInset();
    };

    const onCompStart = (): void => setImeComposing(true);
    const onCompEnd = (): void => setImeComposing(false);
    const onFocusOutResetComp = (): void => setImeComposing(false);
    const releaseMicOnBackground = (): void => {
      void invoke('mobile_set_foreground', { foreground: false }).catch(() => {});
      void invoke('voice_cancel', { reason: 'client_close' }).catch(() => {});
    };
    const onVisibility = (): void => {
      const foreground = !document.hidden;
      void invoke('mobile_set_foreground', { foreground }).catch(() => {
        /* 预览环境无宿主页签状态时忽略 */
      });
      if (!foreground) {
        setImeComposing(false);
        void invoke('voice_cancel', { reason: 'client_close' }).catch(() => {});
      } else {
        void fetchDeviceCapabilities();
      }
    };

    updateInset();
    onVisibility();
    void fetchDeviceCapabilities();

    const vv = window.visualViewport;
    const prevVvScroll = vv ? vv.onscroll : null;
    if (vv) {
      vv.onscroll = (event: Event) => {
        onViewportScroll();
        if (typeof prevVvScroll === 'function') {
          prevVvScroll.call(vv, event);
        }
      };
    }

    const offNativeInsets = registerNativeInsetsHandler((payload) => {
      latestNative = payload;
      applyNativeInsetVars(payload);
      setGestureLeft(Math.max(0, Math.round(payload.gestureLeft)));
      setNavMode(payload.navMode);
      updateInset();
    });

    vv?.addEventListener('resize', updateInset);
    window.addEventListener('resize', updateInset);
    window.addEventListener('pagehide', releaseMicOnBackground);
    document.addEventListener('compositionstart', onCompStart);
    document.addEventListener('compositionend', onCompEnd);
    document.addEventListener('compositioncancel', onCompEnd);
    document.addEventListener('blur', onFocusOutResetComp, true);
    document.addEventListener('visibilitychange', onVisibility);
    const offBackground = registerBackgroundHandler(releaseMicOnBackground);

    return () => {
      if (vv) {
        vv.onscroll = prevVvScroll;
      }
      vv?.removeEventListener('resize', updateInset);
      window.removeEventListener('resize', updateInset);
      window.removeEventListener('pagehide', releaseMicOnBackground);
      document.removeEventListener('compositionstart', onCompStart);
      document.removeEventListener('compositionend', onCompEnd);
      document.removeEventListener('compositioncancel', onCompEnd);
      document.removeEventListener('blur', onFocusOutResetComp, true);
      document.removeEventListener('visibilitychange', onVisibility);
      offBackground();
      offNativeInsets();
      const style = document.documentElement.style;
      style.removeProperty('--keyboard-inset');
      style.removeProperty('--effective-safe-bottom');
      style.removeProperty('--app-viewport-height');
      delete document.documentElement.dataset.keyboardOpen;
    };
  }, []);

  return { keyboardInset, keyboardVisible, imeComposing, gestureLeft, navMode };
}
