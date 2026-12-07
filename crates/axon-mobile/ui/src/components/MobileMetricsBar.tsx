import React, { useEffect, useMemo, useState } from 'react';
import { formatBasisPointsPercent, formatDecimalCount, formatDurationMillisCompact, formatTokensPerSecondX10 } from '@axon/ui-core/conversation/format';
import { headerSegments, type HeaderMetricsInput } from '@axon/ui-core/conversation/metrics';
import { contextUsageModel } from '@axon/ui-core/conversation/contextUsage';
import { segmentValueText } from '@axon/ui-core/conversation/contextUsage';
import { cumulativeCacheHitBasisPoints, type SessionCumulative } from '@axon/ui-core/conversation/sessionUsage';
import { MetricUsageCard, type MetricUsageBarSegment, type MetricUsageRow } from '@axon/ui-core/components/conversation/MetricUsageCard';
import { Modal } from '@axon/ui-core/components/ui/modal';
import { Panel, Text } from '@axon/ui-core/components/ui/surfaces';
import { ChevronDownIcon, ClockIcon, DatabaseIcon, GaugeIcon, ListIcon, RingIcon, ToolIcon } from '@axon/ui-core/icons';
import { registerBackHandler, triggerHaptic } from '../layout/nativeBridge';
import type { MobileWindowClass } from '../layout/windowClass';
import { formatMobileContextSummary, pickMetricsSummaryForLayout } from './mobileMetricsSummary';

export interface MobileMetricsBarProps {
  metrics: HeaderMetricsInput;
  /** 窗口尺寸分级：compact 展示 2 段、medium 展示 4 段、expanded 展示全部。 */
  windowClass?: MobileWindowClass;
  /** 矮屏横屏下隐藏 34px 摘要条，改由顶栏图标弹出指标详情弹窗。 */
  shortViewport?: boolean;
  /** 注册打开指标详情弹窗的动作。 */
  openSheetHook?: (open: () => void) => void;
}

/** 指标详情卡片的短标签：只给名词，不写解释性长句，也不暴露英文 key。 */
const SHORT_METRIC_LABELS: Record<string, string> = {
  context: '上下文',
  sessionTokens: '累计 Token',
  elapsed: '耗时',
  cacheHit: '缓存命中率',
  firstToken: '首字延迟',
  generationRate: '生成速率',
  plan: '计划',
  lsp: 'LSP',
  // 剩余上下文与推理统计也会出现在分段里；缺映射时回落成英文 kind，界面必须全中文。
  remaining: '剩余',
  reasoning: '推理',
};

/**
 * 卡片标题已经写了指标名，值只保留数值本身。
 *
 * segment 的 text 是「标签 + 数值」的紧凑串（`耗时 5.95s`、`累计耗时 · 9`、
 * `工具调用 · 成功率 · 0%`）。明细卡里标题已经点明是哪一项，再整串显示等于
 * 把标签念两遍，所以这里按最后一个分隔符切开，只留右侧的数值。
 */
function metricValueOnly(kind: string, text: string): string {
  /*
   * 先把已知标签剥掉，再谈分隔符。
   *
   * 耗时与速率的读数本身就带空格（`耗时 3m 45s`、`速率 12.3 tok/s`），按最后一个空格
   * 切会把读数切碎、只剩尾巴，标题已经点明是哪一项，这里必须留下整段读数。
   */
  const label = SHORT_METRIC_LABELS[kind];
  if (label !== undefined && text.startsWith(`${label} `)) {
    return text.slice(label.length + 1).trim();
  }
  const dot = text.lastIndexOf('·');
  if (dot >= 0) return text.slice(dot + 1).trim();
  const space = text.indexOf(' ');
  if (space >= 0) return text.slice(space + 1).trim();
  return text;
}

function usageBuckets(cumulative: SessionCumulative) {
  return [
    { key: 'cacheRead', label: '缓存读取', tokens: cumulative.cacheReadTokens, color: 'var(--color-chart-cache-read)' },
    { key: 'input', label: '未缓存输入', tokens: cumulative.inputTokens, color: 'var(--color-chart-input)' },
    { key: 'cacheWrite', label: '缓存写入', tokens: cumulative.cacheWriteTokens, color: 'var(--color-chart-cache-write)' },
    { key: 'output', label: '输出', tokens: cumulative.outputTokens, color: 'var(--color-chart-output)' },
    { key: 'reasoning', label: '推理', tokens: cumulative.reasoningTokens, color: 'var(--color-chart-reasoning)' },
  ].filter((item) => item.tokens > 0);
}

function usageBar(cumulative: SessionCumulative): MetricUsageBarSegment[] {
  const list = usageBuckets(cumulative);
  const total = list.reduce((sum, item) => sum + item.tokens, 0);
  if (total <= 0) return [];
  let assigned = 0;
  const out = list.map((item) => {
    const percent = Math.min(100 - assigned, Math.floor((item.tokens * 100) / total));
    assigned += percent;
    return { key: item.key, percent, color: item.color };
  });
  if (assigned < 100 && out.length > 0) out[0].percent += 100 - assigned;
  return out;
}

function usageRows(cumulative: SessionCumulative): MetricUsageRow[] {
  return [
    {
      label: '缓存命中',
      value: formatBasisPointsPercent(cumulativeCacheHitBasisPoints(cumulative)),
    },
    ...usageBuckets(cumulative).map((item) => ({
      label: item.label,
      value: formatDecimalCount(item.tokens),
      color: item.color,
    })),
  ];
}

/** 移动端紧凑型会话运行指标条：仅占用单行 34px 摘要并可点开详表，不挤压正文阅读视口。 */
export const MobileMetricsBar: React.FC<MobileMetricsBarProps> = ({
  metrics,
  windowClass = 'compact',
  shortViewport = false,
  openSheetHook,
}) => {
  const [sheetOpen, setSheetOpen] = useState(false);

  useEffect(() => {
    openSheetHook?.(() => setSheetOpen(true));
    return () => openSheetHook?.(() => {});
  }, [openSheetHook]);

  useEffect(() => {
    if (!sheetOpen) return;
    return registerBackHandler(() => {
      setSheetOpen(false);
      return true;
    });
  }, [sheetOpen]);

  const segments = useMemo(() => headerSegments(metrics), [metrics]);
  const summarySegments = useMemo(
    () => pickMetricsSummaryForLayout(segments, windowClass),
    [segments, windowClass],
  );

  if (metrics.inSession === false || segments.length === 0) {
    return null;
  }

  const cumulative = metrics.sessionCumulative ?? null;
  const contextUsage = contextUsageModel(metrics.contextSnapshot);
  const ratio =
    metrics.contextSnapshot !== null &&
    metrics.contextSnapshot.usedTokens !== null &&
    metrics.contextSnapshot.windowTokens !== null &&
    metrics.contextSnapshot.windowTokens > 0
      ? Math.min(1, metrics.contextSnapshot.usedTokens / metrics.contextSnapshot.windowTokens)
      : 0;

  return (
    <>
      {!shortViewport && (
        <div className="shrink-0 h-[34px] px-3 hairline-b border-border-hairline bg-canvas flex items-center justify-between gap-2 select-text">
          <div className="flex-1 min-w-0 flex items-center gap-3 overflow-x-auto whitespace-nowrap text-xs text-text-secondary tabular-nums">
            {summarySegments.map((seg) => (
              <span
                key={seg.kind}
                className={`inline-flex items-center gap-1 shrink-0 ${
                  seg.tone === 'critical'
                    ? 'text-danger'
                    : seg.tone === 'warning'
                      ? 'text-gold-ink'
                      : 'text-text-secondary'
                }`}
              >
                {seg.kind === 'context' && <RingIcon size={12} ratio={ratio} />}
                {seg.kind === 'sessionTokens' && <DatabaseIcon size={12} />}
                {seg.kind === 'elapsed' && <ClockIcon size={12} />}
                {seg.kind === 'firstToken' && <ClockIcon size={12} />}
                {seg.kind === 'generationRate' && <GaugeIcon size={12} />}
                {seg.kind === 'plan' && <ListIcon size={12} />}
                {seg.kind === 'lsp' && <ToolIcon size={12} />}
                <span>
                  {seg.kind === 'context'
                    ? formatMobileContextSummary(seg.text, contextUsage?.percentText ?? null)
                    : seg.text}
                </span>
              </span>
            ))}
          </div>
          <button
            type="button"
            onClick={() => {
              triggerHaptic('selection');
              setSheetOpen(true);
            }}
            className="axon-touch-target shrink-0 h-7 px-2 inline-flex items-center justify-center gap-0.5 rounded-sm text-xs text-text-secondary hover:bg-hover hover:text-text-primary mobile-pressable"
          >
            <span>指标详情</span>
            <ChevronDownIcon size={12} />
          </button>
        </div>
      )}

      <Modal
        open={sheetOpen}
        onClose={() => setSheetOpen(false)}
        title="会话运行指标"
        placement="upper"
        panelClassName="w-full max-w-[520px] max-h-[76vh]"
      >
        <div className="w-full flex-1 min-h-0 overflow-y-auto scroll-visible px-4 py-3.5 space-y-3">
          {contextUsage !== null && (
            <Panel clip className="p-3.5 space-y-2.5">
              <MetricUsageCard
                icon={<RingIcon size={14} ratio={contextUsage.usedRatio} />}
                title={
                  <>
                    上下文已用
                    {contextUsage.percentText !== null && (
                      <span className="ml-1.5 font-medium text-text-primary tabular-nums">
                        {contextUsage.percentText}
                      </span>
                    )}
                  </>
                }
                total={contextUsage.totalText}
                bar={contextUsage.segments.map((item) => ({
                  key: item.kind,
                  percent: item.barPercent,
                  color: item.color,
                }))}
                rows={contextUsage.segments.map((item) => ({
                  label: item.label,
                  value: segmentValueText(item),
                  color: item.color,
                  hint: item.hint,
                }))}
                fallback="暂无上下文构成拆分数据"
              />
            </Panel>
          )}

          <div className="@container">
          <div className="grid grid-cols-1 @[340px]:grid-cols-2 gap-2">
            {segments.map((seg) => (
              <Panel key={seg.kind} clip className="px-3 py-2.5 space-y-0.5">
                <Text tone="tertiary" size="micro" className="block">
                  {SHORT_METRIC_LABELS[seg.kind] ?? seg.kind}
                </Text>
                <Text
                  size="sm"
                  strong
                  className={`block tabular-nums ${
                    seg.tone === 'critical'
                      ? 'text-danger'
                      : seg.tone === 'warning'
                        ? 'text-gold-ink'
                        : 'text-text-primary'
                  }`}
                >
                  {seg.kind === 'generationRate' && metrics.generationTpsX10 !== null
                    ? formatTokensPerSecondX10(metrics.generationTpsX10)
                    : metricValueOnly(seg.kind, seg.text)}
                </Text>
              </Panel>
            ))}
            {metrics.firstTokenAvgMs !== null && !segments.some((s) => s.kind === 'firstToken') && (
              <Panel clip className="px-3 py-2.5 space-y-0.5">
                <Text tone="tertiary" size="micro" className="block">
                  首字延迟
                </Text>
                <Text size="sm" strong className="block tabular-nums">
                  {formatDurationMillisCompact(metrics.firstTokenAvgMs)}
                </Text>
              </Panel>
            )}
            {metrics.generationTpsX10 !== null && !segments.some((s) => s.kind === 'generationRate') && (
              <Panel clip className="px-3 py-2.5 space-y-0.5">
                <Text tone="tertiary" size="micro" className="block">
                  生成速率
                </Text>
                <Text size="sm" strong className="block tabular-nums">
                  {formatTokensPerSecondX10(metrics.generationTpsX10)}
                </Text>
              </Panel>
            )}
          </div>
          </div>

          {cumulative !== null && cumulative.totalTokens > 0 && (
            <Panel clip className="p-3.5 space-y-2.5">
              <MetricUsageCard
                icon={<DatabaseIcon size={14} />}
                title="Token 用量"
                total={formatDecimalCount(cumulative.totalTokens)}
                bar={usageBar(cumulative)}
                rows={usageRows(cumulative)}
              />
            </Panel>
          )}
        </div>
      </Modal>
    </>
  );
};
