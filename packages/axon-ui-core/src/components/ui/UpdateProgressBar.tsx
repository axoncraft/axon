import React from 'react';
import { Text } from './surfaces';

/** 格式化字节数为统一的可读单位（B / KB / MB / GB）。 */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(kb >= 100 ? 0 : 1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(mb >= 100 ? 0 : 1)} MB`;
  const gb = mb / 1024;
  return `${gb.toFixed(2)} GB`;
}

/** 格式化实时下载速率。 */
export function formatSpeed(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return '';
  return `${formatBytes(bytesPerSec)}/s`;
}

export interface UpdateProgressBarProps {
  /** 已下载字节数。 */
  downloadedBytes: number;
  /** 总字节数（0 表示未知总量）。 */
  totalBytes: number;
  /** 百分比（0..=100）。 */
  percent: number;
  /** 下载速率（字节/秒）。 */
  speedBps?: number;
  /** 当前阶段说明。 */
  stageLabel?: string;
}

/**
 * 桌面与移动端共用的更新下载进度条。
 *
 * 严格遵循设计系统动效约束：轨道填充只驱动 `transform: scaleX(...)`，
 * 数值统一使用 `tabular-nums`，颜色全部走主题令牌。
 */
export const UpdateProgressBar: React.FC<UpdateProgressBarProps> = ({
  downloadedBytes,
  totalBytes,
  percent,
  speedBps = 0,
  stageLabel,
}) => {
  const safeDownloaded = Number.isFinite(downloadedBytes) && downloadedBytes > 0 ? downloadedBytes : 0;
  const safeTotal = Number.isFinite(totalBytes) && totalBytes > 0 ? totalBytes : 0;
  const safePercent = Number.isFinite(percent) ? percent : 0;
  const clampedPercent = Math.max(0, Math.min(100, Math.round(safePercent)));
  const ratio = safeTotal > 0 ? Math.max(0, Math.min(1, clampedPercent / 100)) : 1;
  const speedText = formatSpeed(speedBps);
  const label = stageLabel && stageLabel.trim().length > 0 ? stageLabel : '正在下载…';

  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <Text size="xs" tone="secondary" truncate>
          {label}
        </Text>
        <Text size="xs" tone="secondary" className="shrink-0 tabular-nums">
          {safeTotal > 0 ? `${clampedPercent}%` : formatBytes(safeDownloaded)}
        </Text>
      </div>
      <div
        role="progressbar"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={safeTotal > 0 ? clampedPercent : undefined}
        className="h-1.5 w-full rounded-full bg-surface-sunken overflow-hidden"
      >
        <div
          className={`h-full w-full rounded-full bg-primary origin-left transition-transform duration-150 ${
            safeTotal === 0 ? 'opacity-60' : ''
          }`}
          style={{ transform: `scaleX(${ratio})` }}
        />
      </div>
      <div className="flex items-center justify-between gap-2">
        <Text size="micro" tone="tertiary" className="tabular-nums">
          {safeTotal > 0
            ? `${formatBytes(safeDownloaded)} / ${formatBytes(safeTotal)}`
            : `已下载 ${formatBytes(safeDownloaded)}`}
        </Text>
        {speedText.length > 0 && (
          <Text size="micro" tone="tertiary" className="tabular-nums">
            {speedText}
          </Text>
        )}
      </div>
    </div>
  );
};
