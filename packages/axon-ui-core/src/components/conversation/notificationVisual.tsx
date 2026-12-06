/*
 * 通知的共享视觉：状态元数据与图标解析。
 *
 * 通知只进会话级通知坞，不再进正文时间线；这里只放坞与未来端侧共用的呈现规则。
 * 通知机制本身不认识任何具体 CLI：工具图标走注册表，新增工具只加一行。
 */

import React from 'react';
import { BellIcon, CheckIcon, ClockIcon, ToolIcon } from '../../icons';
import { ClaudeIcon, CodexIcon, OpenCodeIcon } from '../../toolBrandIcons';
import type { IconProps } from '../../icons';
import type { NotificationCell } from '../../conversation/transcript';
import { acquireImageUrl, type ImageHandle } from './imageSources';

export const NOTIFICATION_STATUS_META: Record<
  NotificationCell['status'],
  { label: string; tone: string; icon: React.ReactNode; bar: string }
> = {
  info: { label: '信息', tone: 'text-text-secondary', icon: <BellIcon size={14} />, bar: 'bg-border-strong' },
  running: { label: '进行中', tone: 'text-text-link', icon: <ClockIcon size={14} />, bar: 'bg-text-link' },
  success: { label: '成功', tone: 'text-ok-ink', icon: <CheckIcon size={14} />, bar: 'bg-ok' },
  warning: { label: '警告', tone: 'text-gold-ink', icon: <BellIcon size={14} />, bar: 'bg-gold' },
  error: { label: '失败', tone: 'text-danger', icon: <BellIcon size={14} />, bar: 'bg-danger' },
};

/** 只有 http/https 交给浏览器直接加载，其余协议一律不当图片。 */
const REMOTE_ICON = /^https?:\/\//i;

/** 图标值是否为图片来源：远程地址或本地绝对路径。 */
export function isNotificationImageIcon(icon: string): boolean {
  return (
    REMOTE_ICON.test(icon) ||
    /^[A-Za-z]:[\\/]/.test(icon) ||
    icon.startsWith('\\\\') ||
    (icon.startsWith('/') && icon.length > 1)
  );
}

/** 通用工具图标位：`tool/<名字>`，名字形态与协议校验保持一致。 */
const TOOL_ICON = /^tool\/([a-z0-9_-]{1,32})$/;

/**
 * 工具名到品牌图标的注册表。
 *
 * 这里只登记「名字 → 图形」，新增工具加一行即可；未登记的工具一律回退通用工具图标，
 * 渲染逻辑与协议都不必改。
 */
const TOOL_ICONS: Record<string, React.FC<IconProps>> = {
  claude: ClaudeIcon,
  codex: CodexIcon,
  opencode: OpenCodeIcon,
};

/**
 * 图片来源的兜底渲染：远程地址直接交给 img；本地路径走附件字节通道
 * （桌面为 IPC 数据地址，调试桥为字节路由），端侧读不到时自动退回枚举图标。
 */
const NotificationIconImage: React.FC<{
  icon: string;
  fallback: React.ReactNode;
  size: number;
}> = ({ icon, fallback, size }) => {
  const remote = REMOTE_ICON.test(icon);
  const [url, setUrl] = React.useState<string | null>(remote ? icon : null);
  const [failed, setFailed] = React.useState(false);
  React.useEffect(() => {
    if (remote) {
      setUrl(icon);
      setFailed(false);
      return;
    }
    let cancelled = false;
    let handle: ImageHandle | null = null;
    setFailed(false);
    void acquireImageUrl(icon)
      .then((acquired) => {
        if (cancelled) {
          acquired.release();
          return;
        }
        handle = acquired;
        setUrl(acquired.url);
      })
      .catch(() => {
        if (!cancelled) setFailed(true);
      });
    return () => {
      cancelled = true;
      handle?.release();
    };
  }, [icon, remote]);
  if (failed || url === null) return <>{fallback}</>;
  return (
    <img
      src={url}
      width={size}
      height={size}
      alt=""
      aria-hidden="true"
      loading="lazy"
      referrerPolicy="no-referrer"
      className="rounded-sm object-cover"
      onError={() => setFailed(true)}
    />
  );
};

export function notificationIcon(
  icon: string,
  fallback: React.ReactNode,
  size = 14,
): React.ReactNode {
  if (isNotificationImageIcon(icon)) {
    return <NotificationIconImage icon={icon} fallback={fallback} size={size} />;
  }
  const tool = TOOL_ICON.exec(icon)?.[1];
  if (tool !== undefined) {
    const Brand = TOOL_ICONS[tool];
    return Brand === undefined ? <ToolIcon size={size} /> : <Brand size={size} />;
  }
  switch (icon) {
    case 'check':
      return <CheckIcon size={size} />;
    case 'alert':
    case 'info':
      return <BellIcon size={size} />;
    case 'clock':
      return <ClockIcon size={size} />;
    default:
      return fallback;
  }
}
