import React, { useState } from 'react';
import { AlertCircleIcon } from '../../icons';
import { clipboardWriteText } from '../../ipc';
import type { MemoryDetail, MemoryRecord, MemoryScopeOption } from '../../memoryTypes';
import { memoryKindLabel } from '../memoryDraft';
import { Button } from '../ui/controls';
import { Banner, Chip, LoadingState } from '../ui/surfaces';
import {
  actionLabels, archiveAction, isArchived, isReplaced, memoryTime, memoryTitle, scopeLabel, type MemoryAction,
} from './memoryModel';

export interface MemoryDetailRenderProps {
  memoryId: string;
  detail: MemoryDetail | null;
  scopes: MemoryScopeOption[];
  error: string | null;
  busy: boolean;
  onRetry: () => void;
  onNavigate: (id: string) => void;
  onBack?: () => void;
  onClose: () => void;
  onEdit: (record: MemoryRecord) => void;
  onAction: (record: MemoryRecord, action: MemoryAction) => void;
}

const Copy: React.FC<{ text: string; label: string }> = ({ text, label }) => {
  const [status, setStatus] = useState('');
  return (
    <Button size="sm" className="axon-touch-target shrink-0" aria-live="polite" onClick={() => {
      void clipboardWriteText(text).then(() => setStatus('已复制'), () => setStatus('复制失败，请重试'));
    }}>{status || label}</Button>
  );
};

const percent = (value?: number | null) => value == null ? null : `${value / 100}%`;

const Parameters: React.FC<{ record: MemoryRecord }> = ({ record }) => {
  const rows = [
    ['文件路径', record.relativePath], ['替代卡片', record.supersededByUri],
    ['半衰期', record.halfLifeDays == null ? null : `${record.halfLifeDays} 天`],
    ['置信度', percent(record.confidenceBasisPoints)], ['重要性', percent(record.importanceBasisPoints)],
    ['衰减后分数', percent(record.decayedScoreBasisPoints)], ['创建时间', memoryTime(record.createdAtMs)],
    ['更新时间', memoryTime(record.updatedAtMs)],
    ['最近活跃', record.lastActiveAtMs == null ? null : memoryTime(record.lastActiveAtMs)],
  ];
  return (
    <details className="hairline-t border-border-hairline text-row text-text-secondary">
      <summary className="py-3 focus-visible:outline-focus">详情参数</summary>
      <dl className="space-y-2 tabular-nums">
        {[['记忆编号', record.memoryId], ['URI', record.uri], ...rows].map(([label, value]) =>
          value && <div key={label} className="flex items-center gap-2 flex-wrap">
            <dt className="text-text-tertiary">{label}</dt>
            <dd className="flex-1 min-w-0">{value}</dd>
            {(label === 'URI' || label === '记忆编号') && <Copy text={value} label={`复制${label}`} />}
          </div>,
        )}
      </dl>
    </details>
  );
};

export const MemoryDetailContent: React.FC<Pick<MemoryDetailRenderProps,
  'detail' | 'scopes' | 'error' | 'onRetry' | 'onNavigate' | 'onBack'> & { compact?: boolean }> = ({
  detail, scopes, error, onRetry, onNavigate, onBack, compact = false,
}) => {
  const back = onBack && <Button className="axon-touch-target" onClick={onBack}>返回</Button>;
  if (error) return (
    <div className="space-y-2 [overflow-wrap:anywhere]">
      {back}
      <Banner tone="danger" icon={<AlertCircleIcon size={16} />} title={error}
        action={<Button className="axon-touch-target" onClick={onRetry}>重试</Button>} />
    </div>
  );
  if (!detail) return <>{back}<LoadingState label="正在读取记忆详情" /></>;
  const { record, lineage } = detail;
  const body = detail.body ?? record.body;
  const next = lineage?.supersededBy?.memoryId ?? record.supersededBy;
  const replaced = isReplaced(record) || Boolean(next);
  const inactive = replaced || isArchived(record);
  return (
    <div className={`min-w-0 text-row text-text-prose [overflow-wrap:anywhere] ${compact ? 'space-y-3' : 'space-y-4'}`}>
      {back}
      <div className="flex items-center gap-2 flex-wrap text-xs text-text-secondary">
        <Chip>{memoryKindLabel(record.memoryKind)}</Chip>
        <span>{scopeLabel(record, scopes)}</span>
        <span>{replaced ? '已被替代' : inactive ? '已归档' : '活跃'}</span>
      </div>
      {inactive && <div className="bg-surface-sunken rounded-sm p-2 text-meta text-text-secondary">
        已退出召回，仅供查看
        {next && <Button className="axon-touch-target" onClick={() => onNavigate(next)}>查看新卡</Button>}
      </div>}
      <div className="space-y-1.5">
        <h3 className="text-body font-semibold leading-5 text-text-primary">{memoryTitle(record)}</h3>
        <p className="text-body leading-5 whitespace-pre-wrap">{record.memorySummary}</p>
      </div>
      {record.triggerCue && <section>
        <h4 className="text-meta text-text-tertiary">触发场景</h4>
        <p className="whitespace-pre-wrap">{record.triggerCue}</p>
      </section>}
      {Boolean(record.tags?.length) && <div className="flex flex-wrap gap-1.5">
        {record.tags?.map((tag, index) => <span key={index} className="bg-surface-sunken rounded-full px-2 py-0.5 text-xs">{tag}</span>)}
      </div>}
      <section>
        <div className="flex justify-between items-center">
          <h4 className="text-meta text-text-tertiary">证据原文</h4>
          {record.evidence && <Copy text={record.evidence} label="复制证据" />}
        </div>
        <p className="whitespace-pre-wrap">{record.evidence || '未提供证据原文'}</p>
      </section>
      {body && <section>
        <h4 className="text-meta text-text-tertiary">补充正文</h4>
        <pre className="whitespace-pre-wrap font-sans text-row">{body}</pre>
      </section>}
      {(next || lineage?.supersedes?.length || lineage?.edges?.length) ? (
        <section className="space-y-1">
          <h4 className="text-meta text-text-tertiary">演化历史</h4>
          {next && <button className="block min-h-11 text-left text-text-link hover:underline focus-visible:outline-focus"
            onClick={() => onNavigate(next)}>新卡：{lineage?.supersededBy?.title || lineage?.supersededBy?.summary || next}</button>}
          {lineage?.supersedes?.map((item) => (
            <button key={item.memoryId} className="block min-h-11 text-left text-text-link hover:underline focus-visible:outline-focus"
              onClick={() => onNavigate(item.memoryId)}>
              已替代：{item.title || item.summary || item.memoryId}
              <span className="ml-2 text-xs text-text-caption tabular-nums">{memoryTime(item.updatedAtMs)}</span>
            </button>
          ))}
          {lineage?.edges?.map((edge) => <p key={edge.target}>关联：{edge.target}</p>)}
        </section>
      ) : null}
      <Parameters record={record} />
    </div>
  );
};

export const MemoryDetailActions: React.FC<MemoryDetailRenderProps & { compact?: boolean }> = ({
  detail, busy, onEdit, onAction, compact = false,
}) => {
  const [more, setMore] = useState(false);
  if (!detail) return null;
  const record = detail.record;
  const archive = archiveAction(record);
  const replaced = isReplaced(record) || Boolean(detail.lineage?.supersededBy);
  const size = compact ? 'min-w-11 min-h-11' : '';
  return (
    <div className={`flex gap-2 items-center flex-wrap justify-end bg-surface hairline-t border-border-hairline pt-2 ${compact ? 'sticky bottom-0' : ''}`}>
      {compact && <Button className={size} aria-expanded={more} onClick={() => setMore(!more)}>{more ? '收起' : '更多'}</Button>}
      {(!compact || more) && (
        <>
          <Button className={size} disabled={busy} onClick={() => onAction(record, 'forget')}>遗忘</Button>
          <Button className={size} variant="danger" disabled={busy} onClick={() => onAction(record, 'remove')}>永久删除</Button>
        </>
      )}
      {!replaced && <>
        <Button className={size} variant="outline" disabled={busy} onClick={() => onAction(record, archive)}>{actionLabels[archive]}</Button>
        <Button className={size} variant="primary" disabled={busy} onClick={() => onEdit(record)}>编辑</Button>
      </>}
    </div>
  );
};
