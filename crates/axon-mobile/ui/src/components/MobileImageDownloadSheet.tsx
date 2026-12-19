import React from 'react';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { DownloadIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileImageDownloadSheetProps {
  open: boolean;
  onClose: () => void;
  onDownload: () => void;
}

/**
 * 长按正文图片弹出的下载菜单。
 *
 * 长按只负责打开这里的确认菜单；用户按下「下载」后才真正把字节写入系统相册，
 * 避免误触长按直接把图片存进相册。
 */
export const MobileImageDownloadSheet: React.FC<MobileImageDownloadSheetProps> = ({
  open,
  onClose,
  onDownload,
}) => (
  <MobileBottomSheet open={open} onClose={onClose} title="图片">
    <button
      type="button"
      className="w-full flex items-center gap-3 rounded-xl bg-surface-sunken px-3 py-3 min-h-[64px] text-left mobile-pressable"
      onClick={() => {
        triggerHaptic('selection');
        onDownload();
      }}
    >
      <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-full bg-surface hairline border-border-hairline text-text-primary">
        <DownloadIcon size={16} />
      </span>
      <span className="flex min-w-0 flex-col gap-0.5">
        <Text size="sm" strong>
          下载
        </Text>
        <Text tone="tertiary" size="micro">
          保存图片到系统相册
        </Text>
      </span>
    </button>
    <div className="h-1" />
  </MobileBottomSheet>
);
