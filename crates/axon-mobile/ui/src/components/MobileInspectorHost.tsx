import React, { useEffect, useRef, useState } from 'react';
import { IconButton } from '@axon/ui-core/components/ui/controls';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { useFocusTrap } from '@axon/ui-core/components/ui/useFocusTrap';
import { CloseIcon } from '@axon/ui-core/icons';
import { registerBackHandler, triggerHaptic } from '../layout/nativeBridge';
import { clampInspectorWidth, type InspectorPlacement } from '../layout/inspectorPlacement';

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
  const [dragOffsetY, setDragOffsetY] = useState(0);
  const [draggingSheet, setDraggingSheet] = useState(false);
  const panelRef = useRef<HTMLElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const resizeDragCleanupRef = useRef<(() => void) | null>(null);
  const sheetStartYRef = useRef<number | null>(null);
  const sheetDragYRef = useRef(0);

  useFocusTrap(panelRef, open && placement === 'sheet');

  useEffect(() => {
    if (!open) {
      resizeDragCleanupRef.current?.();
      resizeDragCleanupRef.current = null;
      sheetStartYRef.current = null;
      sheetDragYRef.current = 0;
      setDragOffsetY(0);
      setDraggingSheet(false);
      return undefined;
    }
    if (placement === 'sheet') {
      triggerHaptic('selection');
    } else {
      sheetStartYRef.current = null;
      sheetDragYRef.current = 0;
      setDragOffsetY(0);
      setDraggingSheet(false);
    }
    return registerBackHandler(() => {
      onCloseRef.current();
      return true;
    });
  }, [open, placement]);

  useEffect(() => {
    if (placement !== 'dock') {
      resizeDragCleanupRef.current?.();
      resizeDragCleanupRef.current = null;
      return undefined;
    }
    const panel = panelRef.current;
    const container = panel?.parentElement?.parentElement;
    if (container === null || container === undefined || typeof ResizeObserver === 'undefined') {
      return undefined;
    }
    const syncClamp = (): void => {
      const width = container.getBoundingClientRect().width;
      setDockWidthPx((prev) => (prev === null ? prev : clampInspectorWidth(width, prev)));
    };
    const observer = new ResizeObserver(syncClamp);
    observer.observe(container);
    return () => observer.disconnect();
  }, [placement, open]);

  useEffect(() => {
    if (!open || placement !== 'sheet') return undefined;
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return;
      const dialogs = document.querySelectorAll('[role="dialog"][aria-modal="true"]');
      if (dialogs.item(dialogs.length - 1) !== panelRef.current) return;
      event.preventDefault();
      onCloseRef.current();
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [open, placement]);

  useEffect(() => () => {
    resizeDragCleanupRef.current?.();
    resizeDragCleanupRef.current = null;
  }, []);

  if (!open) return null;

  const isDock = placement === 'dock';

  const handleSheetStart = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (isDock || !event.isPrimary) return;
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest('button, a, input, [role="button"]') !== null) return;
    sheetStartYRef.current = event.clientY;
    sheetDragYRef.current = 0;
    setDragOffsetY(0);
    setDraggingSheet(true);
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleSheetMove = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (isDock || sheetStartYRef.current === null) return;
    const delta = Math.max(0, event.clientY - sheetStartYRef.current);
    sheetDragYRef.current = delta;
    setDragOffsetY(delta);
  };

  const handleSheetEnd = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (isDock || sheetStartYRef.current === null) return;
    const dropped = sheetDragYRef.current > 72 || event.clientY - sheetStartYRef.current > 72;
    sheetStartYRef.current = null;
    sheetDragYRef.current = 0;
    setDragOffsetY(0);
    setDraggingSheet(false);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (dropped) {
      triggerHaptic('selection');
      onCloseRef.current();
    }
  };

  const handleSeparatorDown = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (!isDock || !event.isPrimary) return;
    event.preventDefault();
    resizeDragCleanupRef.current?.();
    const startX = event.clientX;
    const aside = panelRef.current;
    const initialWidth = aside?.getBoundingClientRect().width ?? 420;
    const containerWidth = aside?.parentElement?.parentElement?.getBoundingClientRect().width ?? 960;
    const onMove = (moveEvent: PointerEvent): void => {
      const delta = startX - moveEvent.clientX;
      setDockWidthPx(clampInspectorWidth(containerWidth, initialWidth + delta));
    };
    const cleanup = (): void => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', cleanup);
      window.removeEventListener('pointercancel', cleanup);
      if (resizeDragCleanupRef.current === cleanup) {
        resizeDragCleanupRef.current = null;
      }
    };
    resizeDragCleanupRef.current = cleanup;
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', cleanup);
    window.addEventListener('pointercancel', cleanup);
  };

  return (
    <div
      className={
        isDock
          ? 'contents'
          : 'fixed inset-x-0 top-0 z-[1000] flex items-end justify-center'
      }
      style={isDock ? undefined : { height: 'var(--app-viewport-height, 100dvh)' }}
    >
      {!isDock && (
        <div
          aria-hidden="true"
          onClick={() => onCloseRef.current()}
          style={{ height: 'var(--app-viewport-height, 100dvh)' }}
          className="mobile-backdrop fixed inset-x-0 top-0 bg-scrim opacity-100"
        />
      )}
      <section
        ref={panelRef}
        role={isDock ? 'complementary' : 'dialog'}
        aria-modal={isDock ? undefined : true}
        aria-label={title}
        tabIndex={-1}
        style={
          isDock
            ? { width: dockWidthPx !== null ? `${dockWidthPx}px` : 'clamp(340px, 44%, 540px)' }
            : {
                transform: `translateY(${dragOffsetY}px)`,
                transition: draggingSheet ? 'none' : undefined,
                maxHeight:
                  'min(82dvh, calc(var(--app-viewport-height, 100dvh) - var(--safe-top) - 16px))',
                paddingBottom: 'calc(16px + var(--effective-safe-bottom, var(--safe-bottom)))',
              }
        }
        className={
          isDock
            ? 'relative shrink-0 h-full flex flex-col bg-surface hairline-l border-border-hairline overflow-clip focus:outline-none'
            : 'mobile-sheet-panel relative z-10 w-full max-w-xl flex flex-col bg-surface rounded-t-[20px] shadow-panel hairline-t border-border-hairline overflow-clip focus:outline-none'
        }
      >
        {isDock && (
          <div
            role="separator"
            aria-orientation="vertical"
            title="拖动调整右侧面板宽度"
            onPointerDown={handleSeparatorDown}
            className="absolute inset-y-0 left-0 w-3 -ml-1.5 cursor-col-resize z-10 touch-none flex justify-center group"
          >
            <span className="w-0.5 h-full group-hover:bg-focus/40 transition-colors" />
          </div>
        )}
        <header
          onPointerDown={handleSheetStart}
          onPointerMove={handleSheetMove}
          onPointerUp={handleSheetEnd}
          onPointerCancel={handleSheetEnd}
          className={
            isDock
              ? 'shrink-0 h-[44px] px-3.5 hairline-b border-border-hairline flex items-center justify-between gap-2 bg-surface'
              : 'shrink-0 pt-2.5 pb-2 px-4 flex flex-col gap-2 hairline-b border-border-hairline touch-none bg-surface'
          }
        >
          {!isDock && (
            <div className="flex justify-center">
              <span aria-hidden="true" className="w-9 h-1 rounded-full bg-border-strong" />
            </div>
          )}
          <div className={isDock ? 'flex items-center justify-between gap-2 w-full min-w-0' : 'flex items-center justify-between gap-2'}>
            <Text size="sm" strong className="min-w-0 truncate">
              {title}
            </Text>
            <div className="shrink-0 flex items-center gap-1">
              {actions}
              <IconButton
                label={isDock ? '关闭右侧面板' : '关闭底部表单'}
                className="min-w-[36px] min-h-[36px]"
                onClick={() => onCloseRef.current()}
              >
                <CloseIcon size={16} />
              </IconButton>
            </div>
          </div>
        </header>
        <div className={isDock ? 'flex-1 min-h-0 overflow-y-auto scroll-visible px-4 pt-3 pb-4' : 'flex-1 min-h-0 overflow-y-auto px-4 pt-3'}>
          {children}
        </div>
      </section>
    </div>
  );
};
