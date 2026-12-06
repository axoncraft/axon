import { useEffect } from 'react';

type WakeLockSentinelLike = {
    release: () => Promise<void>;
    addEventListener: (type: 'release', listener: () => void) => void;
};

type WakeLockLike = {
    request: (type: 'screen') => Promise<WakeLockSentinelLike>;
};

/**
 * 停在会话详情时保持屏幕常亮。
 *
 * 走 Web Wake Lock API，不碰原生层：离开详情或 App 转入后台即释放，
 * 回到前台且仍在详情时自动重新申请（系统切后台会强制回收锁）。
 * WebView 不支持该 API 时静默降级为系统默认熄屏策略。
 */
export function useScreenWakeLock(active: boolean): void {
    useEffect(() => {
        if (!active) return;
        const wakeLock = (navigator as unknown as { wakeLock?: WakeLockLike }).wakeLock;
        if (wakeLock === undefined) return;

        let sentinel: WakeLockSentinelLike | null = null;
        let disposed = false;

        const acquire = async () => {
            if (disposed || sentinel !== null) return;
            try {
                sentinel = await wakeLock.request('screen');
                sentinel.addEventListener('release', () => {
                    sentinel = null;
                });
            } catch {
                // 省电模式或系统拒绝时保持系统默认熄屏，不打扰用户。
            }
        };

        const onVisibilityChange = () => {
            if (document.visibilityState === 'visible') void acquire();
        };

        void acquire();
        document.addEventListener('visibilitychange', onVisibilityChange);

        return () => {
            disposed = true;
            document.removeEventListener('visibilitychange', onVisibilityChange);
            const current = sentinel;
            sentinel = null;
            if (current !== null) void current.release().catch(() => {});
        };
    }, [active]);
}
