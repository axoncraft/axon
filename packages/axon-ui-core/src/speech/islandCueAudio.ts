import type { IslandNotificationSound, IslandNotificationTone } from '../islandTypes';

/*
 * 独立灵动岛消息本地提示音合成器（纯 Web Audio API，零外部音频依赖、零待机 CPU）。
 *
 * - 内置 4 套桌面原生质感音色（轻叩双响 / 清脆双音 / 水滴气泡 / 柔铃提醒）及静音档；
 * - 「轻叩双响」以短促带通滤波气声瞬态叠加暖色双音共振，还原经典即时通讯轻叩/清嗓手感；
 * - 按消息语义色调微调音高走向（成功明快、待确认轻扬提示、失败柔和回落），连发经 600ms 节流防重叠；
 * - 首次用户手势自动预解锁 AudioContext；若独立窗口尚处于挂起态则返回 `suspended` 交由主窗兜底播放。
 */

export interface IslandSoundOption {
  value: IslandNotificationSound;
  label: string;
  description: string;
}

export const ISLAND_SOUND_OPTIONS: readonly IslandSoundOption[] = [
  { value: 'bubble', label: '水滴气泡', description: '轻快上扬水滴气泡音（默认）' },
  { value: 'knock', label: '轻叩双响', description: '类经典即时通讯轻叩提示' },
  { value: 'chime', label: '清脆双音', description: '现代桌面清亮上升五度双音' },
  { value: 'bell', label: '柔铃提醒', description: '温和清脆玻璃铃声' },
  { value: 'off', label: '静音', description: '仅展示灵动岛接收微动画' },
];

export interface IslandCuePlayResult {
  played: boolean;
  reason: 'ok' | 'muted' | 'throttled' | 'unsupported' | 'suspended' | 'error';
}

const BURST_COOLDOWN_MS = 600;
const RESUME_TIMEOUT_MS = 90;

let sharedContext: AudioContext | null = null;
let sharedNoiseBuffer: AudioBuffer | null = null;
let lastPlayedAtMs = 0;

/** 把外部提示音标识归一化为合法枚举，未知值安全回落为 `bubble`。 */
export function normalizeIslandSound(raw: unknown): IslandNotificationSound {
  if (raw === 'chime' || raw === 'bubble' || raw === 'bell' || raw === 'off' || raw === 'knock') {
    return raw;
  }
  return 'bubble';
}

/** 仅用于单测重置内部共享状态。 */
export function resetIslandCueAudioForTest(): void {
  sharedContext = null;
  sharedNoiseBuffer = null;
  lastPlayedAtMs = 0;
}

function resolveAudioContextCtor(): (new () => AudioContext) | null {
  const g = globalThis as unknown as {
    AudioContext?: new () => AudioContext;
    webkitAudioContext?: new () => AudioContext;
  };
  return g.AudioContext ?? g.webkitAudioContext ?? null;
}

function ensureAudioContext(): AudioContext | null {
  if (sharedContext !== null && sharedContext.state !== 'closed') {
    return sharedContext;
  }
  const Ctor = resolveAudioContextCtor();
  if (Ctor === null) return null;
  try {
    sharedContext = new Ctor();
    sharedNoiseBuffer = null;
    return sharedContext;
  } catch {
    return null;
  }
}

/** 在用户首次点击或按键时预解锁音频上下文，避免无手势窗口首次收消息被挂起。 */
export function installIslandCueUnlock(): () => void {
  if (typeof window === 'undefined') return () => undefined;
  let unlocked = false;
  const unlock = (): void => {
    if (unlocked) return;
    const ctx = ensureAudioContext();
    if (ctx === null) return;
    if (ctx.state === 'running') {
      unlocked = true;
      cleanup();
      return;
    }
    if (typeof ctx.resume === 'function') {
      void ctx
        .resume()
        .then(() => {
          if (ctx.state === 'running') {
            unlocked = true;
            cleanup();
          }
        })
        .catch(() => undefined);
    }
  };
  const cleanup = (): void => {
    window.removeEventListener('pointerdown', unlock, true);
    window.removeEventListener('keydown', unlock, true);
  };
  window.addEventListener('pointerdown', unlock, { capture: true, passive: true });
  window.addEventListener('keydown', unlock, { capture: true, passive: true });
  return cleanup;
}

async function ensureRunning(ctx: AudioContext): Promise<boolean> {
  if (ctx.state === 'running') return true;
  if (typeof ctx.resume !== 'function') return false;
  try {
    await Promise.race([
      ctx.resume(),
      new Promise<void>((resolve) => {
        globalThis.setTimeout(resolve, RESUME_TIMEOUT_MS);
      }),
    ]);
  } catch {
    return false;
  }
  return (ctx.state as AudioContextState) === 'running';
}

function getNoiseBuffer(ctx: AudioContext): AudioBuffer | null {
  if (typeof ctx.createBuffer !== 'function') return null;
  if (sharedNoiseBuffer !== null && sharedNoiseBuffer.sampleRate === ctx.sampleRate) {
    return sharedNoiseBuffer;
  }
  const length = Math.max(256, Math.floor(ctx.sampleRate * 0.08));
  const buffer = ctx.createBuffer(1, length, ctx.sampleRate);
  const channel = buffer.getChannelData(0);
  // 确定性轻柔噪声源：零外部文件，经带通滤波后形成自然木质/气声瞬态。
  let seed = 0x5f3759df;
  for (let i = 0; i < length; i += 1) {
    seed = (seed * 1664525 + 1013904223) >>> 0;
    const white = (seed / 0xffffffff) * 2 - 1;
    const env = Math.exp(-i / (length * 0.32));
    channel[i] = white * env;
  }
  sharedNoiseBuffer = buffer;
  return buffer;
}

function scheduleToneBurst(
  ctx: AudioContext,
  destination: AudioNode,
  startAt: number,
  options: {
    type: OscillatorType;
    startHz: number;
    endHz?: number;
    glideSec?: number;
    attackSec: number;
    decaySec: number;
    peakGain: number;
  },
): void {
  const osc = ctx.createOscillator();
  const gain = ctx.createGain();
  osc.type = options.type;
  osc.frequency.setValueAtTime(options.startHz, startAt);
  if (options.endHz !== undefined && options.glideSec !== undefined && options.glideSec > 0) {
    osc.frequency.exponentialRampToValueAtTime(
      Math.max(40, options.endHz),
      startAt + options.glideSec,
    );
  }

  gain.gain.setValueAtTime(0.0001, startAt);
  gain.gain.linearRampToValueAtTime(options.peakGain, startAt + options.attackSec);
  gain.gain.exponentialRampToValueAtTime(0.0001, startAt + options.attackSec + options.decaySec);

  osc.connect(gain);
  gain.connect(destination);
  osc.start(startAt);
  osc.stop(startAt + options.attackSec + options.decaySec + 0.02);
  osc.onended = () => {
    try {
      osc.disconnect();
      gain.disconnect();
    } catch {
      // 忽略已断开节点。
    }
  };
}

function scheduleFilteredKnock(
  ctx: AudioContext,
  destination: AudioNode,
  startAt: number,
  bodyStartHz: number,
  bodyEndHz: number,
  transientHz: number,
  level: number,
): void {
  scheduleToneBurst(ctx, destination, startAt, {
    type: 'triangle',
    startHz: bodyStartHz,
    endHz: bodyEndHz,
    glideSec: 0.044,
    attackSec: 0.003,
    decaySec: 0.068,
    peakGain: 0.22 * level,
  });

  const noise = getNoiseBuffer(ctx);
  if (
    noise === null ||
    typeof ctx.createBufferSource !== 'function' ||
    typeof ctx.createBiquadFilter !== 'function'
  ) {
    return;
  }
  const source = ctx.createBufferSource();
  source.buffer = noise;
  const filter = ctx.createBiquadFilter();
  filter.type = 'bandpass';
  filter.frequency.setValueAtTime(transientHz, startAt);
  filter.Q.setValueAtTime(2.6, startAt);
  const gain = ctx.createGain();
  gain.gain.setValueAtTime(0.0001, startAt);
  gain.gain.linearRampToValueAtTime(0.14 * level, startAt + 0.003);
  gain.gain.exponentialRampToValueAtTime(0.0001, startAt + 0.042);

  source.connect(filter);
  filter.connect(gain);
  gain.connect(destination);
  source.start(startAt);
  source.stop(startAt + 0.055);
  source.onended = () => {
    try {
      source.disconnect();
      filter.disconnect();
      gain.disconnect();
    } catch {
      // 忽略已断开节点。
    }
  };
}

function renderSound(
  ctx: AudioContext,
  sound: Exclude<IslandNotificationSound, 'off'>,
  tone: IslandNotificationTone,
): void {
  const now = ctx.currentTime + 0.01;
  const master = ctx.createGain();
  master.gain.setValueAtTime(0.92, now);

  let output: AudioNode = master;
  if (typeof ctx.createBiquadFilter === 'function') {
    const lowpass = ctx.createBiquadFilter();
    lowpass.type = 'lowpass';
    lowpass.frequency.setValueAtTime(4200, now);
    master.connect(lowpass);
    lowpass.connect(ctx.destination);
    output = master;
  } else {
    master.connect(ctx.destination);
  }

  const pitchScale = tone === 'danger' ? 0.86 : tone === 'warning' ? 0.94 : 1.0;

  if (sound === 'knock') {
    // 轻叩双响：首拍低润、次拍微扬，贴近经典即时通讯轻叩/轻咳提示质感。
    scheduleFilteredKnock(ctx, output, now, 480 * pitchScale, 235 * pitchScale, 1020 * pitchScale, 0.88);
    scheduleFilteredKnock(
      ctx,
      output,
      now + 0.112,
      635 * pitchScale,
      305 * pitchScale,
      1360 * pitchScale,
      1.0,
    );
    return;
  }

  if (sound === 'chime') {
    const firstHz = tone === 'danger' ? 698.46 : 783.99 * pitchScale;
    const secondHz = tone === 'danger' ? 523.25 : 1174.66 * pitchScale;
    scheduleToneBurst(ctx, output, now, {
      type: 'sine',
      startHz: firstHz,
      attackSec: 0.004,
      decaySec: 0.18,
      peakGain: 0.17,
    });
    scheduleToneBurst(ctx, output, now, {
      type: 'sine',
      startHz: firstHz * 2,
      attackSec: 0.004,
      decaySec: 0.11,
      peakGain: 0.035,
    });
    scheduleToneBurst(ctx, output, now + 0.09, {
      type: 'sine',
      startHz: secondHz,
      attackSec: 0.004,
      decaySec: 0.27,
      peakGain: 0.18,
    });
    scheduleToneBurst(ctx, output, now + 0.09, {
      type: 'sine',
      startHz: secondHz * 2,
      attackSec: 0.004,
      decaySec: 0.14,
      peakGain: 0.03,
    });
    return;
  }

  if (sound === 'bubble') {
    // 水滴气泡：主液滴清亮上扬 + 极轻次级晶莹泛音，贴近桌面即时通讯水滴提示。
    scheduleToneBurst(ctx, output, now, {
      type: 'sine',
      startHz: 510 * pitchScale,
      endHz: 1220 * pitchScale,
      glideSec: 0.056,
      attackSec: 0.004,
      decaySec: 0.12,
      peakGain: 0.21,
    });
    scheduleToneBurst(ctx, output, now + 0.068, {
      type: 'sine',
      startHz: 940 * pitchScale,
      endHz: 1560 * pitchScale,
      glideSec: 0.044,
      attackSec: 0.004,
      decaySec: 0.11,
      peakGain: tone === 'warning' || tone === 'danger' ? 0.16 : 0.11,
    });
    return;
  }

  // `bell`：柔和玻璃桌面铃。
  const baseHz = 1046.5 * pitchScale;
  scheduleToneBurst(ctx, output, now, {
    type: 'sine',
    startHz: baseHz,
    attackSec: 0.003,
    decaySec: 0.34,
    peakGain: 0.17,
  });
  scheduleToneBurst(ctx, output, now, {
    type: 'sine',
    startHz: baseHz * 2,
    attackSec: 0.003,
    decaySec: 0.18,
    peakGain: 0.04,
  });
  scheduleToneBurst(ctx, output, now, {
    type: 'sine',
    startHz: baseHz * 2.98,
    attackSec: 0.003,
    decaySec: 0.1,
    peakGain: 0.016,
  });
}

/** 播放灵动岛消息提示音；若音频上下文挂起返回 `suspended` 供主窗兜底。 */
export async function playIslandCue(
  rawSound: IslandNotificationSound | undefined,
  tone: IslandNotificationTone = 'ok',
  options?: { bypassThrottle?: boolean; nowMs?: number },
): Promise<IslandCuePlayResult> {
  const sound = normalizeIslandSound(rawSound);
  if (sound === 'off') {
    return { played: false, reason: 'muted' };
  }
  const nowMs = options?.nowMs ?? Date.now();
  if (options?.bypassThrottle !== true && nowMs - lastPlayedAtMs < BURST_COOLDOWN_MS) {
    return { played: false, reason: 'throttled' };
  }
  const ctx = ensureAudioContext();
  if (ctx === null) {
    return { played: false, reason: 'unsupported' };
  }
  const running = await ensureRunning(ctx);
  if (!running) {
    return { played: false, reason: 'suspended' };
  }
  try {
    renderSound(ctx, sound, tone);
    lastPlayedAtMs = nowMs;
    return { played: true, reason: 'ok' };
  } catch {
    return { played: false, reason: 'error' };
  }
}
