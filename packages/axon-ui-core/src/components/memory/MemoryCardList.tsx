import React from 'react';
import { AlertCircleIcon, ArchiveIcon, BrainIcon, ChevronRightIcon, EditIcon, TrashIcon } from '../../icons';
import type { MemoryRecord, MemoryScopeOption } from '../../memoryTypes';
import { memoryKindLabel } from '../memoryDraft';
import { ArchiveRestoreIcon } from '../memoryIcons';
import { Button, IconButton } from '../ui/controls';
import { Banner, Chip, EmptyState, LoadingState } from '../ui/surfaces';
import {
  actionLabels, archiveAction, isArchived, isReplaced, matchLabels, memoryTime, memoryTitle,
  scopeLabel, type MemoryAction,
} from './memoryModel';

interface CardProps {
  mobile: boolean;
  scopes: MemoryScopeOption[];
  searching: boolean;
  busy: boolean;
  onDetail: (record: MemoryRecord) => void;
  onEdit: (record: MemoryRecord) => void;
  onAction: (record: MemoryRecord, action: MemoryAction) => void;
}

const MemoryCard: React.FC<CardProps & { record: MemoryRecord }> = ({
  record, mobile, scopes, busy, searching, onDetail, onEdit, onAction,
}) => {
  const title = memoryTitle(record);
  const action = archiveAction(record);
  const replaced = isReplaced(record);
  const location = scopeLabel(record, scopes);
  return (
    <li className={`relative group flex gap-3 rounded-md hairline border-border bg-surface p-3 ${
      mobile ? 'flex-col' : 'items-center hover:bg-row-hover focus-within:border-border-strong'
    }`}>
      <span aria-hidden="true" className={`absolute left-0 inset-y-3 w-0.5 rounded-full ${
        record.scope === 'personal' ? 'bg-primary/40' : 'bg-text-link/60'
      }`} />
      <div className="min-w-0 flex-1 space-y-1.5">
        <div className="flex items-center gap-2">
          <Chip tone={record.scope === 'personal' ? 'neutral' : 'accent'}>{memoryKindLabel(record.memoryKind)}</Chip>
          <h3 title={title} className="min-w-0 flex-1 truncate text-body leading-5 font-semibold">
            {mobile ? title : (
              <button type="button" className="block truncate text-left w-full after:absolute after:inset-0 after:rounded-md focus-visible:outline-focus"
                disabled={busy} onClick={() => onDetail(record)}>{title}</button>
            )}
          </h3>
          {replaced && <Chip>已被替代</Chip>}
          {!mobile && <span className="max-w-[25%] truncate text-xs text-text-secondary" title={location}>{location}</span>}
          <time className="text-micro text-text-caption shrink-0 tabular-nums">{memoryTime(record.updatedAtMs)}</time>
        </div>
        {record.memorySummary && (
          <p className="line-clamp-2 text-row text-text-secondary [overflow-wrap:anywhere]">{record.memorySummary}</p>
        )}
        {(mobile || Boolean(record.tags?.length) || (searching && record.matchSource)) && (
          <div className="flex items-center flex-wrap gap-1.5 text-xs text-text-tertiary">
            {mobile && <span className="max-w-full truncate" title={location}>{location}</span>}
            {record.tags?.map((tag, index) => (
              <span key={index} className="truncate max-w-full bg-surface-sunken rounded-full px-2 py-0.5" title={tag}>{tag}</span>
            ))}
            {searching && record.matchSource && <span className="text-text-link">{matchLabels[record.matchSource]}</span>}
          </div>
        )}
      </div>
      {mobile ? (
        <div className="hairline-t border-border-hairline flex items-center justify-end gap-2 pt-1">
          <Button className="min-w-11 min-h-11" disabled={busy} onClick={() => onDetail(record)}>详情</Button>
          <Button className="min-w-11 min-h-11" variant="outline" disabled={busy || replaced} onClick={() => onEdit(record)}>编辑</Button>
        </div>
      ) : (
        <div className="relative flex items-center gap-1 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 pointer-coarse:opacity-100">
          <IconButton label="查看详情" disabled={busy} onClick={() => onDetail(record)}><ChevronRightIcon size={14} /></IconButton>
          <IconButton label="编辑" disabled={busy || replaced} onClick={() => onEdit(record)}><EditIcon size={14} /></IconButton>
          <IconButton label={actionLabels[action]} disabled={busy || replaced} onClick={() => onAction(record, action)}>
            {isArchived(record) ? <ArchiveRestoreIcon size={14} /> : <ArchiveIcon size={14} />}
          </IconButton>
          <IconButton label="遗忘" disabled={busy} onClick={() => onAction(record, 'forget')}><TrashIcon size={14} /></IconButton>
        </div>
      )}
    </li>
  );
};

interface Props extends CardProps {
  records: MemoryRecord[];
  error: string | null;
  loading: boolean;
  loadingMore: boolean;
  onMore?: () => void;
  onRetry: () => void;
}

export const MemoryCardList: React.FC<Props> = ({
  records, error, loading, loadingMore, onMore, onRetry, ...card
}) => (
  <div className="flex-1 min-h-0 min-w-0 overflow-y-auto scroll-visible space-y-2 pb-3 [overflow-wrap:anywhere]" aria-busy={loading || loadingMore}>
    {error && <Banner tone="danger" icon={<AlertCircleIcon size={16} />} title={error}
      action={<Button className={card.mobile ? 'min-h-11 min-w-11' : ''} onClick={onRetry}>重试</Button>} />}
    {loading ? <LoadingState label="正在读取记忆" /> : records.length ? (
      <>
        <ul className="space-y-2">
          {records.map((record) => <MemoryCard key={record.memoryId} record={record} {...card} />)}
        </ul>
        {onMore && <div className="flex justify-center">
          <Button disabled={loadingMore} className={card.mobile ? 'min-h-11 min-w-11' : ''} onClick={onMore}>

            {loadingMore ? '正在加载' : '加载更多'}
          </Button>
        </div>}
      </>
    ) : !error && (
      <EmptyState icon={<BrainIcon size={24} />} title={card.searching ? '没有匹配的记忆' : '暂无记忆'}
        description={card.searching ? '换个关键词试试' : '换个筛选条件试试'} />
    )}
  </div>
);
