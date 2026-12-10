import { useCallback, useEffect, useRef } from 'react';
import type { MutableRefObject } from 'react';
import * as ipc from '../ipc';
import { createSubscriptionOrder, type SubscriptionOrder } from './subscriptionOrder';

/**
 * 订阅台账：当前视图持有哪些订阅、什么时候释放，以及「同一 id 退订先于订阅」。
 *
 * 为什么单独成文件：这套记账是订阅通道的单一职责，混在会话编排里既推长那个文件，也让
 * 「集合内的增删与真正的订阅/取消一一对应」这条不变量散落在多处。
 */
export interface SubscriptionLedger {
  /** 本控制器当前持有订阅的全部订阅标识；帧过滤只认这个集合。 */
  subscribedIdsRef: MutableRefObject<Set<string>>;
  rememberSubscribed: (subscribeId: string) => void;
  rememberUnsubscribed: (subscribeId: string) => void;
  isSubscribed: (subscribeId: string) => boolean;
  /** 释放全部订阅；返回的 Promise 在退订送达后落地（失败不阻断）。 */
  releaseAllSubscriptions: () => Promise<void>;
  /** 订阅前调用：同 id 有在途退订就先等它落地。 */
  awaitPendingRelease: (subscribeId: string) => Promise<void>;
  /**
   * 声明当前订阅目标。
   *
   * 与上一次相同时什么都不做（保留订阅、不建 WS、不产生竞态窗口）；变化时释放全部订阅，
   * 由调用方按新目标重新建立。
   */
  beginTarget: (targetKey: string | null) => void;
}

export function useSubscriptionLedger(): SubscriptionLedger {
  const subscribedIdsRef = useRef<Set<string>>(new Set());
  const targetKeyRef = useRef<string | null>(null);
  const orderRef = useRef<SubscriptionOrder | null>(null);
  if (orderRef.current === null) orderRef.current = createSubscriptionOrder();
  const order = orderRef.current;

  const releaseAllSubscriptions = useCallback(async () => {
    const subscribeIds = [...subscribedIdsRef.current];
    subscribedIdsRef.current.clear();
    await Promise.all(
      subscribeIds.map((subscribeId) => {
        const task = ipc.conversationUnsubscribe(subscribeId).catch(() => undefined);
        // 登记在途退订：同一 id 的下一次订阅要先等它落地，否则迟到退订会把新订阅删掉。
        order.trackRelease(subscribeId, task);
        return task;
      }),
    ).catch(() => undefined);
  }, [order]);

  const beginTarget = useCallback(
    (targetKey: string | null) => {
      if (targetKey === targetKeyRef.current) return;
      targetKeyRef.current = targetKey;
      // 不在这里清集合：释放函数自己快照并清空，先清会让退订清单变成空集。
      void releaseAllSubscriptions();
    },
    [releaseAllSubscriptions],
  );

  // 卸载是唯一没有「下一个目标」的收尾点：目标键不再变化，只能在这里释放。
  useEffect(
    () => () => {
      void releaseAllSubscriptions();
    },
    [releaseAllSubscriptions],
  );

  const rememberSubscribed = useCallback((subscribeId: string) => {
    subscribedIdsRef.current.add(subscribeId);
  }, []);
  const rememberUnsubscribed = useCallback((subscribeId: string) => {
    subscribedIdsRef.current.delete(subscribeId);
  }, []);
  const isSubscribed = useCallback(
    (subscribeId: string) => subscribedIdsRef.current.has(subscribeId),
    [],
  );
  const awaitPendingRelease = useCallback(
    (subscribeId: string) => order.afterPendingRelease(subscribeId),
    [order],
  );

  return {
    subscribedIdsRef,
    rememberSubscribed,
    rememberUnsubscribed,
    isSubscribed,
    releaseAllSubscriptions,
    awaitPendingRelease,
    beginTarget,
  };
}
