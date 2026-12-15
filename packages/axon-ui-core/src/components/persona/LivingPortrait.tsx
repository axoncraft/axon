import React from 'react';
import { MicrophoneIcon } from '../../icons';
import { subscribeLevel } from '../../speech/levelBus';
import { personaMonogram, type PersonaVisualBundle } from '../../personaAssets';

/*
 * 共享 L2 活态头像基元（LivingPortrait）。
 *
 * 单一实现覆盖首屏迎候台、输入坞声学舞台、侧栏伴侣入口、人设页与独立系统级桌面灵动岛：
 * - 默认即为 L2（非对称自然眨眼 + levelBus 实时口型），不对外暴露档位开关；
 * - 声学光晕环直接经 DOM ref 驱动 transform / opacity，通话期间零 React 重渲染；
 * - 仅有单张底图时自动无感降级为 L1（声学脉冲环 + 轻呼吸微动）；
 * - 没有任何图片时自动无感降级为同心双层首字徽章；
 * - 动画严格只作用于 transform 与 opacity，减弱动效（prefers-reduced-motion）下静默定格。
 */

/** 头像尺寸档位（逻辑像素）。 */
export type LivingPortraitSize = 'xs' | 'sm' | 'md' | 'lg' | 'xl';

/** 头像表达的语义相位，用来联动脉冲环、状态点与嘴型激活。 */
export type LivingPortraitMood =
  | 'idle'
  | 'listening'
  | 'thinking'
  | 'speaking'
  | 'attention'
  | 'offline';

export interface LivingPortraitProps {
  /** 动态加载的视觉图层包。 */
  visuals: PersonaVisualBundle;
  /** 人格名称（用于无障碍标签与无图首字降级）。 */
  name: string;
  /** 尺寸档位：`xs`=22px, `sm`=32px, `md`=44px, `lg`=68px, `xl`=88px。 */
  size?: LivingPortraitSize;
  /** 当前表达相位。 */
  mood?: LivingPortraitMood;
  /** 是否在右下角绘制精密状态指示点。 */
  showStatusDot?: boolean;
  /** 是否处于语音唤醒监听态；开启时在头像右下角呈现微型麦克风蓝标，替代冗长状态文案。 */
  wakeListening?: boolean;
  /** 是否启用声学脉冲环（通常在聆听/说话相位开启）。 */
  audioReactive?: boolean;
  /** 是否处于可见活跃态；隐藏（如首屏退场或灵动岛隐身）时暂停眨眼与呼吸动效，待机 0 CPU。 */
  active?: boolean;
  /** 附加外框类名（仅布局定位用）。 */
  className?: string;
}

const SIZE_PX: Record<LivingPortraitSize, number> = {
  xs: 22,
  sm: 32,
  md: 44,
  lg: 68,
  xl: 88,
};

const MONOGRAM_TEXT: Record<LivingPortraitSize, string> = {
  xs: 'text-2xs',
  sm: 'text-meta',
  md: 'text-body',
  lg: 'text-heading-2',
  xl: 'text-display',
};

const STATUS_DOT_TONE: Record<LivingPortraitMood, string> = {
  idle: 'bg-ok',
  listening: 'bg-focus',
  thinking: 'bg-text-tertiary',
  speaking: 'bg-ok',
  attention: 'bg-gold',
  offline: 'bg-state-idle',
};

/** 嘴型三档滞回阈值（避开高频抖动）。 */
const MOUTH_MID_ENTER = 0.14;
const MOUTH_MID_EXIT = 0.08;
const MOUTH_OPEN_ENTER = 0.42;
const MOUTH_OPEN_EXIT = 0.30;
/** 嘴型状态切换的最小保持时长（毫秒）。 */
const MOUTH_HOLD_MS = 45;

type BlinkFrame = 'open' | 'half' | 'closed';
type MouthFrame = 'closed' | 'mid' | 'open';

/** 系统减弱动效实时订阅（与 VoiceWave 同一口径）。 */
function usePrefersReducedMotion(): boolean {
  const query = '(prefers-reduced-motion: reduce)';
  const subscribe = React.useCallback((onChange: () => void) => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
      return () => undefined;
    }
    const media = window.matchMedia(query);
    media.addEventListener('change', onChange);
    return () => media.removeEventListener('change', onChange);
  }, []);
  const read = React.useCallback(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false;
    return window.matchMedia(query).matches;
  }, []);
  return React.useSyncExternalStore(subscribe, read, () => false);
}

/** 文档可见性订阅：窗口收进托盘、最小化或锁屏时挂起全部非必要微动效与定时器。 */
function useDocumentVisible(): boolean {
  const subscribe = React.useCallback((onChange: () => void) => {
    if (typeof document === 'undefined') return () => undefined;
    document.addEventListener('visibilitychange', onChange);
    return () => document.removeEventListener('visibilitychange', onChange);
  }, []);
  const read = React.useCallback(
    () => (typeof document === 'undefined' ? true : !document.hidden),
    [],
  );
  return React.useSyncExternalStore(subscribe, read, () => true);
}

/** 计算带滞回的下一嘴型档位（纯函数，便于单测）。 */
export function nextMouthFrame(current: MouthFrame, level: number): MouthFrame {
  if (!Number.isFinite(level) || level <= 0) return 'closed';
  if (current === 'open') {
    if (level < MOUTH_MID_EXIT) return 'closed';
    if (level < MOUTH_OPEN_EXIT) return 'mid';
    return 'open';
  }
  if (current === 'mid') {
    if (level >= MOUTH_OPEN_ENTER) return 'open';
    if (level < MOUTH_MID_EXIT) return 'closed';
    return 'mid';
  }
  if (level >= MOUTH_OPEN_ENTER) return 'open';
  if (level >= MOUTH_MID_ENTER) return 'mid';
  return 'closed';
}

export const LivingPortrait: React.FC<LivingPortraitProps> = ({
  visuals,
  name,
  size = 'md',
  mood = 'idle',
  showStatusDot = false,
  wakeListening = false,
  audioReactive = false,
  active = true,
  className = '',
}) => {
  const px = SIZE_PX[size];
  const reducedMotion = usePrefersReducedMotion();
  const docVisible = useDocumentVisible();
  const haloRef = React.useRef<HTMLSpanElement>(null);
  const eyeHalfRef = React.useRef<HTMLImageElement>(null);
  const eyeClosedRef = React.useRef<HTMLImageElement>(null);
  const mouthMidRef = React.useRef<HTMLImageElement>(null);
  const mouthOpenRef = React.useRef<HTMLImageElement>(null);

  const liveVisible = active && docVisible;
  const hasBase = visuals.baseUrl !== null;
  // 极小 22px 图标档位（侧栏/抽屉顶栏）不启动眨眼定时器，肉眼难辨且节省待机唤醒。
  const canBlink = px >= 32 && hasBase && (visuals.eyeClosedUrl !== null || visuals.eyeHalfUrl !== null);
  const canLipSync = hasBase && (visuals.mouthMidUrl !== null || visuals.mouthOpenUrl !== null);
  const voiceActive = liveVisible && (audioReactive || mood === 'speaking' || mood === 'listening');
  // 静息态零持续 GPU 合成动画：仅在 L1（缺口型差分图层）且处于活跃语音/思考相位时启用轻呼吸。
  const l1ActiveBreathe =
    liveVisible &&
    !reducedMotion &&
    px >= 32 &&
    !canLipSync &&
    (mood === 'speaking' || mood === 'listening' || mood === 'thinking');

  /* L2 非对称自然眨眼调度器：单一顺序定时器零泄漏，直写 ref 零 React 重渲染。 */
  React.useEffect(() => {
    const applyBlink = (frame: BlinkFrame): void => {
      if (eyeHalfRef.current !== null) {
        eyeHalfRef.current.style.opacity = frame === 'half' ? '1' : '0';
      }
      if (eyeClosedRef.current !== null) {
        eyeClosedRef.current.style.opacity = frame === 'closed' ? '1' : '0';
      }
    };

    applyBlink('open');
    if (!canBlink || reducedMotion || !liveVisible || mood === 'offline') {
      return;
    }

    let disposed = false;
    let activeTimer: number | null = null;
    const schedule = (fn: () => void, ms: number): void => {
      if (activeTimer !== null) window.clearTimeout(activeTimer);
      activeTimer = window.setTimeout(() => {
        activeTimer = null;
        if (!disposed) fn();
      }, ms);
    };

    const runBlinkOnce = (onDone: () => void): void => {
      applyBlink(visuals.eyeHalfUrl !== null ? 'half' : 'closed');
      schedule(() => {
        applyBlink('closed');
        schedule(() => {
          applyBlink(visuals.eyeHalfUrl !== null ? 'half' : 'open');
          schedule(() => {
            applyBlink('open');
            onDone();
          }, 42);
        }, 72);
      }, 36);
    };

    const scheduleNext = (): void => {
      // 静息态拉长至 3.4s~7.0s 舒缓节奏，活跃会话/通话态保持 2.6s~5.4s 自然灵动。
      const idleCalm = mood === 'idle';
      const delay = idleCalm
        ? 3400 + Math.floor(Math.random() * 3600)
        : 2600 + Math.floor(Math.random() * 2800);
      schedule(() => {
        const doubleBlink = Math.random() < 0.18;
        runBlinkOnce(() => {
          if (doubleBlink) {
            schedule(() => runBlinkOnce(scheduleNext), 120);
          } else {
            scheduleNext();
          }
        });
      }, delay);
    };

    scheduleNext();
    return () => {
      disposed = true;
      if (activeTimer !== null) window.clearTimeout(activeTimer);
      applyBlink('open');
    };
  }, [canBlink, liveVisible, mood, reducedMotion, visuals.eyeClosedUrl, visuals.eyeHalfUrl]);

  /* 电平总线订阅：光晕环与口型差分图层均直写 DOM ref，通话期间零 React 重渲染。 */
  React.useEffect(() => {
    const applyHalo = (nextLevel: number): void => {
      const node = haloRef.current;
      if (node === null) return;
      if (!voiceActive || reducedMotion) {
        node.style.transform = 'scale(1)';
        node.style.opacity = voiceActive ? '0.28' : '0';
        return;
      }
      const scale = 1 + Math.min(0.22, nextLevel * 0.24);
      const opacity = Math.min(0.65, 0.14 + nextLevel * 0.52);
      node.style.transform = `scale(${scale.toFixed(3)})`;
      node.style.opacity = opacity.toFixed(3);
    };

    const applyMouth = (frame: MouthFrame): void => {
      if (mouthMidRef.current !== null) {
        mouthMidRef.current.style.opacity = frame === 'mid' ? '1' : '0';
      }
      if (mouthOpenRef.current !== null) {
        mouthOpenRef.current.style.opacity = frame === 'open' ? '1' : '0';
      }
    };

    applyHalo(0);
    applyMouth('closed');
    if (!voiceActive) {
      return;
    }

    let currentMouth: MouthFrame = 'closed';
    let lastSwitchAt = 0;
    const unsubscribe = subscribeLevel((nextLevel) => {
      applyHalo(nextLevel);
      if (!canLipSync || mood !== 'speaking' || reducedMotion) {
        if (currentMouth !== 'closed') {
          currentMouth = 'closed';
          applyMouth('closed');
        }
        return;
      }
      const now = Date.now();
      const candidate = nextMouthFrame(currentMouth, nextLevel);
      if (candidate !== currentMouth && now - lastSwitchAt >= MOUTH_HOLD_MS) {
        currentMouth = candidate;
        lastSwitchAt = now;
        applyMouth(candidate);
      }
    });
    return () => {
      unsubscribe();
      applyHalo(0);
      applyMouth('closed');
    };
  }, [voiceActive, canLipSync, mood, reducedMotion, visuals.mouthMidUrl, visuals.mouthOpenUrl]);

  const ringBorderClass =
    mood === 'speaking'
      ? 'border-ok'
      : mood === 'listening'
        ? 'border-focus'
        : mood === 'attention'
          ? 'border-gold'
          : 'border-border-strong';

  const dotSize = px >= 60 ? 'w-3 h-3 border-2' : px >= 40 ? 'w-2.5 h-2.5 border-2' : 'w-2 h-2 border';
  const showWakeBadge =
    showStatusDot &&
    wakeListening &&
    mood !== 'offline' &&
    mood !== 'speaking' &&
    mood !== 'listening';
  const wakeBadgeBox =
    px >= 60
      ? 'w-4 h-4 border-2'
      : px >= 40
        ? 'w-3.5 h-3.5 border-[1.5px]'
        : px >= 30
          ? 'w-3 h-3 border'
          : 'w-2.5 h-2.5 border';
  const wakeMicSize = px >= 60 ? 9 : px >= 40 ? 8 : px >= 30 ? 7 : 6;

  return (
    <span
      className={`relative inline-flex shrink-0 items-center justify-center select-none ${className}`}
      style={{ width: px, height: px }}
      aria-label={name.length > 0 ? `${name} 形象` : 'Axon 形象'}
    >
      {/* 声学动态光晕环：由 ref 直驱 transform / opacity，无差分图时自然承担 L1 生命感。 */}
      {voiceActive && (
        <span
          ref={haloRef}
          aria-hidden="true"
          className={`pointer-events-none absolute -inset-1 rounded-full border ${ringBorderClass}`}
          style={{
            transform: 'scale(1)',
            opacity: reducedMotion ? 0.28 : 0.14,
            transition: 'transform 90ms ease-out, opacity 90ms ease-out',
          }}
        />
      )}

      {/* 双层同心精密座舱：外发丝线 + 内棚拍柔底 */}
      <span
        className="relative flex h-full w-full items-center justify-center overflow-hidden rounded-full bg-portrait-bg hairline border-border-strong"
        style={{ boxShadow: 'inset 0 0 0 1px var(--color-portrait-ring)' }}
      >
        {hasBase ? (
          <span
            data-mood={liveVisible && !reducedMotion ? mood : 'idle'}
            className={`living-portrait-stage relative block h-full w-full ${
              l1ActiveBreathe ? 'living-portrait-motion' : ''
            }`}
          >
            <img
              src={visuals.baseUrl ?? ''}
              alt={name || 'Axon'}
              draggable={false}
              decoding="async"
              className="block h-full w-full object-cover object-top"
            />
            {visuals.eyeHalfUrl !== null && (
              <img
                ref={eyeHalfRef}
                src={visuals.eyeHalfUrl}
                alt=""
                aria-hidden="true"
                draggable={false}
                decoding="async"
                className="living-portrait-overlay pointer-events-none absolute inset-0 block h-full w-full object-cover object-top"
                style={{ opacity: 0 }}
              />
            )}
            {visuals.eyeClosedUrl !== null && (
              <img
                ref={eyeClosedRef}
                src={visuals.eyeClosedUrl}
                alt=""
                aria-hidden="true"
                draggable={false}
                decoding="async"
                className="living-portrait-overlay pointer-events-none absolute inset-0 block h-full w-full object-cover object-top"
                style={{ opacity: 0 }}
              />
            )}
            {visuals.mouthMidUrl !== null && (
              <img
                ref={mouthMidRef}
                src={visuals.mouthMidUrl}
                alt=""
                aria-hidden="true"
                draggable={false}
                decoding="async"
                className="living-portrait-overlay pointer-events-none absolute inset-0 block h-full w-full object-cover object-top"
                style={{ opacity: 0 }}
              />
            )}
            {visuals.mouthOpenUrl !== null && (
              <img
                ref={mouthOpenRef}
                src={visuals.mouthOpenUrl}
                alt=""
                aria-hidden="true"
                draggable={false}
                decoding="async"
                className="living-portrait-overlay pointer-events-none absolute inset-0 block h-full w-full object-cover object-top"
                style={{ opacity: 0 }}
              />
            )}
          </span>
        ) : (
          <span
            className={`font-semibold tracking-tight text-text-primary ${MONOGRAM_TEXT[size]}`}
          >
            {personaMonogram(name)}
          </span>
        )}
      </span>

      {/* 状态点 / 语音唤醒监听微标 */}
      {showWakeBadge ? (
        <span
          title="语音唤醒监听中"
          aria-label="语音唤醒监听中"
          className={`pointer-events-none absolute -bottom-0.5 -right-0.5 rounded-full border-canvas bg-focus text-white flex items-center justify-center ${wakeBadgeBox}`}
        >
          <MicrophoneIcon size={wakeMicSize} />
        </span>
      ) : (
        showStatusDot && (
          <span
            aria-hidden="true"
            className={`pointer-events-none absolute bottom-0 right-0 rounded-full border-canvas ${dotSize} ${STATUS_DOT_TONE[mood]}`}
          />
        )
      )}
    </span>
  );
};
