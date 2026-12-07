import { useEffect, useState } from 'react';
import { resolveConfig, type ResolvedConfig } from '@axon/ui-core/conversation/viewConfig';
import * as ipc from '@axon/ui-core/ipc';
import type { CronJob } from '@axon/ui-core/types';

/** 拉取并同步移动端会话的模型目录、全局配置及定时任务覆盖参数。 */
export function useMobileConversationConfigs(
  connectionKey: string,
  configRevision: number,
  cronJobId: string | null,
  selectionFixedModel?: string | null,
) {
  const [config, setConfig] = useState<ResolvedConfig | null>(null);
  const [cronConfig, setCronConfig] = useState<CronJob | null>(null);
  const fixedModel =
    (cronConfig?.jobId === cronJobId ? cronConfig?.model : null) ?? selectionFixedModel ?? undefined;

  useEffect(() => {
    let cancelled = false;
    void ipc
      .readConfig()
      .then((value) => {
        if (!cancelled) setConfig(resolveConfig(value, fixedModel));
      })
      .catch(() => {
        // 模型列表读取失败不阻断对话收发。
      });
    return () => {
      cancelled = true;
    };
  }, [connectionKey, configRevision, fixedModel]);

  useEffect(() => {
    let cancelled = false;
    setCronConfig(null);
    if (cronJobId !== null) {
      void ipc
        .cronGet(cronJobId)
        .then((job) => {
          if (!cancelled) setCronConfig(job);
        })
        .catch(() => {
          // 定时任务已删除时仍允许浏览历史。
        });
    }
    return () => {
      cancelled = true;
    };
  }, [cronJobId]);

  return { config, cronConfig, fixedModel };
}
