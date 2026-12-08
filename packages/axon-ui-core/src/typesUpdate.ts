/** 更新检查结果（桌面端与移动端共用契约）。 */
export interface UpdateCheck {
  current: string;
  latest: string;
  update_available: boolean;
  release_url: string;
  download_url: string;
  published_at: string;
  error: string;
  /** 失败时的下一步动作；成功时为空。 */
  hint: string;
  /** 更新说明正文。 */
  release_notes?: string;
  /** 安装包文件名。 */
  asset_name?: string;
  /** 安装包大小（字节）。 */
  asset_size?: number;
  /** 安装包期望 SHA-256。 */
  asset_sha256?: string;
  /** 桌面端 GUI 安装包下载地址。 */
  desktop_asset_url?: string;
  /** 桌面端 GUI 安装包文件名。 */
  desktop_asset_name?: string;
  /** 桌面端 GUI 安装包大小（字节）。 */
  desktop_asset_size?: number;
  /** 桌面端 GUI 安装包期望 SHA-256。 */
  desktop_asset_sha256?: string;
  /** 桌面端是否运行在受管版本树内。 */
  managed_install?: boolean;
  /** 移动端网关代理下载是否可用。 */
  proxy_available?: boolean;
}

/** 桌面端更新阶段。 */
export type DesktopUpdatePhase =
  | 'idle'
  | 'checking'
  | 'available'
  | 'downloading'
  | 'verifying'
  | 'ready'
  | 'installing'
  | 'error';

/** 桌面端程序内自更新权威状态快照。 */
export interface DesktopUpdateSnapshot {
  phase: DesktopUpdatePhase;
  currentVersion: string;
  targetVersion: string;
  releaseUrl: string;
  downloadUrl: string;
  releaseNotes: string;
  publishedAt: string;
  managedInstall: boolean;
  inAppSupported?: boolean;
  hasChecked?: boolean;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  speedBps: number;
  stageLabel: string;
  failedOperation: string;
  error: string;
  hint: string;
  technicalDetails: string;
}

/** 重启前活跃任务探查结果。 */
export interface RestartReadiness {
  activeTasks: boolean;
  interactionsProcessing: number;
  interactionsPending: number;
  daemonRunning: boolean;
  managedInstall: boolean;
}

/** 移动端下载与校验实时进度事件载荷。 */
export interface MobileUpdateProgress {
  phase: 'downloading' | 'verifying' | 'ready' | 'cancelled' | 'error';
  version: string;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  speedBps: number;
  source: 'direct' | 'proxy' | 'cache' | '';
  localPath: string;
  error: string;
}

/** 移动端安装器拉起结果。 */
export interface MobileInstallOutcome {
  status: 'launched' | 'permission_required' | 'missing_file' | 'unsupported' | 'failed';
  message: string;
}
