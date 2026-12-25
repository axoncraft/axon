import React from 'react';
import { PlusIcon, SearchIcon } from '../../icons';
import type { MemoryScopeOption } from '../../memoryTypes';
import { IconButton, Input, SegmentedControl } from '../ui/controls';
import { Select } from '../ui/overlays';
import { kindOptions, scopeOptions, statusOptions, type KindFilter, type StatusFilter } from './memoryModel';

export interface MemoryScopeRenderProps {
  options: ReturnType<typeof scopeOptions>;
  value: string;
  onChange: (scope: string) => void;
}

interface Props {
  mobile: boolean;
  kind: KindFilter;
  status: StatusFilter;
  scope: string;
  scopes: MemoryScopeOption[];
  query: string;
  counts: Partial<Record<KindFilter, number>>;
  matched?: number;
  onQuery: (query: string) => void;
  onKind: (kind: KindFilter) => void;
  onStatus: (status: StatusFilter) => void;
  onScope: (scope: string) => void;
  onCreate?: () => void;
  renderScopes?: (props: MemoryScopeRenderProps) => React.ReactNode;
}

export const MemoryToolbar: React.FC<Props> = ({
  mobile, kind, status, scope, scopes, query, counts, matched,
  onQuery, onKind, onStatus, onScope, onCreate, renderScopes,
}) => {
  const select = { value: scope, options: scopeOptions(scopes), onChange: onScope };
  const scopeControl = renderScopes
    ? renderScopes(select)
    : <Select {...select} label="记忆位置" className={mobile ? 'min-w-0 flex-1' : 'w-48'} />;
  return (
    <div className={`shrink-0 min-w-0 ${mobile ? 'mb-1' : 'space-y-3 mb-4'}`}>
      <div className="flex items-center gap-2">
        <Input
          aria-label="搜索记忆"
          icon={<SearchIcon size={16} />}
          className={`flex-1 min-w-0 ${mobile ? 'my-1 min-h-9 [&_input]:min-h-11 [&_input]:text-[16px] [&_button]:min-h-11 [&_button]:min-w-11' : ''}`}
          value={query}
          placeholder="搜索记忆"
          onChange={(event) => onQuery(event.target.value)}
          onClear={query ? () => onQuery('') : undefined}
        />
        {!mobile && scopeControl}
      </div>
      <div className={mobile ? '' : 'flex flex-wrap gap-3 items-center justify-between'}>
        <div role="group" aria-label="记忆类型"
          className={`flex min-w-0 items-center overflow-x-auto overscroll-x-contain motion-safe:scroll-smooth ${mobile ? 'gap-3' : 'gap-1 py-1 px-1'}`}>
          {kindOptions.map(({ value, label }) => (
            <button type="button" key={value} aria-pressed={kind === value} onClick={() => onKind(value)}
              className={`group relative shrink-0 inline-flex items-center justify-center gap-1 font-medium focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus ${
                mobile ? 'text-body leading-5 min-h-11 min-w-11' : 'text-row h-8 rounded-full px-3 hover:bg-hover'
              } ${kind === value ? `text-text-primary ${mobile ? '' : 'bg-active'}` : 'text-text-secondary'}`}>
              {label}
              {counts[value] != null && (
                <span className="text-micro text-text-tertiary tabular-nums">{counts[value]}</span>
              )}
              {mobile && kind === value && <span className="absolute inset-x-0 bottom-0 h-0.5 bg-primary rounded-full" />}
            </button>
          ))}
        </div>
        <div className="flex items-center gap-2 min-w-0">
          {mobile ? (
            <>
              <div role="group" aria-label="归档状态" className="flex shrink-0">
                {statusOptions.map((item) => (
                  <button key={item.value} type="button" aria-pressed={status === item.value}
                    className={`min-h-11 min-w-11 px-1 text-row rounded-sm hover:bg-hover focus-visible:outline-focus ${
                      status === item.value ? 'font-semibold text-text-primary' : 'text-text-tertiary'
                    }`} onClick={() => onStatus(item.value)}>{item.label}</button>
                ))}
              </div>
              {scopeControl}
            </>
          ) : (
            <SegmentedControl label="归档状态" options={statusOptions} value={status} onChange={onStatus} />
          )}
          {(matched != null || (!query.trim() && counts[kind] != null)) && (
            <span className="text-xs text-text-secondary tabular-nums whitespace-nowrap" aria-live="polite">
              {matched != null ? `命中 ${matched}` : counts[kind]} 条
            </span>
          )}
          {onCreate && <IconButton label="新增记忆" className="min-h-11 min-w-11 ml-auto" onClick={onCreate}>
            <PlusIcon size={16} />
          </IconButton>}
        </div>
      </div>
    </div>
  );
};
