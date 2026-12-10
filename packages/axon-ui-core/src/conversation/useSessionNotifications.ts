import { useCallback } from 'react';
import * as ipc from '../ipc';
import { SESSION_NOTIFICATIONS_PREFIX } from './sessionNotifications';

/**
 * 会话通知订阅的装配：声明订阅并同步客户端过滤集合。
 *
 * 通知是会话级事实，与正文、轮次头并列订阅；`openSession` 落地整屏重置后由
 * `useStreamFrames` 在本地重播打开期间缓冲的通知帧，不再发二次 WS 退订与重订。
 *
 * 订阅前先等同一订阅标识的在途退订落地：两者都是异步命令，迟到的退订会把刚建立的订阅
 * 删掉，而通知没有回放路径，结果就是这个会话静默收不到通知。
 */
export function useSessionNotifications(options: {
  rememberSubscribed: (subscribeId: string) => void;
  awaitPendingRelease: (subscribeId: string) => Promise<void>;
}) {
  const { rememberSubscribed, awaitPendingRelease } = options;
  const subscribe = useCallback(
    (workspace: string, sessionId: string) => {
      const subscribeId = `${SESSION_NOTIFICATIONS_PREFIX}${sessionId}`;
      rememberSubscribed(subscribeId);
      void awaitPendingRelease(subscribeId)
        .then(() => ipc.conversationWatchNotifications(workspace, sessionId))
        .catch((error: unknown) => {
          console.error('[notifications] 订阅会话通知失败', sessionId, error);
        });
    },
    [awaitPendingRelease, rememberSubscribed],
  );
  return { subscribe };
}
