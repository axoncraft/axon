import { useCallback } from 'react';
import * as ipc from '../ipc';
import { SESSION_NOTIFICATIONS_PREFIX } from './sessionNotifications';

/**
 * 会话通知订阅的装配：建立订阅、以及「整屏替换之后重播一次」。
 *
 * 通知是会话级事实，与正文、轮次头并列订阅；但 `openSession` 落地时会整屏替换投影
 * （通知一并清空），服务端首帧只在订阅建立时补一次。因此这里把两个动作收在一处：
 * `subscribe` 声明订阅并同步客户端过滤集合，`replay` 退订再订阅让首帧补齐卡片。
 * 装配挪出编排文件，只为让「什么时候重播」这条规则有唯一落点。
 */
export function useSessionNotifications(options: {
  rememberSubscribed: (subscribeId: string) => void;
  rememberUnsubscribed: (subscribeId: string) => void;
}) {
  const { rememberSubscribed, rememberUnsubscribed } = options;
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
  const replay = useCallback(
    (workspace: string, sessionId: string) => {
      const subscribeId = `${SESSION_NOTIFICATIONS_PREFIX}${sessionId}`;
      rememberUnsubscribed(subscribeId);
      void ipc
        .conversationUnsubscribe(subscribeId)
        .catch(() => undefined)
        .then(() => {
          rememberSubscribed(subscribeId);
          return ipc.conversationWatchNotifications(workspace, sessionId);
        })
        .catch((error: unknown) => {
          console.error('[notifications] 重播会话通知失败', sessionId, error);
        });
    },
    [rememberSubscribed, rememberUnsubscribed],
  );
  return { subscribe, replay };
}
