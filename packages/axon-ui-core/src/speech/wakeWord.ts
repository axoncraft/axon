import {
  encodePcm16,
  StreamingResampler,
  VOICE_FRAME_SAMPLES,
  VOICE_SAMPLE_RATE,
} from './pcm';
import { call, isNativeHost } from '../backend';
import { selectedDeviceId } from './devices';
import { levelOfSamples } from './levelBus';
import { isBlockedBySystem, readMicrophoneAccess, readVoiceRuntimeCached } from './voicePermission';
import { cancelVoiceSession, listenVoiceSession, startVoiceSession, stopVoiceSession } from './voiceSession';
import { invoke } from '@tauri-apps/api/core';

/*
 * 跨平台语音唤醒词解析、匹配与低功耗监听引擎。
 *
 * 1. 纯函数部分（parseWakeWordsText / formatWakeWordsText / matchWakeWord）供设置页、
 *    灵动岛与单测共用，保持与 Rust 侧 `island_prefs::normalize_wake_words` 同一口径；
 * 2. 原生桌面端优先使用「本地自适应 RMS 能量门控 + 380ms 预缓冲环形队列 + 网关配置 ASR
 *    (`submit: false, tts: false`)」校验：彻底规避 Windows Edge WebView2 与国内网络环境下
 *    `webkitSpeechRecognition` 静默无返回死循环，静音期零网络、零云端流量；
 * 3. 命中唤醒词后先完整收口校验连接并释放唤醒麦克风，再通知外层接通正式语音通话，
 *    彻底杜绝 `voice_busy` 与蓝牙/独占麦克风 `NotReadableError` 冲突；
 * 4. 实时回报监听中、正在识别、最近听到的转写摘要或错误原因，绝不静默失效。
 */

/** 单条唤醒词字符上限（与 Rust 侧一致）。 */
export const MAX_WAKE_WORD_CHARS = 32;
/** 唤醒词总条数上限（与 Rust 侧一致）。 */
export const MAX_WAKE_WORDS = 20;
/** 命中唤醒词后的防抖冷却时长（毫秒）。 */
const WAKE_COOLDOWN_MS = 3_200;

/** 唤醒监听实时状态快照。 */
export interface WakeListenerStatus {
  state: 'off' | 'listening' | 'paused' | 'denied' | 'unavailable';
  engine: 'speech-api' | 'vad-gateway' | 'none';
  detail: string;
}

/** 唤醒监听器配置。 */
export interface WakeWordListenerOptions {
  /** 唤醒词列表。 */
  wakeWords: readonly string[];
  /** 网关 VAD 校验时绑定的工作区与会话异步解析器。 */
  resolveTarget: () => Promise<{ workspaceId: string; replyDestination: string; sessionId: string } | null>;
  /** 命中唤醒词回调（仅在校验通道关闭且麦克风释放后触发）。 */
  onWake: (matchedWord: string) => void;
  /** 状态变化回调。 */
  onStatus: (status: WakeListenerStatus) => void;
}

/** 去除常见中英文标点与空白，用于宽松匹配口语转写。 */
const STRIP_PUNCTUATION = /[\s,.;:!?'"`~@#$%^&*()_+\-=[\]{}|\\/<>，。！？、；：“”‘’（）【】《》·…]+/g;

/** 解析多行文本为归一化后的唤醒词数组（一行一个，去空行、去重、限长）。 */
export function parseWakeWordsText(raw: string): string[] {
  const seen = new Set<string>();
  const output: string[] = [];
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (trimmed.length === 0) continue;
    const bounded = Array.from(trimmed).slice(0, MAX_WAKE_WORD_CHARS).join('');
    const key = bounded.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    output.push(bounded);
    if (output.length >= MAX_WAKE_WORDS) break;
  }
  return output;
}

/** 将唤醒词数组格式化为多行文本（一行一个）。 */
export function formatWakeWordsText(words: readonly string[]): string {
  return words.join('\n');
}

/** 归一化转写或唤醒词文本（去标点与空白、转小写）。 */
export function normalizeForWakeMatch(text: string): string {
  return text.replace(STRIP_PUNCTUATION, '').toLowerCase();
}

/** 判断一段转写文本是否命中任一唤醒词；命中返回原始唤醒词，未命中返回 null。 */
export function matchWakeWord(transcript: string, wakeWords: readonly string[]): string | null {
  const hay = normalizeForWakeMatch(transcript);
  if (hay.length === 0) return null;
  for (const word of wakeWords) {
    const needle = normalizeForWakeMatch(word);
    if (needle.length > 0 && hay.includes(needle)) {
      return word;
    }
  }
  return null;
}

/** 根据自适应环境底噪计算人声起始与维持门限（纯函数，便于单测锁定）。 */
export function computeAdaptiveVadThresholds(noiseFloor: number): {
  startLevel: number;
  holdLevel: number;
} {
  const safeFloor = Number.isFinite(noiseFloor) && noiseFloor > 0 ? noiseFloor : 0;
  const startLevel = Math.min(0.16, Math.max(VAD_BASE_START_LEVEL, safeFloor * 2.2));
  const holdLevel = Math.max(VAD_BASE_HOLD_LEVEL, startLevel * 0.65);
  return { startLevel, holdLevel };
}

interface SpeechRecognitionLike {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onresult: ((event: { resultIndex?: number; results: ArrayLike<{ 0?: { transcript?: string } }> }) => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
}

function createSpeechRecognition(): SpeechRecognitionLike | null {
  if (typeof window === 'undefined') return null;
  const host = window as unknown as {
    SpeechRecognition?: new () => SpeechRecognitionLike;
    webkitSpeechRecognition?: new () => SpeechRecognitionLike;
  };
  const Ctor = host.SpeechRecognition ?? host.webkitSpeechRecognition;
  if (typeof Ctor !== 'function') return null;
  try {
    return new Ctor();
  } catch {
    return null;
  }
}

/** 本地 RMS 语音起始基准门限（适应 40-60cm 桌面常规说话音量）。 */
const VAD_BASE_START_LEVEL = 0.065;
/** 语音维持门限（滞回防断句）。 */
const VAD_BASE_HOLD_LEVEL = 0.042;
/** 预缓冲块数（3 块 2048 采样 ≈ 384ms，完整保留首个音节不被截断）。 */
const VAD_PREROLL_CHUNKS = 3;
/** 触发识别所需的最短人声持续毫秒数。 */
const VAD_MIN_SPEECH_MS = 180;
/** 人声结束后的静音判定毫秒数。 */
const VAD_SILENCE_END_MS = 450;
/** 单段唤醒候选语音上限（毫秒）。 */
const VAD_MAX_BURST_MS = 3_200;
/** 单次校验等待云端 ASR 返回 `final` 的最长时间（毫秒）。 */
const VAD_FINAL_WAIT_MS = 3_000;
/** 连续两次网关 VAD 校验之间的最小冷却时长（毫秒）。 */
const VAD_VERIFY_COOLDOWN_MS = 1_200;
/** 句尾补发静音采样数（250ms @ 16kHz），帮助流式云端 ASR 迅速收敛定稿。 */
const TRAILING_SILENCE_SAMPLES = Math.floor(VOICE_SAMPLE_RATE * 0.25);

function clipDiagnosticText(text: string): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  const chars = Array.from(flat);
  return chars.length > 18 ? `${chars.slice(0, 18).join('')}…` : flat;
}

/** 启动一个可销毁的唤醒词监听器，返回释放函数。 */
export function startWakeWordListener(options: WakeWordListenerOptions): () => void {
  const words = options.wakeWords.filter((item) => item.trim().length > 0);
  if (words.length === 0) {
    options.onStatus({ state: 'off', engine: 'none', detail: '未配置唤醒词' });
    return () => undefined;
  }

  let disposed = false;
  let lastTriggerAt = 0;
  let activeCleanup: (() => void) | null = null;
  let statusResetTimer: number | null = null;

  const idleDetail = `语音门控监听中（可说「${words[0]}」）`;

  const clearStatusResetTimer = (): void => {
    if (statusResetTimer !== null) {
      window.clearTimeout(statusResetTimer);
      statusResetTimer = null;
    }
  };

  const reportListening = (engine: 'vad-gateway' | 'speech-api', detail: string, revertMs = 0): void => {
    if (disposed) return;
    clearStatusResetTimer();
    options.onStatus({ state: 'listening', engine, detail });
    if (revertMs > 0) {
      statusResetTimer = window.setTimeout(() => {
        statusResetTimer = null;
        if (!disposed) {
          options.onStatus({ state: 'listening', engine, detail: idleDetail });
        }
      }, revertMs);
    }
  };

  const claimWakeCooldown = (transcript: string): string | null => {
    const hit = matchWakeWord(transcript, words);
    if (hit === null) return null;
    const now = Date.now();
    if (now - lastTriggerAt < WAKE_COOLDOWN_MS) return null;
    lastTriggerAt = now;
    return hit;
  };

  const openWakeMicrophone = async (): Promise<MediaStream> => {
    const deviceId = selectedDeviceId();
    const baseAudio: MediaTrackConstraints = {
      channelCount: 1,
      sampleRate: VOICE_SAMPLE_RATE,
      echoCancellation: true,
      noiseSuppression: true,
      autoGainControl: true,
    };
    if (deviceId.length > 0) {
      try {
        return await navigator.mediaDevices.getUserMedia({
          audio: { ...baseAudio, deviceId: { exact: deviceId } },
        });
      } catch (failure) {
        if (!(failure instanceof DOMException && failure.name === 'OverconstrainedError')) {
          throw failure;
        }
      }
    }
    return navigator.mediaDevices.getUserMedia({ audio: baseAudio });
  };

  const startVadGatewayEngine = async (): Promise<void> => {
    if (disposed) return;
    if (typeof navigator === 'undefined' || navigator.mediaDevices === undefined) {
      options.onStatus({ state: 'unavailable', engine: 'none', detail: '当前环境不支持麦克风采集' });
      return;
    }

    let media: MediaStream | null = null;
    let ctx: AudioContext | null = null;
    let source: MediaStreamAudioSourceNode | null = null;
    let processor: ScriptProcessorNode | null = null;
    let silentGain: GainNode | null = null;
    let checkingBurst = false;
    let lastVerifyFinishedAt = 0;
    let speechStartedAt = 0;
    let lastVoiceAt = 0;
    let noiseFloor = 0.015;
    let prerollChunks: Float32Array[] = [];
    let burstSamples: Float32Array[] = [];

    const releaseMicResources = (): void => {
      if (processor !== null) {
        processor.onaudioprocess = null;
        try {
          processor.disconnect();
        } catch {
          // 忽略已断开节点。
        }
        processor = null;
      }
      if (silentGain !== null) {
        try {
          silentGain.disconnect();
        } catch {
          // 忽略。
        }
        silentGain = null;
      }
      if (source !== null) {
        try {
          source.disconnect();
        } catch {
          // 忽略。
        }
        source = null;
      }
      if (ctx !== null) {
        void ctx.close().catch(() => undefined);
        ctx = null;
      }
      if (media !== null) {
        media.getTracks().forEach((track) => track.stop());
        media = null;
      }
    };

    const verifyBurst = async (chunks: Float32Array[]): Promise<void> => {
      if (disposed || checkingBurst || !isNativeHost()) return;
      if (Date.now() - lastVerifyFinishedAt < VAD_VERIFY_COOLDOWN_MS) return;
      checkingBurst = true;
      let matchedWord: string | null = null;
      let lastTranscript = '';
      let verifyError: string | null = null;
      let unlisten: (() => void) | null = null;
      let sessionOpened = false;
      try {
        // 绝不抢占主窗口正在进行的正式语音通话。
        const activeOwner = await call<string | null>('voice_active_owner').catch(() => null);
        if (disposed || activeOwner === 'main') return;
        const target = await options.resolveTarget();
        if (disposed) return;
        if (target === null) {
          reportListening('vad-gateway', '请先在主窗口创建一条会话后再使用语音唤醒', 4_500);
          return;
        }
        let totalLen = 0;
        for (const chunk of chunks) totalLen += chunk.length;
        if (totalLen < VOICE_FRAME_SAMPLES) return;
        const merged = new Float32Array(totalLen + TRAILING_SILENCE_SAMPLES);
        let offset = 0;
        for (const chunk of chunks) {
          merged.set(chunk, offset);
          offset += chunk.length;
        }

        reportListening('vad-gateway', '检测到人声，正在识别唤醒词…');

        let resolveDone: (() => void) | null = null;
        const settledPromise = new Promise<void>((resolve) => {
          resolveDone = resolve;
        });

        unlisten = await listenVoiceSession((frame) => {
          if (disposed) {
            resolveDone?.();
            return;
          }
          if ((frame.type === 'partial' || frame.type === 'final') && typeof frame.text === 'string') {
            const cleaned = frame.text.trim();
            if (cleaned.length > 0) lastTranscript = cleaned;
            if (matchedWord === null && cleaned.length > 0) {
              matchedWord = claimWakeCooldown(cleaned);
              if (matchedWord !== null) {
                resolveDone?.();
                return;
              }
            }
          }
          if (frame.type === 'error' && typeof frame.message === 'string' && frame.message.trim().length > 0) {
            verifyError = frame.message.trim();
            resolveDone?.();
            return;
          }
          if (frame.type === 'final' || frame.type === 'closed') {
            resolveDone?.();
          }
        });

        await startVoiceSession(target.workspaceId, target.replyDestination, target.sessionId, {
          tts: false,
          submit: false,
        });
        sessionOpened = true;

        for (
          let pos = 0;
          pos + VOICE_FRAME_SAMPLES <= merged.length && !disposed && matchedWord === null;
          pos += VOICE_FRAME_SAMPLES
        ) {
          const encoded = encodePcm16(merged.subarray(pos, pos + VOICE_FRAME_SAMPLES));
          const exactBuffer = encoded.slice().buffer;
          await invoke<void>('voice_audio', exactBuffer, {
            headers: { 'Content-Type': 'application/octet-stream' },
          });
        }

        if (!disposed && matchedWord === null) {
          await stopVoiceSession().catch(() => undefined);
          await Promise.race([
            settledPromise,
            new Promise<void>((resolve) => window.setTimeout(resolve, VAD_FINAL_WAIT_MS)),
          ]);
        }
      } catch (failure) {
        verifyError = failure instanceof Error ? failure.message : '唤醒校验连接失败';
      } finally {
        unlisten?.();
        if (sessionOpened) {
          await cancelVoiceSession('client_close').catch(() => undefined);
        }
        lastVerifyFinishedAt = Date.now();
        checkingBurst = false;
      }

      if (disposed) return;
      if (matchedWord !== null) {
        // 先释放唤醒麦克风并留出驱动归还间隙，防止正式通话在蓝牙/独占麦上触发 NotReadableError。
        releaseMicResources();
        reportListening('vad-gateway', `已命中唤醒词「${matchedWord}」，正在接通通话…`);
        await new Promise<void>((resolve) => window.setTimeout(resolve, 60));
        if (!disposed) {
          options.onWake(matchedWord);
        }
        return;
      }
      if (verifyError !== null) {
        reportListening('vad-gateway', `识别异常：${clipDiagnosticText(verifyError)}`, 4_500);
      } else if (lastTranscript.length > 0) {
        reportListening('vad-gateway', `听到「${clipDiagnosticText(lastTranscript)}」，未命中唤醒词`, 4_000);
      } else {
        reportListening('vad-gateway', idleDetail);
      }
    };

    try {
      media = await openWakeMicrophone();
      if (disposed) {
        media.getTracks().forEach((track) => track.stop());
        return;
      }
      ctx = new AudioContext({ sampleRate: VOICE_SAMPLE_RATE });
      if (ctx.state === 'suspended' && typeof ctx.resume === 'function') {
        await ctx.resume().catch(() => undefined);
      }
      source = ctx.createMediaStreamSource(media);
      const resampler =
        ctx.sampleRate === VOICE_SAMPLE_RATE
          ? null
          : new StreamingResampler(ctx.sampleRate, VOICE_SAMPLE_RATE);
      // 2048 采样块在 16kHz 下约 128ms 一次回调，兼顾低功耗空闲与精准人声门控响应。
      processor = ctx.createScriptProcessor(2048, 1, 1);
      processor.onaudioprocess = (event) => {
        if (disposed || checkingBurst) return;
        const input = event.inputBuffer.getChannelData(0);
        const lvl = levelOfSamples(input);
        const now = Date.now();
        const { startLevel, holdLevel } = computeAdaptiveVadThresholds(noiseFloor);

        const samples = resampler === null ? new Float32Array(input) : resampler.process(input);

        if (speechStartedAt === 0) {
          // 静息态滚动保留最近 384ms 预缓冲并慢速跟踪环境底噪，杜绝吞掉唤醒词首音节。
          prerollChunks.push(samples);
          if (prerollChunks.length > VAD_PREROLL_CHUNKS) {
            prerollChunks.shift();
          }
          if (lvl < startLevel) {
            noiseFloor = noiseFloor * 0.96 + lvl * 0.04;
            return;
          }
          speechStartedAt = now;
          lastVoiceAt = now;
          burstSamples = prerollChunks.slice();
          prerollChunks = [];
          return;
        }

        burstSamples.push(samples);
        if (lvl >= holdLevel) {
          lastVoiceAt = now;
          if (now - speechStartedAt >= VAD_MAX_BURST_MS) {
            const payload = burstSamples;
            speechStartedAt = 0;
            burstSamples = [];
            void verifyBurst(payload);
          }
        } else if (now - lastVoiceAt >= VAD_SILENCE_END_MS) {
          const duration = lastVoiceAt - speechStartedAt;
          const payload = burstSamples;
          speechStartedAt = 0;
          burstSamples = [];
          if (duration >= VAD_MIN_SPEECH_MS) {
            void verifyBurst(payload);
          }
        }
      };
      source.connect(processor);
      // 经零增益节点接地：既驱动 ScriptProcessorNode 回调，又杜绝音频渗入系统扬声器。
      silentGain = ctx.createGain();
      silentGain.gain.value = 0;
      processor.connect(silentGain);
      silentGain.connect(ctx.destination);
      reportListening('vad-gateway', idleDetail);
      activeCleanup = () => {
        clearStatusResetTimer();
        releaseMicResources();
      };
    } catch {
      options.onStatus({
        state: 'denied',
        engine: 'none',
        detail: '无法访问麦克风，请检查系统隐私授权或语音输入设备',
      });
    }
  };

  const startWebSpeechFallback = (): boolean => {
    const recognition = createSpeechRecognition();
    if (recognition === null) return false;
    let restartTimer: number | null = null;
    recognition.lang = 'zh-CN';
    recognition.continuous = true;
    recognition.interimResults = true;
    recognition.onresult = (event) => {
      if (disposed) return;
      const startIndex =
        typeof event.resultIndex === 'number' && event.resultIndex >= 0 ? event.resultIndex : 0;
      for (let idx = startIndex; idx < event.results.length; idx += 1) {
        const text = event.results[idx]?.[0]?.transcript ?? '';
        if (text.length > 0) {
          const hit = claimWakeCooldown(text);
          if (hit !== null) {
            options.onWake(hit);
            return;
          }
        }
      }
    };
    recognition.onerror = (event) => {
      if (disposed) return;
      if (event.error === 'not-allowed') {
        options.onStatus({
          state: 'denied',
          engine: 'none',
          detail: '麦克风权限被拒绝，请在系统隐私设置中允许 Axon',
        });
      } else if (event.error === 'service-not-allowed' || event.error === 'network') {
        options.onStatus({
          state: 'unavailable',
          engine: 'none',
          detail: '请先在「设置 › 语音」配置云端语音提供方以启用语音唤醒',
        });
      }
    };
    recognition.onend = () => {
      if (disposed) return;
      restartTimer = window.setTimeout(() => {
        if (disposed) return;
        try {
          recognition.start();
        } catch {
          // 忽略重启异常。
        }
      }, 600);
    };
    try {
      recognition.start();
      reportListening('speech-api', idleDetail);
      activeCleanup = () => {
        clearStatusResetTimer();
        if (restartTimer !== null) window.clearTimeout(restartTimer);
        recognition.onresult = null;
        recognition.onerror = null;
        recognition.onend = null;
        try {
          recognition.stop();
        } catch {
          // 忽略。
        }
      };
      return true;
    } catch {
      return false;
    }
  };

  void (async () => {
    const access = await readMicrophoneAccess();
    if (disposed) return;
    if (isBlockedBySystem(access)) {
      options.onStatus({
        state: 'denied',
        engine: 'none',
        detail: '麦克风权限被系统拦截，请在隐私设置中允许 Axon',
      });
      return;
    }

    // 原生桌面端优先使用 Axon 已配置的云端 ASR + 本地能量门控，避免 WebView2 的 Web Speech API 静默失效。
    if (isNativeHost()) {
      const runtime = await readVoiceRuntimeCached();
      if (disposed) return;
      if (runtime !== null && runtime.available) {
        await startVadGatewayEngine();
        return;
      }
      options.onStatus({
        state: 'unavailable',
        engine: 'none',
        detail: '请先在「设置 › 语音」配置云端语音提供方以启用唤醒词通话',
      });
      return;
    }

    if (!startWebSpeechFallback()) {
      options.onStatus({
        state: 'unavailable',
        engine: 'none',
        detail: '当前运行环境不支持语音唤醒监听',
      });
    }
  })();

  return () => {
    disposed = true;
    clearStatusResetTimer();
    activeCleanup?.();
    activeCleanup = null;
  };
}
