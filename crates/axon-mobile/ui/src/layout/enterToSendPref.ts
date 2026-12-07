import { useEffect, useState } from 'react';

export type EnterToSendMode = 'auto' | 'on' | 'off';

const STORAGE_KEY = 'axon.mobile.enterToSend';
const listeners = new Set<() => void>();

export function normalizeEnterToSendMode(raw: string | null | undefined): EnterToSendMode {
  if (raw === 'on' || raw === 'off' || raw === 'auto') {
    return raw;
  }
  return 'auto';
}

export function loadEnterToSendMode(): EnterToSendMode {
  if (typeof window === 'undefined') return 'auto';
  try {
    return normalizeEnterToSendMode(window.localStorage.getItem(STORAGE_KEY));
  } catch {
    return 'auto';
  }
}

export function saveEnterToSendMode(mode: EnterToSendMode): void {
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(STORAGE_KEY, mode);
    } catch {
      // 忽略存储配额或隐私模式异常。
    }
  }
  for (const listener of listeners) {
    listener();
  }
}

/** 解析最终生效的回车发送布尔值：`auto` 跟随外接物理键盘状态。 */
export function resolveEnterSubmits(
  mode: EnterToSendMode,
  hasPhysicalKeyboard: boolean,
): boolean {
  if (mode === 'on') return true;
  if (mode === 'off') return false;
  return hasPhysicalKeyboard;
}

/** 订阅外接键盘回车发送偏好。 */
export function useEnterToSendMode(): [EnterToSendMode, (mode: EnterToSendMode) => void] {
  const [mode, setMode] = useState<EnterToSendMode>(loadEnterToSendMode);

  useEffect(() => {
    const sync = (): void => setMode(loadEnterToSendMode());
    listeners.add(sync);
    return () => {
      listeners.delete(sync);
    };
  }, []);

  return [mode, saveEnterToSendMode];
}
