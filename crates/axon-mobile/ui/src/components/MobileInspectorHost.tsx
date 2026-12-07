import React, { useEffect, useState } from 'react';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { CloseIcon } from '@axon/ui-core/icons';
import { registerBackHandler } from '../layout/nativeBridge';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileInspectorHostProps {
  /** 是否显示。 */
  open: boolean;
  /** 关闭回调。 */
  onClose: () => void;
  /** 面板标题。 */
  title: string;
  /** 停靠形态：宽屏右侧停靠分栏，窄屏与中屏走底部弹出层。 */
  placement?: InspectorPlacement;
  /** 标题栏右侧辅助动作（例如重新读取）。 */
  actions?: React.ReactNode;
  /** 正文内容。 */
  children: React.ReactNode;
}

/**
 * 自适应副视图容器：窄屏/中屏承载为底部 Sheet，大屏（>= 760px）自动切为右侧 Split Inspector，
 * 状态切换期间保持同一内容槽位避免丢失滚动与请求状态。
 */
export const MobileInspectorHost: React.FC<MobileInspectorHostProps> = ({
  open,
  onClose,
  title,
  placement = 'sheet',
  actions,
  children,
}) => {
  const [dockWidthPx, setDockWidthPx] = useState<number | null>(null);

  useEffect(() => {
    if (!open || placement !== 'dock') return undefined;
    return registerBackHandler(() => {
      onClose();
      return true;
    });
  }, [open, placement, onClose]);

  if (!open) return null;

  if (placement === 'dock') {
    return (
      <aside
        role="complementary"
        aria-label={title}
        style={{ width: dockWidthPx !== null ? `${dockWidthPx}px` : 'clamp(340px, 44%, 540px)' }}
        className="relative shrink-0 h-full flex flex-col bg-surface hairline-l border-border-hairline overflow-clip"
      >
        <div
          role="separator"
          aria-orientation="vertical"
          title="拖动调整右侧面板宽度"
          onPointerDown={(event) => {
            const startX = event.clientX;
            const aside = event.currentTarget.parentElement;
            const initialWidth = aside?.getBoundingClientRect().width ?? 420;
            const containerWidth = aside?.parentElement?.getBoundingClientRect().width ?? 960;
            const maxAllowed = Math.max(340, Math.min(540, Math.floor(containerWidth - 400)));
            const onMove = (moveEvent: PointerEvent) => {
              const delta = startX - moveEvent.clientX;
              const next = Math.max(340, Math.min(maxAllowed, Math.round(initialWidth + delta)));
              setDockWidthPx(next);
            };
            const onUp = () => {
              window.removeEventListener('pointermove', onMove);
              window.removeEventListener('pointerup', onUp);
              window.removeEventListener('pointercancel', onUp);
            };
            window.addEventListener('pointermove', onMove);
            window.addEventListener('pointerup', onUp);
            window.addEventListener('pointercancel', onUp);
          }}
          className="absolute inset-y-0 left-0 w-1.5 -ml-0.5 cursor-col-resize z-10 hover:bg-focus/30 transition-colors"
        />
        <header className="shrink-0 h-[44px] px-3.5 hairline-b border-border-hairline flex items-center justify-between gap-2 bg-surface">
          <Text size="sm" strong className="min-w-0 truncate">
            {title}
          </Text>
          <div className="shrink-0 flex items-center gap-1">
            {actions}
            <IconButton label="关闭右侧面板" className="min-w-[36px] min-h-[36px]" onClick={onClose}>
              <CloseIcon size={16} />
            </IconButton>
          </div>
        </header>
        <div className="flex-1 min-h-0 overflow-y-auto scroll-visible px-4 pt-3 pb-4">
          {children}
        </div>
      </aside>
    );
  }

  return (
    <MobileBottomSheet open={open} onClose={onClose} title={title} actions={actions}>
      {children}
    </MobileBottomSheet>
  );
};
