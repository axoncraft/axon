import { callRaw, isDesktopHost, isNativeHost } from './backend';
import { backendError } from './errors';
import { getHostBridge } from './hostBridge';

/*
 * 剪贴板跨端读写入口。
 *
 * 1. 优先走原生宿主 IPC（桌面走 arboard，移动 Android 走 ClipboardManager），
 *    使用 callRaw 避免本地剪贴板异常误触发远端网关断连探测。
 * 2. 桌面宿主失败时直接上抛，维持既有桌面契约（不回退网页剪贴板）。
 * 3. iOS（WKWebView）、移动浏览器与已探测不支持原生桥接的非桌面宿主，直接在当前用户手势
 *    同步执行期内优先触发网页剪贴板（navigator.clipboard / 隐藏只读 textarea），避免跨两次
 *    await/IPC 往返后丢失瞬时用户激活（Transient User Activation）。
 */

const unsupportedNativeBridges = new WeakSet<object>();

function isIosLikeUserAgent(): boolean {
  if (typeof navigator === 'undefined') return false;
  const ua = navigator.userAgent ?? '';
  if (/iPhone|iPad|iPod/i.test(ua)) return true;
  // iPadOS 桌面模式 UA 会伪装为 Macintosh，但 maxTouchPoints > 1
  return /Macintosh/i.test(ua) && (navigator.maxTouchPoints ?? 0) > 1;
}

function currentBridgeKey(): object | null {
  const bridge = getHostBridge();
  if (bridge !== null && typeof bridge === 'object') return bridge;
  if (typeof window !== 'undefined' && typeof window === 'object') return window;
  return null;
}

function hasUnsupportedNativeBridge(): boolean {
  const key = currentBridgeKey();
  return key !== null && unsupportedNativeBridges.has(key);
}

function markBridgeUnsupportedIfMissing(failure: unknown): void {
  const key = currentBridgeKey();
  if (key === null) return;
  const message = failure instanceof Error ? failure.message : String(failure ?? '');
  if (message.includes('未启用') || message.includes('unsupported') || message.includes('not found')) {
    unsupportedNativeBridges.add(key);
  }
}

function shouldPreferWebClipboardFirst(): boolean {
  if (isDesktopHost()) return false;
  return !isNativeHost() || isIosLikeUserAgent() || hasUnsupportedNativeBridge();
}

function copyViaHiddenTextarea(text: string): boolean {
  if (typeof document === 'undefined' || document.body === null) return false;

  const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const selection = typeof window !== 'undefined' ? window.getSelection() : null;
  const savedRanges: Range[] = [];
  if (selection !== null) {
    for (let i = 0; i < selection.rangeCount; i += 1) {
      savedRanges.push(selection.getRangeAt(i).cloneRange());
    }
  }

  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.readOnly = true;
  textarea.inputMode = 'none';
  textarea.setAttribute('aria-hidden', 'true');
  textarea.tabIndex = -1;
  textarea.style.position = 'fixed';
  textarea.style.top = '0';
  textarea.style.left = '0';
  textarea.style.width = '1px';
  textarea.style.height = '1px';
  textarea.style.padding = '0';
  textarea.style.border = '0';
  textarea.style.opacity = '0';
  textarea.style.pointerEvents = 'none';

  document.body.appendChild(textarea);
  let copied = false;
  try {
    textarea.focus({ preventScroll: true });
    textarea.select();
    textarea.setSelectionRange(0, textarea.value.length);
    copied = typeof document.execCommand === 'function' && document.execCommand('copy');
  } catch {
    copied = false;
  } finally {
    textarea.remove();
    if (selection !== null) {
      selection.removeAllRanges();
      for (const range of savedRanges) {
        selection.addRange(range);
      }
    }
    if (active !== null && active.isConnected) {
      active.focus({ preventScroll: true });
    }
  }
  return copied;
}

async function writeClipboardWebFallback(text: string): Promise<boolean> {
  const canUseAsyncClipboard =
    typeof navigator !== 'undefined' &&
    navigator.clipboard !== undefined &&
    typeof navigator.clipboard.writeText === 'function' &&
    (typeof window === 'undefined' || window.isSecureContext !== false);

  if (canUseAsyncClipboard) {
    // 在发起任何 await 之前同步触发 writeText，确保保留 iOS WebKit 的瞬时用户手势上下文。
    const writePromise = navigator.clipboard.writeText(text);
    try {
      await writePromise;
      return true;
    } catch {
      // 网页剪贴板在未获焦点或权限受限时继续回退只读选区复制。
    }
  }
  return copyViaHiddenTextarea(text);
}

async function readClipboardWebFallback(): Promise<string | null> {
  if (
    typeof navigator !== 'undefined' &&
    navigator.clipboard !== undefined &&
    typeof navigator.clipboard.readText === 'function'
  ) {
    try {
      return await navigator.clipboard.readText();
    } catch {
      return null;
    }
  }
  return null;
}

/** 读取剪贴板文本；剪贴板为空时返回空串。 */
export async function clipboardReadText(): Promise<string> {
  if (shouldPreferWebClipboardFirst()) {
    const fallback = await readClipboardWebFallback();
    if (fallback !== null) return fallback;
    if (!isNativeHost()) {
      throw new Error('当前环境不支持读取剪贴板');
    }
  }
  try {
    return await callRaw<string>('clipboard_read_text');
  } catch (failure) {
    if (!isDesktopHost()) {
      markBridgeUnsupportedIfMissing(failure);
      const fallback = await readClipboardWebFallback();
      if (fallback !== null) return fallback;
    }
    throw backendError(failure);
  }
}

/** 写入剪贴板文本。 */
export async function clipboardWriteText(text: string): Promise<void> {
  if (shouldPreferWebClipboardFirst()) {
    const copied = await writeClipboardWebFallback(text);
    if (copied) return;
    if (!isNativeHost()) {
      throw new Error('当前环境不支持写入剪贴板');
    }
  }
  try {
    await callRaw<void>('clipboard_write_text', { text });
    return;
  } catch (failure) {
    if (!isDesktopHost()) {
      markBridgeUnsupportedIfMissing(failure);
      const copied = await writeClipboardWebFallback(text);
      if (copied) return;
    }
    throw backendError(failure);
  }
}
