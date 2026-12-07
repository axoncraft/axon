/**
 * 扫码失败的判定与文案。
 *
 * 单独成模块的理由：这些判断原本埋在组件的 catch 里，既无法单测，也让真实原因被
 * 「换一张清晰的截图」这类错位文案盖掉。抽成纯函数后判定可被用例覆盖，文案只剩一处事实来源。
 */

/** 相册识别失败的三类原因。 */
export type AlbumQrFailureKind =
  /** 运行环境没有 BarcodeDetector 或 createImageBitmap。 */
  | 'decoder-unavailable'
  /** 环境有 BarcodeDetector，但解码本张图片时抛错（Android WebView 上后端常常不可用）。 */
  | 'decoder-failed'
  /** 解码器正常返回，但图里没有二维码。 */
  | 'no-code-found';

/** 相册识别失败时给用户看的话。 */
export function albumQrFailureMessage(kind: AlbumQrFailureKind): string {
  switch (kind) {
    case 'decoder-unavailable':
      return '当前运行环境不支持扫码解码，请改用粘贴配对链接';
    case 'decoder-failed':
      return '当前环境的二维码解码不可用，请改用粘贴配对链接';
    case 'no-code-found':
      return '图片里没有识别到配对二维码，请确认截图包含完整二维码';
  }
}

/** 相机连续解码失败多少次后提示。轮询间隔 220ms，20 次约 4.4 秒。 */
export const CAMERA_STALL_FAILURE_THRESHOLD = 20;

/**
 * 相机跑了足够多帧仍无任何一次成功解码时，返回给用户的提示；未达阈值返回 null。
 *
 * 阈值存在的理由：单帧解码失败是常态（手抖、反光、还没对上焦），只有持续失败才说明
 * 是环境问题。低于阈值就报错会把正常扫不到也变成告警。
 */
export function cameraStallMessage(failureCount: number): string | null {
  if (failureCount < CAMERA_STALL_FAILURE_THRESHOLD) {
    return null;
  }
  return '相机已开启但无法识别二维码，当前环境的扫码解码可能不可用，请改用粘贴配对链接';
}
