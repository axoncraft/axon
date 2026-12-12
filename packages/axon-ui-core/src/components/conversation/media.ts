/*
 * 正文媒体的后缀判定。
 *
 * 图片仍由 `localImage` 负责；这里只补音频与视频。语法沿用 `![说明](路径)`：
 * 行内扫描器已经认识它，模型也不需要记第二套写法，后缀决定交给哪个播放器。
 *
 * 判定只看后缀，不读文件头：真正的类型与体积由后端预览通道把关，前端不猜第二套事实。
 */

/** 正文媒体的类别。 */
export type MediaKind = 'audio' | 'video';

/** 音频后缀；`ogg` 容器既可能是音频也可能是视频，这里按音频处理。 */
const AUDIO_EXTENSIONS = new Set([
  'mp3',
  'wav',
  'm4a',
  'aac',
  'ogg',
  'oga',
  'flac',
  'opus',
]);

/** 视频后缀。 */
const VIDEO_EXTENSIONS = new Set(['mp4', 'm4v', 'webm', 'mov', 'ogv']);

/** 去掉 `?query` 与 `#fragment` 后取小写后缀；没有后缀时返回空串。 */
function extensionOf(destination: string): string {
  const withoutFragment = destination.split('#')[0] ?? destination;
  const withoutQuery = withoutFragment.split('?')[0] ?? withoutFragment;
  const name = withoutQuery.split(/[\\/]/).pop() ?? withoutQuery;
  const dot = name.lastIndexOf('.');
  return dot > 0 ? name.slice(dot + 1).toLowerCase() : '';
}

/** 路径后缀对应的媒体类别；不是音频或视频时返回 `null`。 */
export function mediaKindOf(destination: string): MediaKind | null {
  const extension = extensionOf(destination);
  if (AUDIO_EXTENSIONS.has(extension)) return 'audio';
  if (VIDEO_EXTENSIONS.has(extension)) return 'video';
  return null;
}

/** 明确的绝对路径形状：盘符、UNC、POSIX 根。与 localImage 的路径口径一致。 */
const ABSOLUTE = /^(?:[A-Za-z]:[\\/]|\\\\|\/)/;

/** 是否可以交给桌面自定义协议读取的本机绝对路径。 */
export function isAbsoluteMediaPath(value: string): boolean {
  return ABSOLUTE.test(value.trim());
}
