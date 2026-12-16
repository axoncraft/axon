import { useSyncExternalStore } from 'react';

/*
 * 移动端「App 内随身微岛」本机偏好开关（仅影响本设备客户端呈现，不写入网关 config.toml）。
 * 默认开启；无 localStorage（测试或受限环境）时安全回落内存态。
 */

const STORAGE_KEY = 'axon.mobile.in_app_island_enabled';

let cachedEnabled: boolean | null = null;
const listeners = new Set<() => void>();

function readInitial(): boolean {
  if (cachedEnabled !== null) return cachedEnabled;
  if (typeof window === 'undefined') {
    cachedEnabled = true;
    return true;
  }
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    cachedEnabled = raw !== 'false';
  } catch {
    cachedEnabled = true;
  }
  return cachedEnabled;
}

export function isMobileIslandEnabled(): boolean {
  return readInitial();
}

export function setMobileIslandEnabled(enabled: boolean): void {
  const next = Boolean(enabled);
  if (cachedEnabled === next) return;
  cachedEnabled = next;
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(STORAGE_KEY, next ? 'true' : 'false');
    } catch {
      // 隐私模式或受限 WebView 下仍保留本会话内生效。
    }
  }
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useMobileIslandEnabled(): [boolean, (next: boolean) => void] {
  const enabled = useSyncExternalStore(subscribe, readInitial, () => true);
  return [enabled, setMobileIslandEnabled];
}
