import { BRIDGE_PORT, call, isDesktopHost } from './backend';
import { getHostBridge } from './hostBridge';

/** 取一张附件图片的可渲染地址：Tauri 宿主走 IPC 数据地址，调试桥走字节路由。 */
export async function attachmentSource(path: string): Promise<string> {
  const bridge = getHostBridge();
  return bridge !== null || isDesktopHost()
    ? call('attachment_preview', { path })
    : `http://127.0.0.1:${BRIDGE_PORT}/attachment/${encodeURIComponent(path)}`;
}

/** 云档案下的媒体播放地址；本机档案返回 null，由桌面自定义协议接管。 */
export const attachmentMediaUrl = (path: string): Promise<string | null> =>
  call('attachment_media_url', { path });
