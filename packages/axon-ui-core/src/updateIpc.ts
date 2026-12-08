import { call, isNativeHost } from './backend';
import { getHostBridge } from './hostBridge';
import type {
  DesktopUpdateSnapshot,
  MobileInstallOutcome,
  MobileUpdateProgress,
  RestartReadiness,
} from './typesUpdate';

/** 桌面端更新状态广播事件名。 */
export const DESKTOP_UPDATE_EVENT = 'axon://desktop-update-state';
/** 宿主请求打开更新详情弹窗事件名。 */
export const OPEN_UPDATE_DIALOG_EVENT = 'axon://open-update-dialog';
/** 移动端下载与校验进度事件名。 */
export const MOBILE_UPDATE_PROGRESS_EVENT = 'axon://mobile-update-progress';

async function listenHostEvent<T>(
  eventName: string,
  handler: (payload: T) => void,
): Promise<() => void> {
  if (!isNativeHost()) return () => undefined;
  const bridge = getHostBridge();
  if (bridge?.listen !== undefined) {
    return bridge.listen<T>(eventName, handler);
  }
  const { listen } = await import('@tauri-apps/api/event');
  return listen<T>(eventName, (event) => handler(event.payload));
}

/** 读取桌面端更新状态快照。 */
export const desktopUpdateState = (): Promise<DesktopUpdateSnapshot> =>
  call('desktop_update_state');

/** 触发桌面端更新检测。 */
export const desktopUpdateCheck = (manual = true): Promise<DesktopUpdateSnapshot> =>
  call('desktop_update_check', { manual });

/** 触发桌面端后台下载与预装（按版本号严格绑定）。 */
export const desktopUpdateDownload = (version: string): Promise<DesktopUpdateSnapshot> =>
  call('desktop_update_download', { version });

/** 取消桌面端后台下载（保留断点）。 */
export const desktopUpdateCancel = (): Promise<DesktopUpdateSnapshot> =>
  call('desktop_update_cancel');

/** 重启前探查本机 Daemon 活跃任务状态。 */
export const desktopUpdateInspectRestart = (): Promise<RestartReadiness> =>
  call('desktop_update_inspect_restart');

/** 切换版本树并重启新版桌面端。 */
export const desktopUpdateInstall = (
  version: string,
  forceStopActive: boolean,
): Promise<void> =>
  call('desktop_update_install', { version, forceStopActive });

/** 订阅桌面端更新状态变化。 */
export function listenDesktopUpdateState(
  handler: (snapshot: DesktopUpdateSnapshot) => void,
): Promise<() => void> {
  return listenHostEvent<DesktopUpdateSnapshot>(DESKTOP_UPDATE_EVENT, handler);
}

/** 订阅宿主（如托盘菜单）发出的打开更新弹窗请求。 */
export function listenOpenUpdateDialog(handler: () => void): Promise<() => void> {
  return listenHostEvent<unknown>(OPEN_UPDATE_DIALOG_EVENT, () => handler());
}

/** 移动端下载 APK（支持直连优先、网关代理兜底与断点续传）。 */
export const mobileUpdateDownload = (params: {
  url: string;
  version?: string;
  expectedSha256?: string;
  preferProxy?: boolean;
}): Promise<string> =>
  call('update_download', {
    url: params.url,
    version: params.version ?? '',
    expectedSha256: params.expectedSha256 ?? '',
    preferProxy: params.preferProxy ?? false,
  });

/** 取消移动端下载（保留断点）。 */
export const mobileUpdateCancel = (): Promise<void> => call('update_cancel');

/** 查询 Android 是否已授予安装未知应用权限。 */
export const mobileCanInstallPackages = (): Promise<boolean> =>
  call('mobile_can_install_packages');

/** 拉起系统安装器并返回结构化结果。 */
export const mobileUpdateInstallStatus = (path: string): Promise<MobileInstallOutcome> =>
  call('update_install_status', { path });

/** 订阅移动端更新下载与校验进度。 */
export function listenMobileUpdateProgress(
  handler: (progress: MobileUpdateProgress) => void,
): Promise<() => void> {
  return listenHostEvent<MobileUpdateProgress>(MOBILE_UPDATE_PROGRESS_EVENT, handler);
}
