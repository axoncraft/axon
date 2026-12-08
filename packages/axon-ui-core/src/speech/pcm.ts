/*
 * 语音采集的纯计算：重采样、s16le 编码与有界帧队列。
 *
 * 协议要求 16 kHz 单声道、每 100 ms 一帧；WebView 的 AudioContext 未必按请求的
 * 采样率启动，因此这里统一做一次线性重采样再合帧。队列有界且丢最旧：网络或宿主
 * 跟不上时，宁可丢掉最早的音频，也不让内存无界增长或把最新的话挤掉。
 */

/** 协议固定的采样率。 */
export const VOICE_SAMPLE_RATE = 16_000;
/** 协议固定的合帧时长。 */
export const VOICE_FRAME_MS = 100;
/** 一帧的采样点数：16000 × 0.1。 */
export const VOICE_FRAME_SAMPLES = (VOICE_SAMPLE_RATE * VOICE_FRAME_MS) / 1_000;
/** 上行队列上限：8 帧即 800 ms。 */
export const MAX_QUEUED_FRAMES = 8;

/**
 * 有状态流式重采样器：跨 `onaudioprocess` 分块保留窗尾采样与分数相位余数，
 * 消除 48 kHz 下 512 采样分块取整带来的 ~0.2% 速率漂移及块边界三角窗截断失真。
 */
export class StreamingResampler {
  private readonly ratio: number;
  private tail: Float32Array = new Float32Array(0);
  private nextCenter = 0;

  constructor(
    private readonly fromRate: number,
    private readonly toRate: number,
  ) {
    this.ratio = fromRate > 0 && toRate > 0 ? fromRate / toRate : 1;
  }

  process(input: Float32Array): Float32Array {
    if (input.length === 0 || this.fromRate <= 0 || this.toRate <= 0) {
      return new Float32Array(0);
    }
    if (this.fromRate === this.toRate) return input;

    const tailLen = this.tail.length;
    const total = tailLen + input.length;
    const combined = new Float32Array(total);
    if (tailLen > 0) combined.set(this.tail, 0);
    combined.set(input, tailLen);

    const ratio = this.ratio;
    const outValues: number[] = [];
    let center = this.nextCenter;

    if (this.fromRate > this.toRate) {
      while (Math.floor(center + ratio) < total) {
        const left = Math.max(0, Math.ceil(center - ratio));
        const right = Math.min(total - 1, Math.floor(center + ratio));
        let sum = 0;
        let weightSum = 0;
        for (let i = left; i <= right; i += 1) {
          const weight = 1 - Math.abs(i - center) / ratio;
          if (weight > 0) {
            sum += combined[i] * weight;
            weightSum += weight;
          }
        }
        outValues.push(
          weightSum > 0 ? sum / weightSum : (combined[Math.min(total - 1, Math.round(center))] ?? 0),
        );
        center += ratio;
      }
      const keepFrom = Math.min(total, Math.max(0, Math.floor(center - ratio)));
      this.tail = keepFrom < total ? combined.slice(keepFrom) : new Float32Array(0);
      this.nextCenter = center - keepFrom;
    } else {
      while (Math.floor(center) + 1 < total) {
        const lower = Math.floor(center);
        const fraction = center - lower;
        const first = combined[lower] ?? 0;
        const second = combined[lower + 1] ?? first;
        outValues.push(first + (second - first) * fraction);
        center += ratio;
      }
      const keepFrom = Math.min(total, Math.max(0, Math.floor(center)));
      this.tail = keepFrom < total ? combined.slice(keepFrom) : new Float32Array(0);
      this.nextCenter = center - keepFrom;
    }

    return Float32Array.from(outValues);
  }

  reset(): void {
    this.tail = new Float32Array(0);
    this.nextCenter = 0;
  }
}

/** 重采样：相等采样率原样返回；降采样采用三角加权抗混叠滤波，升采样采用线性插值。 */
export function resampleLinear(
  input: Float32Array,
  fromRate: number,
  toRate: number,
): Float32Array {
  if (input.length === 0 || fromRate <= 0 || toRate <= 0) return new Float32Array(0);
  if (fromRate === toRate) return input;
  const ratio = fromRate / toRate;
  const length = Math.max(1, Math.round(input.length / ratio));
  const output = new Float32Array(length);
  if (fromRate > toRate) {
    for (let index = 0; index < length; index += 1) {
      const center = index * ratio;
      const left = Math.max(0, Math.ceil(center - ratio));
      const right = Math.min(input.length - 1, Math.floor(center + ratio));
      let sum = 0;
      let weightSum = 0;
      for (let i = left; i <= right; i += 1) {
        const weight = 1 - Math.abs(i - center) / ratio;
        if (weight > 0) {
          sum += input[i] * weight;
          weightSum += weight;
        }
      }
      output[index] = weightSum > 0 ? sum / weightSum : (input[Math.min(input.length - 1, Math.round(center))] ?? 0);
    }
    return output;
  }
  for (let index = 0; index < length; index += 1) {
    const position = index * ratio;
    const lower = Math.floor(position);
    const fraction = position - lower;
    const first = input[lower] ?? 0;
    const second = input[lower + 1] ?? first;
    output[index] = first + (second - first) * fraction;
  }
  return output;
}

/** 浮点采样转 s16le：负半轴到 0x8000，正半轴到 0x7FFF，超出范围先夹紧。 */
export function encodePcm16(samples: Float32Array): Int16Array {
  const output = new Int16Array(samples.length);
  for (let index = 0; index < samples.length; index += 1) {
    const clamped = Math.max(-1, Math.min(1, samples[index]));
    output[index] = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
  }
  return output;
}

/** 有界帧队列：满了丢最旧的一帧，并记住累计丢弃数。 */
export class BoundedFrameQueue {
  private readonly frames: ArrayBuffer[] = [];
  private dropped = 0;

  constructor(private readonly limit: number = MAX_QUEUED_FRAMES) {}

  /** 入队一帧；返回累计丢弃帧数。 */
  push(frame: ArrayBuffer): number {
    if (this.frames.length >= this.limit) {
      this.frames.shift();
      this.dropped += 1;
    }
    this.frames.push(frame);
    return this.dropped;
  }

  /** 取出一帧；空队列返回 undefined。 */
  shift(): ArrayBuffer | undefined {
    return this.frames.shift();
  }

  get size(): number {
    return this.frames.length;
  }

  get droppedFrames(): number {
    return this.dropped;
  }

  clear(): void {
    this.frames.length = 0;
  }
}
