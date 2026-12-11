import React from "react";
import type { CronConfigResult } from "../../types";
import { AlertCircleIcon, CloseIcon } from "../../icons";
import { Button } from "../ui/controls";
import { Dialog } from "../ui/overlays";
import { Banner, FormField, LoadingState, Text } from "../ui/surfaces";

/*
 * Cron 运行配置详情：只读展示运行根、配置文件、事实源与系统任务清单。
 *
 * 从自动化页面拆出：这段是纯展示弹窗，与页面的列表、会话与详情状态无关，
 * 独立成篇才能让页面文件守住单文件行数硬限。
 */

export interface AutomationConfigDialogProps {
  open: boolean;
  config: CronConfigResult | null;
  loading: boolean;
  error: string | null;
  onClose: () => void;
  onRetry: () => void;
}

export const AutomationConfigDialog: React.FC<AutomationConfigDialogProps> = ({
  open,
  config,
  loading,
  error,
  onClose,
  onRetry,
}) => (
  <Dialog
    open={open}
    onClose={onClose}
    title="Axon Cron 配置详情"
    primary={{
      label: "关闭",
      icon: <CloseIcon size={14} />,
      onClick: onClose,
    }}
  >
    {error !== null ? (
      <Banner
        tone="danger"
        icon={<AlertCircleIcon size={14} />}
        title={error}
        action={
          <Button variant="outline" size="sm" onClick={onRetry}>
            重试
          </Button>
        }
      />
    ) : config !== null ? (
      <div className="space-y-3">
        <FormField label="Axon Root">
          <Text size="sm" mono className="block break-all">
            {config.axonRoot}
          </Text>
        </FormField>
        <FormField label="配置文件">
          <Text size="sm" mono className="block break-all">
            {config.configPath}
          </Text>
        </FormField>
        <FormField label="事实源">
          <Text size="sm" mono className="block break-all">
            {config.storePath}
          </Text>
        </FormField>
        <FormField label="系统任务">
          <Text size="sm" className="block break-all">
            {config.systemJobIds.join("、")}
          </Text>
        </FormField>
      </div>
    ) : loading ? (
      <LoadingState label="正在读取配置" />
    ) : null}
  </Dialog>
);
