import { invoke } from '@tauri-apps/api/core';
import type { MobileDeviceCapabilities, NativeInsetsPayload } from '@axon/ui-core/ipc';
import * as ipc from '@axon/ui-core/ipc';

export type MobileHapticKind = 'selection' | 'long_press' | 'confirm';

declare global {
  interface Window {
    __axonHandleBack?: () => boolean;
    __axonOnAppBackground?: () => void;
    __axonOnAppForeground?: () => void;
    __axonOnNewIntent?: () => void;
    __axonOnOpenUpdate?: () => void;
    __axonUpdateNativeInsets?: (payload: NativeInsetsPayload) => void;
    __axonUpdateDeviceCapabilities?: (caps: MobileDeviceCapabilities) => void;
  }
}

const backStack: Array<() => boolean> = [];
const backgroundListeners = new Set<() => void>();
const foregroundListeners = new Set<() => void>();
const newIntentListeners = new Set<() => void>();
const openUpdateListeners = new Set<() => void>();
const nativeInsetsListeners = new Set<(payload: NativeInsetsPayload) => void>();
const deviceCapabilitiesListeners = new Set<(caps: MobileDeviceCapabilities) => void>();

let latestNativeInsets: NativeInsetsPayload | null = null;
let latestDeviceCapabilities: MobileDeviceCapabilities | null = null;

function insetsEqual(a: NativeInsetsPayload | null, b: NativeInsetsPayload | null): boolean {
  if (a === b) return true;
  if (a === null || b === null) return false;
  return (
    a.safeTop === b.safeTop &&
    a.safeRight === b.safeRight &&
    a.safeBottom === b.safeBottom &&
    a.safeLeft === b.safeLeft &&
    a.imeBottom === b.imeBottom &&
    a.gestureLeft === b.gestureLeft &&
    a.gestureRight === b.gestureRight &&
    a.navMode === b.navMode &&
    a.rootWidth === b.rootWidth &&
    a.rootHeight === b.rootHeight
  );
}

/** 同步 Android 顶部状态栏与底部导航栏图标极性（纸白用深色图标，黑曜石用浅色图标）。 */
export function syncSystemBars(dark: boolean): void {
  void invoke('mobile_sync_system_bars', { dark }).catch(() => {
    // 浏览器预览或非 Android 平台忽略系统栏桥接。
  });
}

/** 触发一次轻量原生触觉反馈。 */
export function triggerHaptic(kind: MobileHapticKind = 'selection'): void {
  void invoke('mobile_haptic', { kind }).catch(() => {
    // 非移动原生环境静默退化。
  });
}

/**
 * 判断右键/长按原生网页菜单是否应当屏蔽。
 *
 * 选区优先：只要用户已划出文字，一律放行系统复制/全选/分享菜单；
 * 未形成选区时，仅放行真实输入框与 CSS 允许选中的正文，拦截控件与图片菜单。
 */
export function shouldSuppressContextMenu(
  tagName: string,
  insideSelectable: boolean,
  hasTextSelection = false,
): boolean {
  if (hasTextSelection) {
    return false;
  }
  const upper = tagName.trim().toUpperCase();
  if (upper === 'INPUT' || upper === 'TEXTAREA') {
    return false;
  }
  return !insideSelectable;
}

/** 长按保存相册的触发时长（毫秒）与移动容差（CSS 像素）。 */
export const IMAGE_LONG_PRESS_MS = 480;
export const IMAGE_LONG_PRESS_MOVE_TOLERANCE = 10;

/** 指针位移超出容差即判定为滚动，取消长按。 */
export function exceededLongPressMove(dx: number, dy: number): boolean {
  return Math.hypot(dx, dy) > IMAGE_LONG_PRESS_MOVE_TOLERANCE;
}

/** 从事件目标向上查找标记为「可保存到相册」的正文图片。 */
export function findSaveableImage(target: EventTarget | null): HTMLImageElement | null {
  if (!(target instanceof Element)) return null;
  const node = target.closest('img[data-axon-save-image]');
  return node instanceof HTMLImageElement && node.src.length > 0 ? node : null;
}

/** 长按瞬间拷出的图片快照：确认下载时不再依赖原 DOM 节点是否仍在。 */
export interface SaveableImageSnapshot {
  /** 图片可直接读取的地址（blob:/data:/http(s)）。 */
  src: string;
  /** 原始路径或说明文字，用于推导相册文件名。 */
  nameHint: string;
}

/** 从正文 img 元素生成保存快照。 */
export function snapshotSaveableImage(image: HTMLImageElement): SaveableImageSnapshot {
  return {
    src: image.currentSrc || image.src,
    nameHint: image.getAttribute('data-axon-save-image') ?? image.alt,
  };
}

const IMAGE_EXT_BY_MIME: Record<string, string> = {
  'image/png': 'png',
  'image/jpeg': 'jpg',
  'image/jpg': 'jpg',
  'image/webp': 'webp',
  'image/gif': 'gif',
  'image/bmp': 'bmp',
  'image/svg+xml': 'svg',
};

/** 从图片路径或说明文字推导相册文件名：去路径、去非法字符、按 MIME 补扩展名。 */
export function resolveImageSaveName(hint: string, mime: string): string {
  const ext = IMAGE_EXT_BY_MIME[mime.toLowerCase().split(';')[0]] ?? 'png';
  const tail = hint.split(/[\\/]/).pop() ?? '';
  const cleaned = tail
    .replace(/\?.*$/, '')
    .replace(/[<>:"|?*\x00-\x1f]/g, '')
    .replace(/\.[^.]+$/, '')
    .trim()
    .slice(0, 80);
  return `${cleaned.length > 0 ? cleaned : 'axon-image'}.${ext}`;
}

/** 读取图片 src 的原始字节与 MIME；data URL 手工解码，避免 CSP 拦截 fetch(data:)。 */
async function readImageBytes(src: string): Promise<{ bytes: Uint8Array; mime: string }> {
  if (src.startsWith('data:')) {
    const comma = src.indexOf(',');
    if (comma < 0) throw new Error('图片地址格式不正确');
    const mime = src.slice(5, comma).split(';')[0] || 'image/png';
    const binary = atob(src.slice(comma + 1));
    return { bytes: Uint8Array.from(binary, (ch) => ch.charCodeAt(0)), mime };
  }
  const response = await fetch(src);
  if (!response.ok) throw new Error('图片读取失败');
  const mime = response.headers.get('content-type')?.split(';')[0] || 'image/png';
  return { bytes: new Uint8Array(await response.arrayBuffer()), mime };
}

/** 把长按快照的正文图片交给移动端原生桥接保存到系统相册。 */
export async function saveImageToAlbum(snapshot: SaveableImageSnapshot): Promise<void> {
  const { bytes, mime } = await readImageBytes(snapshot.src);
  let binary = '';
  const chunk = 0x8000;
  for (let offset = 0; offset < bytes.length; offset += chunk) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk));
  }
  const name = resolveImageSaveName(snapshot.nameHint, mime);
  await invoke('mobile_save_image_to_album', { base64: btoa(binary), name, mime });
}

/** 分发当前系统返回动作（后进先出，由最顶层浮层优先消费）。 */
export function dispatchMobileBack(): boolean {
  for (let i = backStack.length - 1; i >= 0; i -= 1) {
    const handler = backStack[i];
    if (handler !== undefined && handler()) {
      return true;
    }
  }
  return false;
}

/** 注册系统返回拦截处理器，返回注销函数。 */
export function registerBackHandler(handler: () => boolean): () => void {
  backStack.push(handler);
  if (typeof window !== 'undefined') {
    window.__axonHandleBack = dispatchMobileBack;
  }
  return () => {
    const idx = backStack.lastIndexOf(handler);
    if (idx >= 0) {
      backStack.splice(idx, 1);
    }
    if (typeof window !== 'undefined' && backStack.length === 0) {
      window.__axonHandleBack = dispatchMobileBack;
    }
  };
}

/** 派发系统切后台信号（来电/锁屏/切出应用），用于 0 延迟释放麦克风与租约。 */
export function dispatchAppBackground(): void {
  for (const listener of backgroundListeners) {
    listener();
  }
}

/** 注册切后台实时回调，返回注销函数。 */
export function registerBackgroundHandler(handler: () => void): () => void {
  backgroundListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonOnAppBackground = dispatchAppBackground;
  }
  return () => {
    backgroundListeners.delete(handler);
  };
}

/** 派发系统回到前台信号。 */
export function dispatchAppForeground(): void {
  for (const listener of foregroundListeners) {
    listener();
  }
}

/** 注册回到前台实时回调，返回注销函数。 */
export function registerForegroundHandler(handler: () => void): () => void {
  foregroundListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonOnAppForeground = dispatchAppForeground;
  }
  return () => {
    foregroundListeners.delete(handler);
  };
}

/** 派发前台新 Intent（通知深链 / 分屏分享）到达事件。 */
export function dispatchNewIntent(): void {
  for (const listener of newIntentListeners) {
    listener();
  }
}

/** 注册前台新 Intent 实时刷新回调，返回注销函数。 */
export function registerNewIntentHandler(handler: () => void): () => void {
  newIntentListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonOnNewIntent = dispatchNewIntent;
  }
  return () => {
    newIntentListeners.delete(handler);
  };
}

/** 派发点击更新完成通知打开应用内更新弹层信号。 */
export function dispatchOpenUpdate(): void {
  for (const listener of openUpdateListeners) {
    listener();
  }
}

/** 注册打开应用内更新弹层回调，返回注销函数。 */
export function registerOpenUpdateHandler(handler: () => void): () => void {
  openUpdateListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonOnOpenUpdate = dispatchOpenUpdate;
  }
  return () => {
    openUpdateListeners.delete(handler);
  };
}

/** 派发原生安全区与输入法高度快照。 */
export function dispatchNativeInsets(payload: NativeInsetsPayload): void {
  latestNativeInsets = payload;
  for (const listener of nativeInsetsListeners) {
    listener(payload);
  }
}

/** 注册原生安全区实时更新回调（注册时若已有缓存会立即回放一次）。 */
export function registerNativeInsetsHandler(
  handler: (payload: NativeInsetsPayload) => void,
): () => void {
  nativeInsetsListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonUpdateNativeInsets = dispatchNativeInsets;
  }
  if (latestNativeInsets !== null) {
    handler(latestNativeInsets);
  }
  return () => {
    nativeInsetsListeners.delete(handler);
  };
}

/** 派发原生硬件键盘与导航模式探测结果。 */
export function dispatchDeviceCapabilities(caps: MobileDeviceCapabilities): void {
  latestDeviceCapabilities = caps;
  if (caps.insets !== null && !insetsEqual(caps.insets, latestNativeInsets)) {
    dispatchNativeInsets(caps.insets);
  }
  for (const listener of deviceCapabilitiesListeners) {
    listener(caps);
  }
}

/** 读取最近一次原生安全区与 IME 高度快照（无宿主数据时返回 null）。 */
export function readLatestNativeInsets(): NativeInsetsPayload | null {
  return latestNativeInsets;
}

/** 注册设备能力变更回调（含外接键盘插拔与系统导航模式变化）。 */
export function registerDeviceCapabilitiesHandler(
  handler: (caps: MobileDeviceCapabilities) => void,
): () => void {
  deviceCapabilitiesListeners.add(handler);
  if (typeof window !== 'undefined') {
    window.__axonUpdateDeviceCapabilities = dispatchDeviceCapabilities;
  }
  if (latestDeviceCapabilities !== null) {
    handler(latestDeviceCapabilities);
  }
  return () => {
    deviceCapabilitiesListeners.delete(handler);
  };
}

/** 读取最近一次原生设备能力快照（无宿主数据时返回 null）。 */
export function readLatestDeviceCapabilities(): MobileDeviceCapabilities | null {
  return latestDeviceCapabilities;
}

/** 主动向原生宿主拉取设备能力与缓存的安全区信息。 */
export async function fetchDeviceCapabilities(): Promise<MobileDeviceCapabilities | null> {
  try {
    const caps = await ipc.mobileDeviceCapabilities();
    dispatchDeviceCapabilities(caps);
    return caps;
  } catch {
    return null;
  }
}

if (typeof window !== 'undefined') {
  window.__axonHandleBack = dispatchMobileBack;
  window.__axonOnAppBackground = dispatchAppBackground;
  window.__axonOnAppForeground = dispatchAppForeground;
  window.__axonOnNewIntent = dispatchNewIntent;
  window.__axonOnOpenUpdate = dispatchOpenUpdate;
  window.__axonUpdateNativeInsets = dispatchNativeInsets;
  window.__axonUpdateDeviceCapabilities = dispatchDeviceCapabilities;
}
