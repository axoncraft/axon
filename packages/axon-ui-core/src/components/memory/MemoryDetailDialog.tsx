import React, { useEffect } from 'react';
import { AlertCircleIcon } from '../../icons';
import type { MemoryRecord } from '../../memoryTypes';
import { Dialog } from '../ui/overlays';
import { Banner } from '../ui/surfaces';
import { MemoryDetailActions, MemoryDetailContent, type MemoryDetailRenderProps } from './MemoryDetailContent';
import { actionLabels, memoryTitle, type RegisterBack } from './memoryModel';

export const MemoryDetailDialog: React.FC<MemoryDetailRenderProps> = (props) => (
  <Dialog open title="记忆详情" onClose={props.onClose} size="lg">
    <MemoryDetailContent {...props} key={props.memoryId} />
    <MemoryDetailActions {...props} />
  </Dialog>
);

export interface Confirmation {
  record: MemoryRecord;
  action: 'forget' | 'remove';
}

export const MemoryConfirmation: React.FC<Confirmation & {
  busy: boolean;
  error: string | null;
  onClose: () => void;
  onConfirm: () => void;
  registerBack?: RegisterBack;
}> = ({ record, action, busy, error, onClose, onConfirm, registerBack }) => {
  useEffect(() => registerBack?.(() => {
    if (!busy) onClose();
    return true;
  }), [registerBack, busy, onClose]);
  return (
    <Dialog open size="sm" title={`确认${actionLabels[action]}这条记忆？`}
      onClose={() => { if (!busy) onClose(); }}
      primary={{ label: '取消', disabled: busy, onClick: onClose }}
      secondary={{ label: actionLabels[action], busy, busyLabel: '处理中', danger: true, onClick: onConfirm }}>
      <div className="space-y-2 text-row [overflow-wrap:anywhere]">
        <p className="font-semibold">{memoryTitle(record)}</p>
        {record.relativePath && <p className="text-xs text-text-tertiary">{record.relativePath}</p>}
        <p>{action === 'forget' ? '移入回收站，立即退出列表、搜索和对话召回。' : '将从磁盘永久删除这条记忆，不经过回收站，操作不可恢复。'}</p>
        {error && <Banner tone="danger" icon={<AlertCircleIcon size={16} />} title={error} />}
      </div>
    </Dialog>
  );
};
