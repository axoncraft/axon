/**
 * 订阅时序：同一 `subscribeId` 的退订必须先于订阅落地，以及「什么算同一个订阅目标」。
 *
 * 为什么需要：订阅命令是异步派发的（`#[tauri::command(async)]`），函数体各自由运行时调度。
 * 退订与订阅落在同一个 `subscribeId` 上时，先发出的退订完全可能后执行，把刚建立的订阅删掉；
 * 通知又没有回放路径，这条会话就会静默收不到通知。时序只能由知道用户意图的一侧保证，
 * 因此门放在前端：退订登记为在途，同 id 的订阅先等它落地。
 */

/** 单次退订最多等多久。超时即放行订阅，最坏退化成没有门的行为，绝不把订阅永久挂住。 */
const DEFAULT_RELEASE_TIMEOUT_MS = 3000;

/** 订阅时序门。 */
export interface SubscriptionOrder {
  /** 登记一次退订：同一 `subscribeId` 的后续订阅会先等它落地。 */
  trackRelease(subscribeId: string, task: Promise<unknown>): void;
  /** 订阅前调用：该 id 有在途退订就先等它落地，失败与超时都放行。 */
  afterPendingRelease(subscribeId: string): Promise<void>;
  /** 仍登记着在途退订的标识数；诊断与单测用。 */
  pendingReleaseCount(): number;
}

/**
 * 建一个时序门。
 *
 * 每次退订各自登记自己的 promise，同一 id 以最后一次登记为准：前一次若已落地，等待方
 * 拿到的就是已完成状态，不会多等。
 */
export function createSubscriptionOrder(
  releaseTimeoutMs = DEFAULT_RELEASE_TIMEOUT_MS,
): SubscriptionOrder {
  const pending = new Map<string, Promise<void>>();
  return {
    trackRelease(subscribeId, task) {
      const settled: Promise<void> = Promise.resolve(task)
        .then(
          () => undefined,
          () => undefined,
        )
        .finally(() => {
          if (pending.get(subscribeId) === settled) pending.delete(subscribeId);
        });
      pending.set(subscribeId, settled);
    },
    async afterPendingRelease(subscribeId) {
      const waiting = pending.get(subscribeId);
      if (waiting === undefined) return;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const capped = new Promise<void>((resolve) => {
        timer = setTimeout(resolve, releaseTimeoutMs);
      });
      try {
        await Promise.race([waiting, capped]);
      } finally {
        if (timer !== undefined) clearTimeout(timer);
      }
    },
    pendingReleaseCount: () => pending.size,
  };
}

/**
 * 订阅目标键：同键表示「只是又渲染了一次，目标没变」。
 *
 * 同一目标的重跑不该拆掉已有订阅：网关侧订阅本来就仍然有效，拆了只会白付一次 WS 重建，
 * 并给每次重跑制造一次「退订与订阅同 id 相撞」的窗口。
 */
export function conversationSubscriptionKey(
  workspaceId: string | null,
  target: { workspaceId: string; interactionId: string; draft?: boolean } | null,
): string | null {
  if (workspaceId === null || target === null || target.draft === true) return null;
  if (target.workspaceId !== workspaceId) return null;
  return `${workspaceId}\u0000${target.interactionId}`;
}
