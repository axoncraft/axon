import { invoke } from '@tauri-apps/api/core';
import { levelOfSamples, publishLevel, resetLevel } from './levelBus';
import {
  BoundedFrameQueue,
  encodePcm16,
  MAX_QUEUED_FRAMES,
  StreamingResampler,
  VOICE_FRAME_SAMPLES,
  VOICE_SAMPLE_RATE,
} from './pcm';

/*
 * 麦克风采集：16 kHz 单声道，页面内合帧到 100 ms，经 Tauri raw body 上行。
 *
 * 音频帧不经过 JSON：`voice_audio` 的第二个参数是 ArrayBuffer，由宿主按
 * `InvokeBody::Raw` 取出并补上协议帧头。这里只管采集、合帧与有界队列；
 * 连接由宿主持有，采集器不知道 WebSocket 的存在。
 *
 * 队列有界 8 帧，满时丢最旧并计数：弱网时最新的话比最早的话更重要。
 */

/** 采集器回调。 */
export interface VoiceCaptureEvents {
  /** 上行失败或采集不可用。 */
  onError: (message: string) => void;
  /** 累计丢弃帧数变化。 */
  onDropped?: (total: number) => void;
  /** 实时音量包络（0..1），供输入坞声波使用。 */
  onLevel?: (level: number) => void;
}

/** 采集参数。 */
export interface VoiceCaptureOptions {
  /** 指定输入设备；空串或省略表示跟随系统默认。明确指定的设备不会回退到别的输入。 */
  deviceId?: string;
}

/** 一个可启停的采集器。 */
export interface VoiceCapture {
  /**
   * 申请麦克风并开始合帧；失败时抛出中文原因。
   *
   * `preroll` 为真时先只在本机缓冲（按下即采），等语音会话建连完成后再由
   * `setForwarding(true, { flushPreroll: true })` 一次性补发，避免建连空窗吞掉首句。
   */
  start(options?: { preroll?: boolean }): Promise<void>;
  /** 停止采集并释放音轨与音频上下文。 */
  stop(): void;
  /**
   * 放行或暂停上行。
   *
   * `flushPreroll` 为真时表示这次放行要补发预缓冲：保留已入队帧与未合满的暂存采样，
   * 不再按暂停语义清空。暂停传 `false` 仍按原语义丢弃旧音频。
   */
  setForwarding(enabled: boolean, options?: { flushPreroll?: boolean }): void;
  /** 本次采集累计丢弃的帧数。 */
  droppedFrames(): number;
}

/** 处理块大小；512 在 16 kHz 下约 32 ms，兼顾低延迟与主线程开销。 */
const PROCESSOR_BUFFER = 512;

/** 暂存环形容量（至少可缓冲 4 帧 100 ms 上行音频）。 */
const STAGING_INITIAL_SAMPLES = VOICE_FRAME_SAMPLES * 4;

/** 预缓冲上限：按下即采、建连尚未就绪时的本地暂存（约 4 秒），覆盖建连与提供方预热。 */
const PREROLL_QUEUED_FRAMES = 40;

/** 电平上报间隔：与视觉刷新率对齐，避免每个处理块都触发一次。 */
const LEVEL_INTERVAL_MS = 90;

function describeFailure(failure: unknown): string {
  if (failure instanceof DOMException) {
    switch (failure.name) {
      case 'NotAllowedError':
        return '麦克风权限被拒绝，请在系统隐私设置中允许 Axon 使用麦克风';
      case 'NotFoundError':
        return '没有找到可用的麦克风';
      case 'NotReadableError':
        return '麦克风被其他应用占用，暂时无法采集';
      case 'OverconstrainedError':
        return '当前选中的麦克风不可用或已断开，请在「设置 › 语音」中重新选择';
      case 'SecurityError':
        return '当前环境不允许使用麦克风';
      default:
        break;
    }
  }
  if (failure instanceof Error && failure.message.length > 0) return failure.message;
  if (typeof failure === 'string' && failure.length > 0) return failure;
  return '麦克风采集失败';
}

/** 创建一个采集器；同一实例可以反复 start 与 stop。 */
export function createVoiceCapture(
  events: VoiceCaptureEvents,
  options: VoiceCaptureOptions = {},
): VoiceCapture {
  let queue = new BoundedFrameQueue(MAX_QUEUED_FRAMES);
  let stream: MediaStream | null = null;
  let context: AudioContext | null = null;
  let source: MediaStreamAudioSourceNode | null = null;
  let processor: ScriptProcessorNode | null = null;
  let forwarding = false;
  /** 处于「按下即采、尚未放行上行」的预缓冲态。 */
  let preroll = false;
  let sending = false;
  let stopped = true;
  let startGeneration = 0;
  let reportedDropped = 0;
  /** 尚未凑满一帧的采样点（复用定型浮点缓冲，避免热路径装箱）。 */
  let staging = new Float32Array(STAGING_INITIAL_SAMPLES);
  let stagingLen = 0;
  let resampler: StreamingResampler | null = null;
  /** 上一次上报电平的时刻。 */
  let lastLevelAt = 0;

  const reportDropped = (): void => {
    if (queue.droppedFrames === reportedDropped) return;
    reportedDropped = queue.droppedFrames;
    events.onDropped?.(reportedDropped);
  };

  const drain = async (): Promise<void> => {
    if (sending || !forwarding || stopped) return;
    sending = true;
    try {
      while (forwarding && !stopped) {
        const frame = queue.shift();
        if (frame === undefined) break;
        try {
          await invoke<void>('voice_audio', frame, {
            headers: { 'Content-Type': 'application/octet-stream' },
          });
        } catch (failure) {
          forwarding = false;
          if (stopped) break;
          events.onError(describeFailure(failure));
          break;
        }
      }
    } finally {
      sending = false;
    }
    if (forwarding && !stopped && queue.size > 0) void drain();
  };

  const enqueue = (frame: ArrayBuffer): void => {
    if (stopped) return;
    queue.push(frame);
    reportDropped();
    if (forwarding) void drain();
  };

  const flushFrames = (): void => {
    while (stagingLen >= VOICE_FRAME_SAMPLES) {
      const encoded = encodePcm16(staging.subarray(0, VOICE_FRAME_SAMPLES));
      staging.copyWithin(0, VOICE_FRAME_SAMPLES, stagingLen);
      stagingLen -= VOICE_FRAME_SAMPLES;
      enqueue(encoded.buffer as ArrayBuffer);
    }
  };

  const release = (): void => {
    if (processor !== null) {
      processor.onaudioprocess = null;
      processor.disconnect();
      processor = null;
    }
    if (source !== null) {
      source.disconnect();
      source = null;
    }
    if (context !== null) {
      void context.close().catch(() => undefined);
      context = null;
    }
    if (stream !== null) {
      for (const track of stream.getTracks()) track.stop();
      stream = null;
    }
    stagingLen = 0;
    resampler = null;
    lastLevelAt = 0;
    resetLevel();
  };

  const start = async (startOptions: { preroll?: boolean } = {}): Promise<void> => {
    if (!stopped) return;
    if (typeof navigator === 'undefined' || navigator.mediaDevices === undefined) {
      throw new Error('当前环境不支持麦克风采集');
    }
    startGeneration += 1;
    const generation = startGeneration;
    stopped = false;
    forwarding = false;
    preroll = startOptions.preroll === true;
    stagingLen = 0;
    queue = new BoundedFrameQueue(preroll ? PREROLL_QUEUED_FRAMES : MAX_QUEUED_FRAMES);
    reportedDropped = 0;
    try {
      const media = await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          sampleRate: VOICE_SAMPLE_RATE,
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
          ...(options.deviceId !== undefined && options.deviceId.length > 0
            ? { deviceId: { exact: options.deviceId } }
            : {}),
        },
      });
      if (stopped || startGeneration !== generation) {
        for (const track of media.getTracks()) track.stop();
        return;
      }
      stream = media;
      const ctx = new AudioContext({ sampleRate: VOICE_SAMPLE_RATE });
      context = ctx;
      if (ctx.state === 'suspended') {
        await ctx.resume().catch(() => undefined);
      }
      if (stopped || startGeneration !== generation) {
        release();
        return;
      }
      source = ctx.createMediaStreamSource(media);
      resampler =
        ctx.sampleRate === VOICE_SAMPLE_RATE
          ? null
          : new StreamingResampler(ctx.sampleRate, VOICE_SAMPLE_RATE);
      processor = ctx.createScriptProcessor(PROCESSOR_BUFFER, 1, 1);
      processor.onaudioprocess = (event) => {
        if (stopped || (!forwarding && !preroll)) return;
        const input = event.inputBuffer.getChannelData(0);
        const samples = resampler === null ? input : resampler.process(input);
        if (samples.length === 0) return;
        if (stagingLen + samples.length > staging.length) {
          flushFrames();
          if (stagingLen + samples.length > staging.length) {
            const grown = new Float32Array(Math.max(staging.length * 2, stagingLen + samples.length));
            grown.set(staging.subarray(0, stagingLen));
            staging = grown;
          }
        }
        staging.set(samples, stagingLen);
        stagingLen += samples.length;
        const now = Date.now();
        if (now - lastLevelAt >= LEVEL_INTERVAL_MS) {
          lastLevelAt = now;
          const level = levelOfSamples(samples);
          publishLevel(level);
          events.onLevel?.(level);
        }
        flushFrames();
      };
      source.connect(processor);
      processor.connect(ctx.destination);
    } catch (failure) {
      release();
      stopped = true;
      preroll = false;
      throw new Error(describeFailure(failure));
    }
  };

  const stop = (): void => {
    startGeneration += 1;
    stopped = true;
    forwarding = false;
    preroll = false;
    resetLevel();
    release();
  };

  const setForwarding = (enabled: boolean, options: { flushPreroll?: boolean } = {}): void => {
    if (forwarding === enabled) {
      // 已在放行态时补一次排空是幂等的，覆盖「先放行、后入队」的边界。
      if (enabled && options.flushPreroll === true) void drain();
      return;
    }
    forwarding = enabled;
    const keepBuffered = enabled && preroll && options.flushPreroll === true;
    preroll = false;
    if (enabled) {
      if (!keepBuffered) {
        stagingLen = 0;
        resampler?.reset();
        queue.clear();
      }
      void drain();
    } else {
      stagingLen = 0;
      resampler?.reset();
      queue.clear();
      resetLevel();
    }
  };

  return {
    start,
    stop,
    setForwarding,
    droppedFrames: () => queue.droppedFrames,
  };
}
