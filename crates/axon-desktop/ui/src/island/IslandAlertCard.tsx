import React from 'react';
import { CloseIcon } from '@axon/ui-core/icons';
import {
  LivingPortrait,
  type LivingPortraitMood,
} from '@axon/ui-core/components/persona/LivingPortrait';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import type {
  IslandEdge,
  IslandNotificationPayload,
  IslandNotificationTone,
} from '@axon/ui-core/types';

/*
 * 独立灵动岛接收系统消息时的紧凑横幅卡（宽 316px，不抢占系统键盘焦点）。
 *
 * - 严格只动 transform 与 opacity：含停靠边方向弹簧弹入、外圈单次语义脉冲环、
 *   肖像轻点头、文案错峰淡入与底部 scaleX 收口细线（悬停暂停）；
 * - 点击卡片直达对应会话或设置分区，点击右侧关闭键即刻收回为折叠胶囊。
 */

const FOCUS_RING = 'focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus';

export interface IslandAlertCardProps {
  visuals: PersonaVisualBundle;
  name: string;
  edge: IslandEdge;
  active: boolean;
  notice: IslandNotificationPayload;
  exiting: boolean;
  cardRef: React.RefObject<HTMLDivElement | null>;
  onOpen: (notice: IslandNotificationPayload) => void;
  onDismiss: () => void;
}

function toneDotClass(tone: IslandNotificationTone): string {
  if (tone === 'danger') return 'bg-danger';
  if (tone === 'warning') return 'bg-gold';
  if (tone === 'info') return 'bg-focus';
  return 'bg-ok';
}

function tonePulseBorderClass(tone: IslandNotificationTone): string {
  if (tone === 'danger') return 'border-danger/60';
  if (tone === 'warning') return 'border-gold/65';
  if (tone === 'info') return 'border-focus/60';
  return 'border-ok/60';
}

function toneProgressClass(tone: IslandNotificationTone): string {
  if (tone === 'danger') return 'bg-danger/45';
  if (tone === 'warning') return 'bg-gold/50';
  if (tone === 'info') return 'bg-focus/45';
  return 'bg-ok/45';
}

function toneBadgeLabel(notice: IslandNotificationPayload): string {
  if (notice.kind === 'question') return '待确认';
  if (notice.kind === 'update') return '新版本';
  if (notice.kind === 'test') return '预览';
  if (notice.tone === 'danger') return '失败';
  if (notice.tone === 'warning') return '已中断';
  if (notice.tone === 'info') return '提示';
  return '已完成';
}

function toneBadgeTextClass(tone: IslandNotificationTone): string {
  if (tone === 'danger') return 'text-danger';
  if (tone === 'warning') return 'text-gold-ink';
  if (tone === 'info') return 'text-text-link';
  return 'text-ok-ink';
}

function deriveAlertMood(tone: IslandNotificationTone): LivingPortraitMood {
  if (tone === 'danger' || tone === 'warning') return 'attention';
  return 'idle';
}

export const IslandAlertCard: React.FC<IslandAlertCardProps> = ({
  visuals,
  name,
  edge,
  active,
  notice,
  exiting,
  cardRef,
  onOpen,
  onDismiss,
}) => {
  const interactiveLabel = `${notice.title}：${notice.body}`;
  const motionClass = exiting ? 'island-notice-out' : 'island-notice-in';

  return (
    <div key={notice.seq} className="relative w-[316px]">
      {/* 外圈单次语义脉冲环：严格位于 18px 阴影安全边距内，不发生窗口裁切 */}
      {!exiting && (
        <span
          aria-hidden="true"
          className={`island-notice-pulse pointer-events-none absolute inset-0 rounded-[18px] border ${tonePulseBorderClass(notice.tone)}`}
        />
      )}

      <div
        ref={cardRef}
        role="button"
        tabIndex={0}
        data-edge={edge}
        data-island-alert-seq={notice.seq}
        aria-label={interactiveLabel}
        onClick={(event) => {
          if ((event.target as HTMLElement | null)?.closest('button') !== null) return;
          onOpen(notice);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Escape') {
            event.preventDefault();
            onDismiss();
            return;
          }
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            onOpen(notice);
          }
        }}
        className={`island-alert-card ${motionClass} relative w-[316px] min-h-[68px] px-3 py-2.5 rounded-[18px] bg-island-surface hairline border-island-border hover:border-border-strong shadow-island overflow-clip flex items-start gap-2.5 select-none transition-colors duration-100 ${FOCUS_RING}`}
      >
        <div className="island-notice-avatar shrink-0 pt-0.5">
          <LivingPortrait
            visuals={visuals}
            name={name}
            size="md"
            mood={deriveAlertMood(notice.tone)}
            showStatusDot
            audioReactive={false}
            active={active}
          />
        </div>

        <div className="island-notice-copy min-w-0 flex-1 space-y-0.5">
          <div className="flex items-center gap-1.5 min-w-0">
            <span
              aria-hidden="true"
              className={`w-1.5 h-1.5 rounded-full shrink-0 ${toneDotClass(notice.tone)}`}
            />
            <span className="truncate text-row font-medium text-text-primary leading-[18px]">
              {notice.title}
            </span>
            <span
              className={`shrink-0 text-micro font-medium leading-4 ${toneBadgeTextClass(notice.tone)}`}
            >
              {toneBadgeLabel(notice)}
            </span>
          </div>

          <p className="line-clamp-2 text-meta text-text-secondary leading-[17px] break-words">
            {notice.body}
          </p>
        </div>

        <button
          type="button"
          aria-label="关闭灵动岛消息"
          title="关闭"
          onClick={(event) => {
            event.stopPropagation();
            onDismiss();
          }}
          className={`btn-tactile w-6 h-6 -mr-1 -mt-0.5 rounded-sm shrink-0 flex items-center justify-center text-text-tertiary hover:text-text-primary hover:bg-hover ${FOCUS_RING}`}
        >
          <CloseIcon size={12} />
        </button>

        {/* 底部纯 transform 计时细线：悬停自动暂停，提醒距离自动收回的节奏 */}
        {!exiting && (
          <span
            aria-hidden="true"
            className={`island-notice-timer pointer-events-none absolute inset-x-0 bottom-0 h-[2px] ${toneProgressClass(notice.tone)}`}
          />
        )}
      </div>
    </div>
  );
};
