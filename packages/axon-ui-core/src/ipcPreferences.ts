import { call } from './backend';
import type { DesktopPreferences } from './types';

// ------------------------------------------------------------ 桌面偏好

/** 读取桌面偏好。 */
export const desktopPreferences = (): Promise<DesktopPreferences> => call('desktop_preferences');

/** 设置是否发送系统通知。 */
export const desktopSetNotifications = (enabled: boolean): Promise<DesktopPreferences> =>
  call('desktop_set_notifications', { enabled });

/** 移动端系统通知权限与推送偏好。 */
export interface MobileNotificationPrefs {
  /** 系统是否允许发通知。 */
  permission: 'granted' | 'denied';
  /** 网关是否开启离线推送。 */
  pushEnabled: boolean;
  /** 通知预览策略。 */
  previewMode: 'redacted' | 'summary';
}

/** 读取移动端通知权限与推送偏好（顺带刷新网关配置）。 */
export const mobileNotificationPrefs = (): Promise<MobileNotificationPrefs> =>
  call('mobile_notification_prefs');

/** 打开系统应用设置页，用于恢复被拒绝的通知权限。 */
export const mobileOpenAppSettings = (): Promise<void> => call('mobile_open_app_settings');

/** 原生安全区与输入法边界（逻辑像素）。 */
export interface NativeInsetsPayload {
  safeTop: number;
  safeRight: number;
  safeBottom: number;
  safeLeft: number;
  imeBottom: number;
  gestureLeft: number;
  gestureRight: number;
  navMode: 'gesture' | 'buttons' | 'unknown';
  rootWidth: number;
  rootHeight: number;
}

/** 移动宿主设备能力探测结果。 */
export interface MobileDeviceCapabilities {
  hasHardwareKeyboard: boolean;
  navMode: 'gesture' | 'buttons' | 'unknown';
  insets: NativeInsetsPayload | null;
}

/** 主动拉取移动宿主设备能力与最新缓存安全区。 */
export const mobileDeviceCapabilities = (): Promise<MobileDeviceCapabilities> =>
  call('mobile_device_capabilities');
