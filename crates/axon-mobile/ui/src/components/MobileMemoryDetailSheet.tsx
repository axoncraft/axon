import React, { useState } from 'react';
import { CheckIcon, ChevronDownIcon } from '@axon/ui-core/icons';
import { MemoryDetailActions, MemoryDetailContent } from '@axon/ui-core/components/memory/MemoryDetailContent';
import type { MemoryDetailRenderProps, MemoryScopeRenderProps } from '@axon/ui-core/components/MemoryPage';
import { MobileBottomSheet } from './MobileBottomSheet';

/** 系统返回、焦点与安全区统一由 MobileBottomSheet 承担，不重复注册返回事件。 */
export const MobileMemoryDetailSheet: React.FC<MemoryDetailRenderProps> = (props) => (
  <MobileBottomSheet open title="记忆详情" onClose={props.onClose}>
    <MemoryDetailContent {...props} key={props.memoryId} compact />
    <MemoryDetailActions {...props} key={`actions-${props.memoryId}`} compact />
  </MobileBottomSheet>
);

export const MobileMemoryScopes: React.FC<MemoryScopeRenderProps> = ({ options, value, onChange }) => {
  const [open, setOpen] = useState(false);
  const selected = options.find((item) => item.value === value);
  return (
    <>
      <button type="button" aria-haspopup="dialog" aria-expanded={open} onClick={() => setOpen(true)}
        className="flex items-center min-w-11 min-h-11 flex-1 gap-1 text-row text-text-secondary focus-visible:outline-focus">
        <span className="truncate">{selected?.label ?? '选择位置'}</span>
        <ChevronDownIcon size={14} className="shrink-0" />
      </button>
      <MobileBottomSheet open={open} title="记忆位置" onClose={() => setOpen(false)}>
        {options.map((item) => (
          <button key={item.value} type="button" aria-pressed={item.value === value}
            className="flex items-center gap-2 w-full min-h-11 px-2 py-2 text-body text-left rounded-sm hover:bg-hover focus-visible:outline-focus"
            onClick={() => { onChange(item.value); setOpen(false); }}>
            <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{item.label}</span>
            {item.value === value && <CheckIcon size={16} />}
          </button>
        ))}
      </MobileBottomSheet>
    </>
  );
};
