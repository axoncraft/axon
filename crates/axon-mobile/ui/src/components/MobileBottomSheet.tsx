import React, { useEffect, useRef } from 'react';
import { createPortal } from 'react-dom';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { useFocusTrap } from '@axon/ui-core/components/ui/useFocusTrap';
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

/** 原生底部弹出表单（Bottom Sheet）：顶部拖把条、120fps 纯合成层下拉关闭、系统返回拦截与底部安全区适配。 */
export const MobileBottomSheet: React.FC<MobileBottomSheetProps> = ({
  open,
  onClose,
  title,
  actions,
  children,
}) => {
  const dragMetaRef = useRef<{ startY: number; startedAt: number; lastY: number } | null>(null);
  const sheetRef = useRef<HTMLElement | null>(null);
  const backdropRef = useRef<HTMLDivElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useFocusTrap(sheetRef, open);

  const resetSheetTransform = (): void => {
    const sheet = sheetRef.current;
    if (sheet !== null) {
      sheet.style.transition = '';
      sheet.style.transform = '';
    }
    const backdrop = backdropRef.current;
    if (backdrop !== null) {
      backdrop.style.transition = '';
      backdrop.style.opacity = '';
    }
  };

  useEffect(() => {
    if (!open) {
      dragMetaRef.current = null;
      resetSheetTransform();
      return;
    }
    triggerHaptic('selection');
    return registerBackHandler(() => {
      onCloseRef.current();
      return true;
    });
  }, [open]);

  useEffect(() => {
    if (!open) return undefined;
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return;
      const dialogs = document.querySelectorAll('[role="dialog"][aria-modal="true"]');
      if (dialogs.item(dialogs.length - 1) !== sheetRef.current) return;
      event.preventDefault();
      onCloseRef.current();
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [open]);

  if (!open) {
    return null;
  }

  const handleDragStart = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (!event.isPrimary) return;
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest('button, a, input, [role="button"]') !== null) return;
    dragMetaRef.current = {
      startY: event.clientY,
      startedAt: performance.now(),
      lastY: event.clientY,
    };
    if (sheetRef.current !== null) sheetRef.current.style.transition = 'none';
    if (backdropRef.current !== null) backdropRef.current.style.transition = 'none';
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleDragMove = (event: React.PointerEvent<HTMLDivElement>): void => {
    const meta = dragMetaRef.current;
    if (meta === null) return;
    meta.lastY = event.clientY;
    const delta = Math.max(0, event.clientY - meta.startY);
    if (sheetRef.current !== null) {
      sheetRef.current.style.transform = `translate3d(0, ${delta.toFixed(1)}px, 0)`;
    }
    if (backdropRef.current !== null) {
      backdropRef.current.style.opacity = String(Math.max(0.15, 1 - delta / 360));
    }
  };

  const handleDragEnd = (event: React.PointerEvent<HTMLDivElement>): void => {
    const meta = dragMetaRef.current;
    if (meta === null) return;
    const dy = Math.max(0, Math.max(meta.lastY, event.clientY) - meta.startY);
    const elapsedMs = Math.max(16, performance.now() - meta.startedAt);
    const velocity = dy / elapsedMs;
    const dropped = dy > 72 || (dy > 32 && velocity > 0.45);
    dragMetaRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (dropped) {
      triggerHaptic('selection');
      onCloseRef.current();
    } else {
      resetSheetTransform();
    }
  };

  const sheetNode = (
    <div
      style={{ height: 'var(--app-viewport-height, 100dvh)' }}
      className="fixed inset-x-0 top-0 z-[1000] flex items-end justify-center"
    >
      <div
        ref={backdropRef}
        aria-hidden="true"
        onClick={() => onCloseRef.current()}
        style={{ height: 'var(--app-viewport-height, 100dvh)' }}
        className="mobile-backdrop fixed inset-x-0 top-0 bg-scrim opacity-100"
      />
      <section
        ref={sheetRef}
        role="dialog"
        aria-modal="true"
        aria-label={title}
        tabIndex={-1}
        style={{
          maxHeight: 'min(82dvh, calc(var(--app-viewport-height, 100dvh) - var(--safe-top) - 16px))',
          paddingBottom: 'calc(16px + var(--effective-safe-bottom, var(--safe-bottom)))',
        }}
        className="mobile-sheet-panel relative z-10 w-full max-w-xl flex flex-col bg-surface rounded-t-[20px] shadow-panel hairline-t border-border-hairline overflow-clip focus:outline-none"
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
              <IconButton label="关闭底部表单" className="min-w-[44px] min-h-[44px]" onClick={() => onCloseRef.current()}>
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
