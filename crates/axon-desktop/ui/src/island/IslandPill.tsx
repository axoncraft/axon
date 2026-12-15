import React, { useEffect, useRef } from 'react';
import { MicrophoneIcon } from '@axon/ui-core/icons';
import { LivingPortrait, type LivingPortraitMood } from '@axon/ui-core/components/persona/LivingPortrait';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import type { IslandEdge } from '@axon/ui-core/types';

/*
 * 独立灵动岛折叠态胶囊与侧边竖条。
 *
 * - 上/下停靠呈现水平圆角胶囊（232x48，外圆角 16px 与内侧 8px 按钮严格同心），
 *   左/右停靠自动变形为竖向窄条（58x168）并呈现紧凑中文状态标签；
 * - 开启贴边自动隐身并静息时呈现极简微缩条；
 * - 鼠标拖拽超过 5px 触发宿主原生跨屏拖拽，松手自动磁吸落边；
 * - 处于默认居中位时单击 0ms 瞬时展开，偏离居中位时保留 140ms 双击居中消歧；
 * - 拖入外部文件时胶囊即刻高亮提示，松手自动展开并暂存附件。
 */

const DRAG_THRESHOLD_PX = 5;
const DOUBLE_CLICK_DISAMBIGUATE_MS = 140;
const CENTER_TOLERANCE_PERMILLE = 150;
const FOCUS_RING = 'focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus';

export interface IslandPillProps {
  visuals: PersonaVisualBundle;
  name: string;
  edge: IslandEdge;
  offsetPermille: number;
  mood: LivingPortraitMood;
  statusLine: string;
  shortLabel: string;
  audioReactive: boolean;
  active: boolean;
  draggable: boolean;
  tucked: boolean;
  dragOver: boolean;
  hasAttention: boolean;
  working?: boolean;
  wakeListening?: boolean;
  onExpandChat: () => void;
  onStartCall: () => void;
  onBeginDrag: () => void;
  onResetPosition: () => void;
}

export const IslandPill: React.FC<IslandPillProps> = ({
  visuals,
  name,
  edge,
  offsetPermille,
  mood,
  statusLine,
  shortLabel,
  audioReactive,
  active,
  draggable,
  tucked,
  dragOver,
  hasAttention,
  working = false,
  wakeListening = false,
  onExpandChat,
  onStartCall,
  onBeginDrag,
  onResetPosition,
}) => {
  const dragOriginRef = useRef<{ x: number; y: number } | null>(null);
  const draggedRef = useRef(false);
  const clickTimerRef = useRef<number | null>(null);
  const horizontal = edge === 'top' || edge === 'bottom';
  const offCenter = Math.abs(offsetPermille - 5_000) > CENTER_TOLERANCE_PERMILLE;

  useEffect(
    () => () => {
      if (clickTimerRef.current !== null) {
        window.clearTimeout(clickTimerRef.current);
        clickTimerRef.current = null;
      }
    },
    [],
  );

  const clearPendingClick = (): void => {
    if (clickTimerRef.current !== null) {
      window.clearTimeout(clickTimerRef.current);
      clickTimerRef.current = null;
    }
  };

  const handleMouseDown = (event: React.MouseEvent<HTMLDivElement>): void => {
    if (!draggable || event.button !== 0) return;
    if ((event.target as HTMLElement | null)?.closest('button') !== null) return;
    dragOriginRef.current = { x: event.clientX, y: event.clientY };
    draggedRef.current = false;

    const handleMove = (moveEvent: MouseEvent): void => {
      const origin = dragOriginRef.current;
      if (origin === null) return;
      const dx = moveEvent.clientX - origin.x;
      const dy = moveEvent.clientY - origin.y;
      if (Math.hypot(dx, dy) >= DRAG_THRESHOLD_PX) {
        draggedRef.current = true;
        clearPendingClick();
        cleanup();
        onBeginDrag();
      }
    };
    const cleanup = (): void => {
      dragOriginRef.current = null;
      window.removeEventListener('mousemove', handleMove);
      window.removeEventListener('mouseup', cleanup);
    };
    window.addEventListener('mousemove', handleMove);
    window.addEventListener('mouseup', cleanup);
  };

  const handleClick = (event: React.MouseEvent<HTMLDivElement>): void => {
    if ((event.target as HTMLElement | null)?.closest('button') !== null) return;
    if (draggedRef.current) {
      draggedRef.current = false;
      return;
    }
    // 贴边隐身、禁拖或已处于居中位时 0ms 瞬时展开，消除原生点击迟滞感。
    if (tucked || !draggable || !offCenter) {
      clearPendingClick();
      onExpandChat();
      return;
    }
    if (event.detail >= 2) {
      clearPendingClick();
      return;
    }
    clearPendingClick();
    clickTimerRef.current = window.setTimeout(() => {
      clickTimerRef.current = null;
      onExpandChat();
    }, DOUBLE_CLICK_DISAMBIGUATE_MS);
  };

  const handleDoubleClick = (event: React.MouseEvent<HTMLDivElement>): void => {
    if ((event.target as HTMLElement | null)?.closest('button') !== null) return;
    clearPendingClick();
    if (draggable) onResetPosition();
  };

  const borderClass = dragOver
    ? 'border-focus'
    : 'border-island-border hover:border-border-strong';

  if (tucked && !dragOver) {
    /*
     * 极限吸边隐身：外层占满 16px 纵深的透明鼠标感应区，视觉本体仅为贴紧屏幕边沿的
     * 3px 极细半透明吸边条（几乎隐入边框）；鼠标一旦触碰该区域即刻滑出恢复待命态。
     */
    const hotZoneAlign =
      edge === 'top'
        ? 'items-start justify-center'
        : edge === 'bottom'
          ? 'items-end justify-center'
          : edge === 'left'
            ? 'items-center justify-start'
            : 'items-center justify-end';
    const sliverShape =
      edge === 'top'
        ? 'w-[44px] h-[3px] rounded-b-full'
        : edge === 'bottom'
          ? 'w-[44px] h-[3px] rounded-t-full'
          : edge === 'left'
            ? 'w-[3px] h-[52px] rounded-r-full'
            : 'w-[3px] h-[52px] rounded-l-full';
    const sliverTone = hasAttention
      ? 'bg-gold/75'
      : audioReactive || working
        ? 'bg-focus/65'
        : 'bg-text-tertiary/28';

    return (
      <div
        role="button"
        tabIndex={0}
        data-edge={edge}
        data-island-tucked="true"
        aria-label={`靠近或点击展开 ${name} 灵动岛`}
        onClick={handleClick}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            onExpandChat();
          }
        }}
        className={`w-full h-full flex ${hotZoneAlign} bg-transparent select-none ${FOCUS_RING}`}
      >
        <span aria-hidden="true" className={`block shrink-0 ${sliverShape} ${sliverTone}`} />
      </div>
    );
  }

  if (!horizontal) {
    return (
      <div
        role="button"
        tabIndex={0}
        data-edge={edge}
        aria-label={`${name} 灵动岛：${dragOver ? '松手添加文件附件' : statusLine}`}
        title={draggable ? '拖拽可吸附屏幕四边，双击居中' : undefined}
        onMouseDown={handleMouseDown}
        onClick={handleClick}
        onDoubleClick={handleDoubleClick}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            onExpandChat();
          }
        }}
        className={`island-peek-in w-[58px] h-[168px] py-2 px-1.5 rounded-[16px] bg-island-surface hairline ${borderClass} shadow-island flex flex-col items-center justify-between select-none transition-colors duration-100 ${FOCUS_RING}`}
      >
        <LivingPortrait
          visuals={visuals}
          name={name}
          size="md"
          mood={dragOver ? 'attention' : mood}
          showStatusDot
          wakeListening={wakeListening}
          audioReactive={audioReactive}
          active={active}
        />

        <div className="flex flex-col items-center gap-1 min-w-0 w-full px-0.5">
          <span
            aria-hidden="true"
            className={`w-1.5 h-1.5 rounded-full ${
              dragOver
                ? 'bg-focus'
                : hasAttention
                  ? 'bg-gold'
                  : mood === 'listening'
                    ? 'bg-focus'
                    : mood === 'speaking'
                      ? 'bg-ok'
                      : 'bg-border-strong'
            }`}
          />
          <span className="max-w-full truncate text-micro font-medium text-text-secondary leading-4">
            {shortLabel}
          </span>
        </div>

        <button
          type="button"
          aria-label="语音通话"
          title="语音通话"
          onClick={(event) => {
            event.stopPropagation();
            clearPendingClick();
            onStartCall();
          }}
          className={`btn-tactile w-8 h-8 rounded-sm bg-surface hairline border-border-input flex items-center justify-center text-text-secondary hover:text-text-primary hover:bg-hover ${FOCUS_RING}`}
        >
          <MicrophoneIcon size={14} />
        </button>
      </div>
    );
  }

  return (
      <div
        role="button"
        tabIndex={0}
        data-edge={edge}
        aria-label={`${name} 灵动岛：${dragOver ? '松手添加文件附件' : statusLine}`}
        title={draggable ? '拖拽可吸附屏幕四边，双击居中' : undefined}
        onMouseDown={handleMouseDown}
        onClick={handleClick}
        onDoubleClick={handleDoubleClick}
        onKeyDown={(event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            onExpandChat();
          }
        }}
        className={`island-peek-in w-[232px] h-[48px] pl-2 pr-2 rounded-[16px] bg-island-surface hairline ${borderClass} shadow-island flex items-center gap-2.5 select-none transition-colors duration-100 ${FOCUS_RING}`}
      >
      <LivingPortrait
        visuals={visuals}
        name={name}
        size="sm"
        mood={dragOver ? 'attention' : mood}
        showStatusDot
        wakeListening={wakeListening}
        audioReactive={audioReactive}
        active={active}
      />

      <div className="min-w-0 flex-1 flex flex-col justify-center">
        <div className="truncate text-row font-medium text-text-primary leading-[18px]">
          {dragOver ? '松手添加附件' : name}
        </div>
        <div className="truncate text-micro text-text-secondary leading-[14px]">
          {dragOver ? '暂存到当前会话' : statusLine}
        </div>
      </div>

      <button
        type="button"
        aria-label="语音通话"
        title="语音通话"
        onClick={(event) => {
          event.stopPropagation();
          clearPendingClick();
          onStartCall();
        }}
        className={`btn-tactile w-7 h-7 rounded-sm shrink-0 bg-surface hairline border-border-input flex items-center justify-center text-text-secondary hover:text-text-primary hover:bg-hover ${FOCUS_RING}`}
      >
        <MicrophoneIcon size={13} />
      </button>
    </div>
  );
};
