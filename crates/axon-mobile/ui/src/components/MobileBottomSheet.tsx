import React, { useEffect, useRef, useState } from 'react';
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

/** 原生底部弹出表单（Bottom Sheet）：顶部拖把条、下拉手势关闭、系统返回拦截与底部安全区适配。 */
export const MobileBottomSheet: React.FC<MobileBottomSheetProps> = ({
  open,
  onClose,
  title,
  actions,
  children,
}) => {
  const [dragOffsetY, setDragOffsetY] = useState(0);
  const [dragging, setDragging] = useState(false);
  const startYRef = useRef<number | null>(null);
  const dragOffsetYRef = useRef(0);
  const sheetRef = useRef<HTMLElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  useFocusTrap(sheetRef, open);

  useEffect(() => {
    if (!open) {
      startYRef.current = null;
      dragOffsetYRef.current = 0;
      setDragOffsetY(0);
      setDragging(false);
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
    startYRef.current = event.clientY;
    dragOffsetYRef.current = 0;
    setDragOffsetY(0);
    setDragging(true);
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleDragMove = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (startYRef.current === null) return;
    const delta = Math.max(0, event.clientY - startYRef.current);
    dragOffsetYRef.current = delta;
    setDragOffsetY(delta);
  };

  const handleDragEnd = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (startYRef.current === null) return;
    const dropped = dragOffsetYRef.current > 72 || event.clientY - startYRef.current > 72;
    startYRef.current = null;
    dragOffsetYRef.current = 0;
    setDragOffsetY(0);
    setDragging(false);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (dropped) {
      triggerHaptic('selection');
      onCloseRef.current();
    }
  };

  const sheetNode = (
    <div
      style={{ height: 'var(--app-viewport-height, 100dvh)' }}
      className="fixed inset-x-0 top-0 z-[1000] flex items-end justify-center"
    >
      <div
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
          transform: `translateY(${dragOffsetY}px)`,
          transition: dragging ? 'none' : undefined,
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
