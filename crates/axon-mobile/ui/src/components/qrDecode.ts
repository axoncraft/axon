/**
 * 纯 JavaScript 二维码解码。
 *
 * 为什么不用平台的 BarcodeDetector：Android WebView 里它常常能构造成功，但 detect
 * 必然抛错（Shape Detection 的条码后端依赖 Play Services，WebView 拿不到）。相机与
 * 相册两条路都走它，于是同时失效。纯 JS 解码在任何 WebView 里行为一致，不依赖系统后端。
 */

import jsQR from 'jsqr';

/** 相机帧送解码前缩到的最大边长。640 足以还原二维码，又能把单帧耗时压到毫秒级。 */
export const QR_FRAME_MAX_SIDE = 640;

/**
 * 相册图片只解一次，不受帧率约束，因此不复用相机帧的上限：
 * 手机全屏截图（如 1080x2400）里二维码通常只占两三百像素，按最长边缩到 640 会把它压到
 * 80px 左右，jsQR 直接返回 null。实测同一张 1080x2400 截图：原图可解（122ms），
 * 缩到 640 后解不出。相册路径改用更大的上限，代价只是一次性几十到一百多毫秒。
 */
export const QR_ALBUM_MAX_SIDE = 2048;

/** 解码器入参：与 ImageData 形状一致，便于在单测里直接构造。 */
export interface QrPixels {
  data: Uint8ClampedArray;
  width: number;
  height: number;
}

/** 底层解码函数的签名，单测可以替换成桩。 */
export type QrPixelDecoder = (
  data: Uint8ClampedArray,
  width: number,
  height: number,
  options: { inversionAttempts: 'attemptBoth' },
) => { data?: string } | null;

/**
 * 从像素解码二维码文本；没有识别到时返回 null。
 *
 * 返回 null 表示「这一帧里没有二维码」，属于正常状态，不是错误：相机每帧都在扫，
 * 大多数帧本来就没有码。异常只在解码器自身崩溃时才应抛出，由调用方计数处理。
 */
export function decodeQrPixels(source: QrPixels, decoder: QrPixelDecoder = jsQR): string | null {
  if (source.width <= 0 || source.height <= 0 || source.data.length === 0) {
    return null;
  }
  const result = decoder(source.data, source.width, source.height, {
    inversionAttempts: 'attemptBoth',
  });
  const value = result?.data?.trim();
  return value !== undefined && value.length > 0 ? value : null;
}

/** 逐帧解码器；内部复用同一块 canvas，避免每帧新建画布。 */
export interface QrFrameDecoder {
  /** 从任意可绘制源（video / ImageBitmap）取像素并解码。 */
  decode(source: CanvasImageSource, sourceWidth: number, sourceHeight: number): string | null;
}

/** 创建可复用的帧解码器；maxSide 决定送入解码前的最大边长。 */
export function createQrFrameDecoder(maxSide: number = QR_FRAME_MAX_SIDE): QrFrameDecoder {
  let canvas: HTMLCanvasElement | null = null;
  let context: CanvasRenderingContext2D | null = null;

  const ensureCanvas = (width: number, height: number): CanvasRenderingContext2D | null => {
    if (canvas === null) {
      canvas = document.createElement('canvas');
      context = canvas.getContext('2d', { willReadFrequently: true });
    }
    if (canvas === null || context === null) {
      return null;
    }
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    return context;
  };

  return {
    decode(source, sourceWidth, sourceHeight) {
      if (sourceWidth <= 0 || sourceHeight <= 0) {
        return null;
      }
      const scale = Math.min(1, maxSide / Math.max(sourceWidth, sourceHeight));
      const width = Math.max(1, Math.round(sourceWidth * scale));
      const height = Math.max(1, Math.round(sourceHeight * scale));
      const ctx = ensureCanvas(width, height);
      if (ctx === null) {
        throw new Error('画布不可用，无法读取相机帧');
      }
      ctx.drawImage(source, 0, 0, width, height);
      return decodeQrPixels(ctx.getImageData(0, 0, width, height));
    },
  };
}
