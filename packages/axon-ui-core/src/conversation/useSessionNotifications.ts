import { useCallback } from 'react';
import * as ipc from '../ipc';
import { SESSION_NOTIFICATIONS_PREFIX } from './sessionNotifications';

/**
 * 会话通知订阅的装配：声明订阅并同步客户端过滤集合。
 *
 * 通知是会话级事实，与正文、轮次头并列订阅；`openSession` 落地整屏重置后由
 * `useStreamFrames` 在本地重播打开期间缓冲的通知帧，不再发二次 WS 退订与重订。
 */
export function useSessionNotifications(options: {
  rememberSubscribed: (subscribeId: string) => void;
}) {
  const { rememberSubscribed } = options;
  const subscribe = useCallback(
    (workspace: string, sessionId: string) => {
      rememberSubscribed(`${SESSION_NOTIFICATIONS_PREFIX}${sessionId}`);
      void ipc
        .conversationWatchNotifications(workspace, sessionId)
        .catch((error: unknown) => {
          console.error('[notifications] 订阅会话通知失败', sessionId, error);
        });
    },
    [rememberSubscribed],
  );
  return { subscribe };
}
