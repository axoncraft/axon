import React, { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { CloseIcon } from '@axon/ui-core/icons';
import { registerBackHandler, triggerHaptic } from '../layout/nativeBridge';

export interface MobileBottomSheetProps {
  /** 是否打开底部弹出层。 */
  open: boolean;
  /** 关闭回调。 */
  onClose: () => void;
  /** 面板标题。 */
  title: string;
  /** 标题右侧可选动作区。 */
  actions?: React.ReactNode;
  children: React.ReactNode;
}

/** 原生底部弹出表单（Bottom Sheet）：顶部拖把条、下拉手势关闭、系统返回拦截与底部安全区适配。 */
export const MobileBottomSheet: React.FC<MobileBottomSheetProps> = ({
  open,
  onClose,
  title,
  actions,
  children,
}) => {
  const [dragOffsetY, setDragOffsetY] = useState(0);
  const startYRef = useRef<number | null>(null);

  useEffect(() => {
    if (!open) {
      setDragOffsetY(0);
      return;
    }
    triggerHaptic('selection');
    return registerBackHandler(() => {
      onClose();
      return true;
    });
  }, [open, onClose]);

  if (!open) {
    return null;
  }

  const handleDragStart = (event: React.PointerEvent<HTMLDivElement>): void => {
    startYRef.current = event.clientY;
    setDragOffsetY(0);
  };

  const handleDragMove = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (startYRef.current === null) return;
    const delta = event.clientY - startYRef.current;
    setDragOffsetY(delta > 0 ? delta : 0);
  };

  const handleDragEnd = (): void => {
    if (startYRef.current === null) return;
    const dropped = dragOffsetY > 72;
    startYRef.current = null;
    setDragOffsetY(0);
    if (dropped) {
      triggerHaptic('selection');
      onClose();
    }
  };

  const sheetNode = (
    <div
      style={{ height: 'var(--app-viewport-height, 100dvh)' }}
      className="fixed inset-x-0 top-0 z-[1000] flex items-end justify-center"
    >
      <div
        aria-hidden="true"
        onClick={onClose}
        style={{ height: 'var(--app-viewport-height, 100dvh)' }}
        className="mobile-backdrop fixed inset-x-0 top-0 bg-scrim opacity-100"
      />
      <section
        role="dialog"
        aria-modal="true"
        aria-label={title}
        style={{
          transform: `translateY(${dragOffsetY}px)`,
          maxHeight: 'min(82dvh, calc(var(--app-viewport-height, 100dvh) - var(--safe-top) - 16px))',
          paddingBottom: 'calc(16px + var(--effective-safe-bottom, var(--safe-bottom)))',
        }}
        className="mobile-sheet-panel relative z-10 w-full max-w-xl flex flex-col bg-surface rounded-t-[20px] shadow-panel hairline-t border-border-hairline overflow-clip"
      >
        <div
          onPointerDown={handleDragStart}
          onPointerMove={handleDragMove}
          onPointerUp={handleDragEnd}
          onPointerCancel={handleDragEnd}
          className="shrink-0 pt-2.5 pb-2 px-4 flex flex-col gap-2 hairline-b border-border-hairline touch-none"
        >
          <div className="flex justify-center">
            <span aria-hidden="true" className="w-9 h-1 rounded-full bg-border-strong" />
          </div>
          <div className="flex items-center justify-between gap-2">
            <Text size="sm" strong className="truncate">
              {title}
            </Text>
            <div className="flex items-center gap-1 shrink-0">
              {actions}
              <IconButton label="关闭底部表单" className="min-w-[44px] min-h-[44px]" onClick={onClose}>
                <CloseIcon size={16} />
              </IconButton>
            </div>
          </div>
        </div>

        <div className="flex-1 min-h-0 overflow-y-auto px-4 pt-3">{children}</div>
      </section>
    </div>
  );

  return typeof document === 'undefined' ? sheetNode : createPortal(sheetNode, document.body);
};
