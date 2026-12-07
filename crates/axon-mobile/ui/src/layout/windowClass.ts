import { useEffect, useState } from 'react';
import {
  readLatestDeviceCapabilities,
  registerDeviceCapabilitiesHandler,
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

function readViewportState(nativeHardwareKeyboard = false): ViewportState {
  if (typeof window === 'undefined') {
    return resolveViewportState({
      width: 412,
      height: 915,
      pointerFine: false,
      nativeHardwareKeyboard,
    });
  }
  return resolveViewportState({
    width: window.innerWidth,
    height: window.innerHeight,
    pointerFine: queryPointerFine(),
    nativeHardwareKeyboard,
  });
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
  const [state, setState] = useState<ViewportState>(() =>
    readViewportState(readLatestDeviceCapabilities()?.hasHardwareKeyboard ?? false),
  );

  useEffect(() => {
    let nativeHardwareKeyboard = readLatestDeviceCapabilities()?.hasHardwareKeyboard ?? false;
    const sync = (): void => {
      const next = readViewportState(nativeHardwareKeyboard);
      setState(next);
      syncDocumentDataset(next);
    };
    sync();

    const mq =
      typeof window !== 'undefined' && typeof window.matchMedia === 'function'
        ? window.matchMedia('(hover: hover) and (pointer: fine)')
        : null;
    const onPointerChange = (): void => sync();
    mq?.addEventListener('change', onPointerChange);
    window.addEventListener('resize', sync);
    const offCaps = registerDeviceCapabilitiesHandler((caps) => {
      nativeHardwareKeyboard = caps.hasHardwareKeyboard;
      sync();
    });

    return () => {
      mq?.removeEventListener('change', onPointerChange);
      window.removeEventListener('resize', sync);
      offCaps();
    };
  }, []);

  return state;
}

/** 实时跟踪窗口尺寸三档分级（`useViewportState` 的轻量视图）。 */
export function useWindowClass(): MobileWindowClass {
  return useViewportState().windowClass;
}
