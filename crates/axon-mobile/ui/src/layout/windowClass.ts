import { useEffect, useState } from 'react';
import {
  readLatestDeviceCapabilities,
  readLatestNativeInsets,
  registerDeviceCapabilitiesHandler,
  registerNativeInsetsHandler,
} from './nativeBridge';

/** 移动端与平板三档窗口尺寸分级（设计系统 §16.1）。 */
export type MobileWindowClass = 'compact' | 'medium' | 'expanded';

/** 指针输入模态：触控粗指针或鼠键细指针。 */
export type PointerModality = 'coarse' | 'fine';

/** 视口方向。 */
export type ViewportOrientation = 'portrait' | 'landscape';

/** 高度兜底阈值：低于该高度的横屏手机强制归入 `compact`，避免多栏压扁正文与输入区。 */
export const COMPACT_HEIGHT_CEILING = 480;
/** `Compact` 与 `Medium` 宽度分界（逻辑像素）。 */
export const MEDIUM_WIDTH_MIN = 600;
/** `Medium` 与 `Expanded` 宽度分界（逻辑像素）。 */
export const EXPANDED_WIDTH_MIN = 840;
/** `Ultra-Compact` 超窄屏阈值（逻辑像素）。 */
export const ULTRA_COMPACT_WIDTH_MAX = 380;

export interface ViewportState {
  windowClass: MobileWindowClass;
  ultraCompact: boolean;
  shortViewport: boolean;
  orientation: ViewportOrientation;
  pointerModality: PointerModality;
  hasPhysicalKeyboard: boolean;
}

/**
 * 按设计系统 §16.1 对逻辑像素视口进行三档布局分级。
 *
 * 任何 `height < 480` 的横屏手机（如 `915x412`）强制归入 `compact`。
 */
export function classifyWindow(width: number, height: number): MobileWindowClass {
  if (!Number.isFinite(width) || !Number.isFinite(height)) {
    return 'compact';
  }
  if (width < MEDIUM_WIDTH_MIN || height < COMPACT_HEIGHT_CEILING) {
    return 'compact';
  }
  if (width < EXPANDED_WIDTH_MIN) {
    return 'medium';
  }
  return 'expanded';
}

export interface ResolveViewportStateInput {
  width: number;
  height: number;
  pointerFine?: boolean;
  nativeHardwareKeyboard?: boolean;
}

/** 计算五态视口特性与外设模态完整状态。 */
export function resolveViewportState({
  width,
  height,
  pointerFine = false,
  nativeHardwareKeyboard = false,
}: ResolveViewportStateInput): ViewportState {
  const safeWidth = Number.isFinite(width) ? width : 0;
  const safeHeight = Number.isFinite(height) ? height : 0;
  const windowClass = classifyWindow(safeWidth, safeHeight);
  const pointerModality: PointerModality = pointerFine ? 'fine' : 'coarse';
  return {
    windowClass,
    ultraCompact: safeWidth > 0 && safeWidth < ULTRA_COMPACT_WIDTH_MAX,
    shortViewport: safeHeight > 0 && safeHeight < COMPACT_HEIGHT_CEILING,
    orientation: safeWidth >= safeHeight ? 'landscape' : 'portrait',
    pointerModality,
    hasPhysicalKeyboard: Boolean(nativeHardwareKeyboard || pointerFine),
  };
}

function queryPointerFine(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return window.matchMedia('(hover: hover) and (pointer: fine)').matches;
}

function viewportStateEqual(a: ViewportState, b: ViewportState): boolean {
  return (
    a.windowClass === b.windowClass &&
    a.ultraCompact === b.ultraCompact &&
    a.shortViewport === b.shortViewport &&
    a.orientation === b.orientation &&
    a.pointerModality === b.pointerModality &&
    a.hasPhysicalKeyboard === b.hasPhysicalKeyboard
  );
}

/** 根据软键盘状态解析用于窗口分级、矮屏与方向判定的稳定基准高度。 */
export function resolveClassificationHeight(
  innerWidth: number,
  innerHeight: number,
  nativeRootHeight: number | null,
  keyboardOpen: boolean,
  cachedBase: { width: number; height: number } | null,
): { height: number; nextBase: { width: number; height: number } } {
  if (nativeRootHeight !== null && Number.isFinite(nativeRootHeight) && nativeRootHeight > 0) {
    return {
      height: nativeRootHeight,
      nextBase: { width: innerWidth, height: nativeRootHeight },
    };
  }
  if (keyboardOpen && cachedBase !== null && Math.abs(cachedBase.width - innerWidth) <= 2) {
    return { height: cachedBase.height, nextBase: cachedBase };
  }
  return {
    height: innerHeight,
    nextBase: { width: innerWidth, height: innerHeight },
  };
}

function readViewportState(
  nativeHardwareKeyboard = false,
  cachedBase: { width: number; height: number } | null = null,
): { state: ViewportState; nextBase: { width: number; height: number } } {
  if (typeof window === 'undefined') {
    const state = resolveViewportState({
      width: 412,
      height: 915,
      pointerFine: false,
      nativeHardwareKeyboard,
    });
    return { state, nextBase: { width: 412, height: 915 } };
  }
  const width = window.innerWidth;
  const nativeInsets = readLatestNativeInsets();
  const keyboardOpen =
    typeof document !== 'undefined' &&
    document.documentElement.dataset.keyboardOpen === 'true';
  const { height, nextBase } = resolveClassificationHeight(
    width,
    window.innerHeight,
    nativeInsets?.rootHeight ?? null,
    keyboardOpen,
    cachedBase,
  );
  return {
    state: resolveViewportState({
      width,
      height,
      pointerFine: queryPointerFine(),
      nativeHardwareKeyboard,
    }),
    nextBase,
  };
}

function syncDocumentDataset(state: ViewportState): void {
  if (typeof document === 'undefined') return;
  const dataset = document.documentElement.dataset;
  dataset.layoutClass = state.windowClass;
  dataset.ultraCompact = state.ultraCompact ? 'true' : 'false';
  dataset.shortViewport = state.shortViewport ? 'true' : 'false';
  dataset.orientation = state.orientation;
  dataset.pointer = state.pointerModality;
  dataset.physicalKeyboard = state.hasPhysicalKeyboard ? 'true' : 'false';
}

/** 实时跟踪五态视口特性与外设模态，并将结论同步到根属性。 */
export function useViewportState(): ViewportState {
  const [state, setState] = useState<ViewportState>(
    () => readViewportState(readLatestDeviceCapabilities()?.hasHardwareKeyboard ?? false).state,
  );

  useEffect(() => {
    let nativeHardwareKeyboard = readLatestDeviceCapabilities()?.hasHardwareKeyboard ?? false;
    let cachedBase: { width: number; height: number } | null = null;
    const sync = (): void => {
      const resolved = readViewportState(nativeHardwareKeyboard, cachedBase);
      cachedBase = resolved.nextBase;
      setState((prev) => (viewportStateEqual(prev, resolved.state) ? prev : resolved.state));
      syncDocumentDataset(resolved.state);
    };
    sync();

    const mq =
      typeof window !== 'undefined' && typeof window.matchMedia === 'function'
        ? window.matchMedia('(hover: hover) and (pointer: fine)')
        : null;
    const onPointerChange = (): void => sync();
    mq?.addEventListener('change', onPointerChange);
    window.addEventListener('resize', sync);
    const offInsets = registerNativeInsetsHandler(() => sync());
    const offCaps = registerDeviceCapabilitiesHandler((caps) => {
      nativeHardwareKeyboard = caps.hasHardwareKeyboard;
      sync();
    });

    return () => {
      mq?.removeEventListener('change', onPointerChange);
      window.removeEventListener('resize', sync);
      offInsets();
      offCaps();
    };
  }, []);

  return state;
}

/** 实时跟踪窗口尺寸三档分级（`useViewportState` 的轻量视图）。 */
export function useWindowClass(): MobileWindowClass {
  return useViewportState().windowClass;
}
