import React, { useEffect, useMemo, useRef, useState } from 'react';
import type { SessionItem, WorkspaceItem } from '../types';
import {
  ArchiveIcon,
  CloseIcon,
  CornerDownLeftIcon,
  IconCompose,
  PinFillIcon,
  SearchIcon,
} from '../icons';
import { IconButton, Input } from './ui/controls';
import { Modal } from './ui/modal';
import { Chip, EmptyState, StateDot, Text } from './ui/surfaces';
import type { ArchivedFilter } from './ViewOptionsMenu';
import { filterSearchSessions, formatSessionSearchTime } from './sessionSearch';

export interface SessionSearchModalProps {
  /** 是否打开搜索弹窗。 */
  open: boolean;
  /** 关闭回调。 */
  onClose: () => void;
  /** 当前工作区与会话列表。 */
  workspaces: WorkspaceItem[];
  /** 当前激活会话 ID。 */
  selectedSessionId: string | null;
  /** 选中某条会话并跳转。 */
  onSelectSession: (workspace: WorkspaceItem, session: SessionItem) => void;
  /** 点击「快捷创建 -> 新对话」回调。 */
  onCreateNew: () => void;
}

const FILTER_PILLS: Array<{ value: ArchivedFilter; label: string }> = [
  { value: 'hide', label: '对话' },
  { value: 'show', label: '全部' },
  { value: 'only', label: '已归档' },
];

/** 居中偏上的全局会话搜索弹窗：支持归档分档切换、关键词即时检索与快捷新建会话。 */
export const SessionSearchModal: React.FC<SessionSearchModalProps> = ({
  open,
  onClose,
  workspaces,
  selectedSessionId,
  onSelectSession,
  onCreateNew,
}) => {
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<ArchivedFilter>('hide');
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) return;
    setQuery('');
    setFilter('hide');
    setActiveIndex(0);
    const timer = window.setTimeout(() => {
      inputRef.current?.focus();
    }, 40);
    return () => window.clearTimeout(timer);
  }, [open]);

  const results = useMemo(
    () => filterSearchSessions(workspaces, query, filter),
    [workspaces, query, filter],
  );

  useEffect(() => {
    setActiveIndex(0);
  }, [query, filter]);

  const multiWorkspace = workspaces.length > 1;
  const trimmed = query.trim();
  const listHeading =
    trimmed.length > 0
      ? `搜索结果 (${results.length})`
      : filter === 'only'
        ? '已归档对话'
        : '最近对话';

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>): void => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === 'ArrowDown') {
      if (results.length === 0) return;
      event.preventDefault();
      setActiveIndex((prev) => (prev + 1) % results.length);
    } else if (event.key === 'ArrowUp') {
      if (results.length === 0) return;
      event.preventDefault();
      setActiveIndex((prev) => (prev - 1 + results.length) % results.length);
    } else if (event.key === 'Enter') {
      const target = results[activeIndex];
      if (target !== undefined) {
        event.preventDefault();
        onSelectSession(target.workspace, target.session);
        onClose();
      } else if (trimmed.length === 0) {
        event.preventDefault();
        onCreateNew();
        onClose();
      }
    }
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      title="搜索会话"
      variant="headless"
      placement="upper"
      panelClassName="w-full max-w-[600px] max-h-full h-[min(540px,calc(var(--app-viewport-height,100vh)*0.78))]"
    >
      <div
        className="w-full flex-1 min-h-0 flex flex-col bg-surface select-none"
        onKeyDown={handleKeyDown}
      >
        <div className="shrink-0 px-4 pt-4 pb-2.5 space-y-2.5 hairline-b border-border-hairline">
          <div className="flex items-center gap-2">
            <div className="flex-1 min-w-0">
              <Input
                ref={inputRef}
                icon={<SearchIcon size={15} />}
                value={query}
                placeholder="搜索会话名称或工作区"
                onChange={(event) => setQuery(event.target.value)}
                onClear={query.length > 0 ? () => setQuery('') : undefined}
                className="h-10 rounded-md"
              />
            </div>
            <IconButton label="关闭搜索" size="md" onClick={onClose}>
              <CloseIcon size={16} />
            </IconButton>
          </div>

          <div role="tablist" aria-label="会话归档筛选" className="flex items-center gap-1.5">
            {FILTER_PILLS.map((pill) => {
              const selected = filter === pill.value;
              return (
                <button
                  key={pill.value}
                  type="button"
                  role="tab"
                  aria-selected={selected}
                  onClick={() => setFilter(pill.value)}
                  className={`h-7 px-3 rounded-full text-xs cursor-pointer ${
                    selected
                      ? 'bg-focus-soft text-text-link font-medium'
                      : 'bg-hover text-text-secondary hover:text-text-primary'
                  }`}
                >
                  {pill.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto scroll-visible px-4 py-3 space-y-4">
          {trimmed.length === 0 && (
            <div className="space-y-1.5">
              <Text tone="tertiary" size="micro" className="block px-1.5">
                快捷创建
              </Text>
              <button
                type="button"
                onClick={() => {
                  onCreateNew();
                  onClose();
                }}
                className="w-full flex items-center justify-between gap-2 px-3 min-h-[44px] rounded-md bg-hover hover:bg-active text-left cursor-pointer"
              >
                <span className="inline-flex items-center gap-2.5 min-w-0 text-text-primary">
                  <IconCompose size={15} className="shrink-0 text-text-secondary" />
                  <Text size="sm" strong>
                    新对话
                  </Text>
                </span>
                <CornerDownLeftIcon size={14} className="shrink-0 text-text-tertiary" />
              </button>
            </div>
          )}

          <div className="space-y-1">
            <Text tone="tertiary" size="micro" className="block px-1.5 pb-0.5">
              {listHeading}
            </Text>
            {results.length === 0 ? (
              <div className="py-6">
                <EmptyState
                  title={
                    trimmed.length > 0
                      ? '未找到匹配的会话'
                      : filter === 'only'
                        ? '暂无已归档会话'
                        : '暂无可展示会话'
                  }
                  description={
                    trimmed.length > 0
                      ? '可尝试更换关键词或切换到「全部」查看已归档会话'
                      : '点击上方「新对话」即可发起新对话'
                  }
                />
              </div>
            ) : (
              results.map(({ workspace, session }, index) => {
                const active = session.id === selectedSessionId;
                const focused = index === activeIndex;
                const timeLabel = formatSessionSearchTime(session.updated_at);
                return (
                  <button
                    key={session.id}
                    type="button"
                    onMouseEnter={() => setActiveIndex(index)}
                    onClick={() => {
                      onSelectSession(workspace, session);
                      onClose();
                    }}
                    className={`w-full flex items-center justify-between gap-2.5 px-3 min-h-[44px] rounded-md text-left cursor-pointer ${
                      active || focused ? 'bg-hover' : 'hover:bg-hover'
                    }`}
                  >
                    <span className="flex items-center gap-2.5 min-w-0 flex-1">
                      <span className="shrink-0 text-text-tertiary flex items-center">
                        {session.archived ? (
                          <ArchiveIcon size={14} />
                        ) : session.pinned ? (
                          <PinFillIcon size={14} className="text-text-link" />
                        ) : (
                          <IconCompose size={14} />
                        )}
                      </span>
                      {session.running && <StateDot state="ongoing" />}
                      <Text
                        size="sm"
                        strong={active}
                        tone={session.archived ? 'secondary' : 'primary'}
                        className="min-w-0 flex-1 truncate"
                      >
                        {session.title}
                      </Text>
                      {multiWorkspace && (
                        <Chip className="shrink-0 max-w-[110px] truncate">{workspace.name}</Chip>
                      )}
                      {session.archived && <Chip className="shrink-0">已归档</Chip>}
                    </span>
                    {timeLabel.length > 0 && (
                      <Text tone="tertiary" size="micro" className="shrink-0 tabular-nums">
                        {timeLabel}
                      </Text>
                    )}
                  </button>
                );
              })
            )}
          </div>
        </div>
      </div>
    </Modal>
  );
};
