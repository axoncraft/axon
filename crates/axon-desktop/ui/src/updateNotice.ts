import type { DesktopUpdateSnapshot, UpdateCheck } from '@axon/ui-core/types';

/*
 * 一次版本更新状态的唯一呈现口径。
 *
 * 侧栏底部「新版本」入口、更新弹窗与设置 › 关于共用这里给出的状态文本与按钮形态，
 * 不在各个组件各自拼接百分比或判断阶段。
 */

/** 关于页首屏的检测结论：兼容旧签名供单测与静态检查使用。 */
export function updateStatusText(result: UpdateCheck | null, checking: boolean): string {
  if (checking) return '正在检测…';
  if (result === null) return '尚未检测';
  if (result.error.length > 0) return '暂时无法检测新版本';
  if (result.update_available) return `发现新版本 ${result.latest}`;
  return '已是最新版本';
}

/** 侧栏底部入口的呈现。 */
export interface UpdateHintView {
  /** 是否出现。 */
  visible: boolean;
  /** 按钮文案。 */
  label: string;
  /** 原生提示，同时是无障碍名称。 */
  detail: string;
  /** 点击要打开的外部地址（旧接口兼容字段）。 */
  href: string;
  /** 按钮颜色语义。 */
  tone: 'link' | 'danger' | 'primary';
  /** 是否正在后台执行（渲染全站统一转圈）。 */
  spinning: boolean;
}

const HIDDEN: UpdateHintView = {
  visible: false,
  label: '',
  detail: '',
  href: '',
  tone: 'link',
  spinning: false,
};

/** 兼容旧版：下载入口指向哪里。 */
export function downloadHref(result: UpdateCheck | null): string {
  if (result === null || result.error.length > 0 || !result.update_available) return '';
  return result.download_url.length > 0 ? result.download_url : result.release_url;
}

/** 兼容旧版单测：由检测结论推出侧栏入口。 */
export function updateHint(result: UpdateCheck | null, openFailure: string | null): UpdateHintView {
  const href = downloadHref(result);
  if (result === null || href.length === 0) return HIDDEN;
  if (openFailure !== null) {
    return {
      visible: true,
      label: '下载失败',
      detail: `打开下载页失败：${openFailure}。点击重试`,
      href,
      tone: 'danger',
      spinning: false,
    };
  }
  return {
    visible: true,
    label: '新版本',
    detail: `新版本：${result.latest}`,
    href,
    tone: 'link',
    spinning: false,
  };
}

/** 由权威更新快照得出关于页状态文本。 */
export function desktopStatusText(snapshot: DesktopUpdateSnapshot | null): string {
  if (snapshot === null) return '尚未检测';
  switch (snapshot.phase) {
    case 'idle':
      if (snapshot.hasChecked === false || (snapshot.hasChecked === undefined && snapshot.stageLabel.length === 0)) {
        return '尚未检测';
      }
      return '已是最新版本';
    case 'checking':
      return '正在检测…';
    case 'available':
      return `发现新版本 ${snapshot.targetVersion}`;
    case 'downloading':
      return `正在后台下载 ${snapshot.targetVersion}（${snapshot.percent}%）`;
    case 'verifying':
      return `正在校验并预装 ${snapshot.targetVersion}…`;
    case 'ready':
      return `新版本 ${snapshot.targetVersion} 已准备就绪`;
    case 'installing':
      return snapshot.targetVersion
        ? `正在重启更新至 ${snapshot.targetVersion}…`
        : '正在应用更新并重启…';
    case 'error':
      return snapshot.failedOperation === 'check'
        ? '暂时无法检测新版本'
        : snapshot.error || '更新失败';
  }
}

/** 由权威更新快照得出侧栏底部入口的呈现形态。 */
export function desktopUpdateHint(snapshot: DesktopUpdateSnapshot | null): UpdateHintView {
  if (snapshot === null) return HIDDEN;
  const fallbackHref = snapshot.downloadUrl || snapshot.releaseUrl;
  switch (snapshot.phase) {
    case 'idle':
    case 'checking':
      return HIDDEN;
    case 'available': {
      if (snapshot.targetVersion.length === 0) return HIDDEN;
      return {
        visible: true,
        label: '新版本',
        detail: `发现新版本 ${snapshot.targetVersion}，点击查看详情并更新`,
        href: fallbackHref,
        tone: 'link',
        spinning: false,
      };
    }
    case 'downloading':
      return {
        visible: true,
        label: `下载中 ${snapshot.percent}%`,
        detail: `正在下载 ${snapshot.targetVersion}（${snapshot.percent}%），点击查看进度或取消`,
        href: fallbackHref,
        tone: 'link',
        spinning: true,
      };
    case 'verifying':
      return {
        visible: true,
        label: '校验中…',
        detail: `正在校验并预装 ${snapshot.targetVersion}`,
        href: fallbackHref,
        tone: 'link',
        spinning: true,
      };
    case 'ready':
      return {
        visible: true,
        label: '重启更新',
        detail: `新版本 ${snapshot.targetVersion} 已就绪，点击重启完成更新`,
        href: fallbackHref,
        tone: 'primary',
        spinning: false,
      };
    case 'installing':
      return {
        visible: true,
        label: '正在更新…',
        detail: `正在切换到 ${snapshot.targetVersion} 并重启`,
        href: fallbackHref,
        tone: 'primary',
        spinning: true,
      };
    case 'error': {
      // 检查阶段失败留在设置 › 关于展示详情，不占侧栏底部；下载或安装失败在侧栏保留重试入口。
      if (snapshot.failedOperation === 'check') return HIDDEN;
      return {
        visible: true,
        label: '更新失败',
        detail: `${snapshot.error || '更新失败'}，点击重试`,
        href: fallbackHref,
        tone: 'danger',
        spinning: false,
      };
    }
  }
}
