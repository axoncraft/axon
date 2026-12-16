/**
 * 跨端宿主桥接端口。
 *
 * 桌面壳与未来移动壳各自在应用启动时注入原生命令调度与事件订阅能力；
 * 未注入时，`backend.ts` 保留既有的 `window.__TAURI_INTERNALS__` 与本地调试桥兜底。
 */

/** 全局快捷键或原生唤醒后聚焦输入坞的事件名。 */
export const FOCUS_COMPOSER_WINDOW_EVENT = 'axon:focus-composer';

/** 外部入口（如移动端系统分享或剪贴板确认卡）请求将文本填入输入坞草稿并聚焦的事件名。 */
export const INSERT_COMPOSER_DRAFT_EVENT = 'axon:insert-composer-draft';

/** 触发将文本填入当前活跃输入坞草稿的辅助函数（仅在浏览器/WebView 宿主中生效）。 */
export function dispatchInsertComposerDraft(text: string): void {
  if (typeof window === 'undefined') return;
  window.dispatchEvent(
    new CustomEvent<{ text: string }>(INSERT_COMPOSER_DRAFT_EVENT, { detail: { text } }),
  );
}

/** 跨端宿主桥接接口。 */
export interface HostBridge {
  /** 宿主身份标识：desktop / app。 */
  readonly kind: 'desktop' | 'app';

  /** 调用宿主暴露的后端命令。 */
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;

  /** 订阅宿主推送事件（可选，浏览器调试桥等纯 HTTP 宿主可不实现）。 */
  listen?<T>(event: string, handler: (payload: T) => void): Promise<() => void>;

  /** 当前宿主是否具备完整桌面窗口能力。 */
  isDesktopHost?(): boolean;
}

let activeBridge: HostBridge | null = null;

/** 注册当前应用的宿主桥接实现；应在首帧挂载前调用。 */
export function registerHostBridge(bridge: HostBridge): void {
  activeBridge = bridge;
}

/** 读取已注册的宿主桥接实例；未注册时返回 null。 */
export function getHostBridge(): HostBridge | null {
  return activeBridge;
}

/**
 * 构造基于 Tauri 2 运行时的宿主桥接（支持桌面端与移动端身份）。
 *
 * 在浏览器测试环境或脱离 Tauri 容器运行时安全降级，不会抛错。
 */
export function createTauriHostBridge(kind: 'desktop' | 'app' = 'desktop'): HostBridge | null {
  if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
    return null;
  }
  const internals = (
    window as unknown as {
      __TAURI_INTERNALS__: {
        invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
      };
    }
  ).__TAURI_INTERNALS__;

  return {
    kind,
    isDesktopHost: () => kind === 'desktop',
    invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
      return internals.invoke<T>(command, args);
    },
    async listen<T>(event: string, handler: (payload: T) => void): Promise<() => void> {
      const { listen } = await import('@tauri-apps/api/event');
      return listen<T>(event, (message) => handler(message.payload));
    },
  };
}
