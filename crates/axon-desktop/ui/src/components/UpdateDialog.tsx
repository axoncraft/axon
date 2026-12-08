import React, { useCallback, useEffect, useState } from 'react';
import * as ipc from '@axon/ui-core/ipc';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Dialog, type DialogAction } from '@axon/ui-core/components/ui/modal';
import { Banner, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { UpdateProgressBar, formatBytes } from '@axon/ui-core/components/ui/UpdateProgressBar';
import { AlertCircleIcon } from '@axon/ui-core/icons';
import {
  cancelUpdateDownload,
  checkForUpdate,
  closeUpdateDialog,
  installUpdateAndRestart,
  startUpdateDownload,
  useDesktopUpdate,
  useDesktopUpdateSelector,
} from '../desktopUpdate';

const UpdateDialogBody: React.FC<{ dialogOpen: boolean }> = ({ dialogOpen }) => {
  const { snapshot, readiness, probingReadiness, submitting, commandError } = useDesktopUpdate();
  const [openError, setOpenError] = useState<string | null>(null);

  useEffect(() => {
    if (!dialogOpen) {
      setOpenError(null);
    }
  }, [dialogOpen]);

  const openFallback = useCallback((url: string) => {
    if (url.length === 0) return;
    void ipc
      .openExternalUrl(url)
      .then(() => setOpenError(null))
      .catch((failure: unknown) => {
        setOpenError(failure instanceof Error ? failure.message : '无法打开外部下载页');
      });
  }, []);

  if (snapshot === null) return null;

  const fallbackHref = snapshot.downloadUrl || snapshot.releaseUrl;
  const activeCount =
    (readiness?.interactionsProcessing ?? 0) + (readiness?.interactionsPending ?? 0);
  const rawFailure = commandError ?? openError;
  const showCommandBanner =
    rawFailure !== null &&
    rawFailure.length > 0 &&
    !(snapshot.phase === 'error' && rawFailure === snapshot.error);
  const canInAppUpdate = snapshot.inAppSupported ?? snapshot.managedInstall;
  const showTargetRelease = snapshot.phase !== 'idle' && snapshot.phase !== 'checking';

  let title = '版本更新';
  let primary: DialogAction | undefined;
  let secondary: (DialogAction & { danger?: boolean }) | undefined;
  let hint: string | undefined;

  switch (snapshot.phase) {
    case 'checking':
      title = '正在检测更新';
      primary = {
        label: '正在检测更新…',
        busy: true,
        busyLabel: '正在检测更新…',
        onClick: () => undefined,
      };
      secondary = {
        label: '关闭',
        onClick: closeUpdateDialog,
      };
      hint = '正在连接 GitHub 获取最新发布信息';
      break;

    case 'available':
      title = `发现新版本 ${snapshot.targetVersion}`;
      if (canInAppUpdate) {
        primary = {
          label: '立即更新',
          busy: submitting,
          busyLabel: '正在准备下载…',
          onClick: () => void startUpdateDownload(),
        };
        secondary = {
          label: '稍后',
          disabled: submitting,
          onClick: closeUpdateDialog,
        };
        hint = snapshot.totalBytes > 0 ? `更新包大小约 ${formatBytes(snapshot.totalBytes)}` : undefined;
      } else {
        primary = {
          label: '前往下载',
          disabled: fallbackHref.length === 0,
          onClick: () => openFallback(fallbackHref),
        };
        secondary = {
          label: '稍后',
          onClick: closeUpdateDialog,
        };
        hint = snapshot.managedInstall
          ? '本次发布缺少当前平台的完整应用内更新包，请前往发布页下载'
          : '当前为非受管运行模式，请前往发布页获取安装包';
      }
      break;

    case 'downloading':
      title = `正在下载 ${snapshot.targetVersion}`;
      primary = {
        label: '后台下载',
        onClick: closeUpdateDialog,
      };
      secondary = {
        label: '取消下载',
        danger: true,
        disabled: submitting,
        onClick: () => void cancelUpdateDownload(),
      };
      hint = '关闭窗口后仍将在后台继续下载，可随时断点续传';
      break;

    case 'verifying':
      title = `正在预装 ${snapshot.targetVersion}`;
      primary = {
        label: '后台等待',
        onClick: closeUpdateDialog,
      };
      hint = '正在校验 SHA-256 并解压至受管版本目录';
      break;

    case 'ready':
      title = `新版本 ${snapshot.targetVersion} 已准备就绪`;
      primary = {
        label: readiness?.activeTasks ? '停止任务并重启更新' : '立即重启更新',
        busy: probingReadiness || submitting,
        busyLabel: submitting ? '正在切换版本并重启…' : '正在检查任务状态…',
        onClick: () => void installUpdateAndRestart(Boolean(readiness?.activeTasks)),
      };
      secondary = {
        label: '稍后',
        disabled: submitting,
        onClick: closeUpdateDialog,
      };
      hint = '更新将同步升级命令行、后台服务与桌面工作台';
      break;

    case 'installing':
      title = '正在切换版本并重启';
      hint = '请稍候，旧进程退出后将自动拉起新版桌面工作台';
      break;

    case 'error':
      title = '更新未能完成';
      if (snapshot.failedOperation === 'check') {
        primary = {
          label: '重新检测',
          onClick: () => void checkForUpdate(true),
        };
      } else if (snapshot.failedOperation === 'install') {
        primary = {
          label: readiness?.activeTasks ? '停止任务并重试更新' : '重试重启更新',
          busy: probingReadiness || submitting,
          busyLabel: submitting ? '正在重试重启更新…' : '正在检查任务状态…',
          onClick: () => void installUpdateAndRestart(Boolean(readiness?.activeTasks)),
        };
      } else if (canInAppUpdate) {
        primary = {
          label: '重试下载',
          busy: submitting,
          busyLabel: '正在准备下载…',
          onClick: () => void startUpdateDownload(),
        };
      }
      if (fallbackHref.length > 0) {
        secondary = {
          label: '前往发布页',
          disabled: submitting,
          onClick: () => openFallback(fallbackHref),
        };
      }
      break;

    default:
      title = '已是最新版本';
      primary = {
        label: '检查更新',
        onClick: () => void checkForUpdate(true),
      };
      secondary = {
        label: '关闭',
        onClick: closeUpdateDialog,
      };
      break;
  }

  return (
    <Dialog
      open={dialogOpen}
      onClose={closeUpdateDialog}
      title={title}
      size="md"
      primary={primary}
      secondary={secondary}
      hint={hint}
    >
      <div className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <Text size="sm" tone="secondary">
            当前版本 {snapshot.currentVersion}
            {showTargetRelease && snapshot.targetVersion.length > 0
              ? ` -> 目标版本 ${snapshot.targetVersion}`
              : ''}
          </Text>
          {showTargetRelease && snapshot.totalBytes > 0 && (
            <Text size="xs" tone="tertiary" className="tabular-nums">
              {formatBytes(snapshot.totalBytes)}
            </Text>
          )}
        </div>

        {snapshot.phase === 'downloading' && (
          <Panel className="p-3">
            <UpdateProgressBar
              downloadedBytes={snapshot.downloadedBytes}
              totalBytes={snapshot.totalBytes}
              percent={snapshot.percent}
              speedBps={snapshot.speedBps}
              stageLabel={snapshot.stageLabel}
            />
          </Panel>
        )}

        {(snapshot.phase === 'verifying' || snapshot.phase === 'installing') && (
          <Panel className="p-3 flex items-center gap-2.5">
            <StateDot state="ongoing" tone="accent" />
            <Text size="sm" tone="secondary">
              {snapshot.stageLabel}
            </Text>
          </Panel>
        )}

        {(snapshot.phase === 'ready' ||
          (snapshot.phase === 'error' && snapshot.failedOperation === 'install')) &&
          readiness?.activeTasks === true && (
            <Panel className="p-3 flex items-start gap-2.5">
              <StateDot state="warning" className="mt-1" />
              <div className="space-y-0.5 min-w-0">
                <Text size="sm" strong tone="warning" className="block">
                  检测到 {activeCount} 个正在处理或排队的后台任务
                </Text>
                <Text size="xs" tone="secondary" className="block">
                  立即重启更新将重启后台服务，建议等待任务收口或确认后再停止并更新。
                </Text>
              </div>
            </Panel>
          )}

        {snapshot.phase === 'error' && (
          <div className="space-y-2">
            <Banner
              tone="danger"
              icon={<AlertCircleIcon size={14} />}
              title={snapshot.error || '更新过程中发生异常'}
              details={snapshot.hint.length > 0 ? [snapshot.hint] : undefined}
            />
            {snapshot.technicalDetails.length > 0 && (
              <details className="text-xs text-text-tertiary">
                <summary className="cursor-pointer select-none hover:text-text-secondary">
                  查看技术详情
                </summary>
                <pre className="mt-1.5 p-2 rounded-sm bg-surface-sunken text-code font-mono whitespace-pre-wrap break-all">
                  {snapshot.technicalDetails}
                </pre>
              </details>
            )}
          </div>
        )}

        {showCommandBanner && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={rawFailure} />
        )}

        {showTargetRelease && snapshot.releaseNotes.length > 0 && (
          <div className="space-y-1.5">
            <Text size="xs" tone="tertiary" strong className="block">
              更新说明
            </Text>
            <div className="max-h-48 overflow-y-auto scroll-visible rounded-sm bg-surface-sunken p-3 text-xs text-text-secondary whitespace-pre-wrap leading-5">
              {snapshot.releaseNotes}
            </div>
          </div>
        )}

        {snapshot.phase === 'available' && canInAppUpdate && fallbackHref.length > 0 && (
          <div className="flex justify-end">
            <Button variant="ghost" size="sm" onClick={() => openFallback(fallbackHref)}>
              在浏览器中打开发布页
            </Button>
          </div>
        )}
      </div>
    </Dialog>
  );
};

/**
 * 桌面端应用内更新详情、后台下载进度与重启确认弹窗。
 *
 * 关闭且退场完成后卸载主体，避免后台下载的高频进度事件在关闭态反复重建弹窗树。
 */
export const UpdateDialog: React.FC = () => {
  const { dialogOpen, hasSnapshot } = useDesktopUpdateSelector(
    (view) => ({
      dialogOpen: view.dialogOpen,
      hasSnapshot: view.snapshot !== null,
    }),
    (a, b) => a.dialogOpen === b.dialogOpen && a.hasSnapshot === b.hasSnapshot,
  );
  const [mounted, setMounted] = useState(dialogOpen);

  useEffect(() => {
    if (dialogOpen) {
      setMounted(true);
      return undefined;
    }
    const timer = window.setTimeout(() => setMounted(false), 160);
    return () => window.clearTimeout(timer);
  }, [dialogOpen]);

  if (!mounted || !hasSnapshot) return null;
  return <UpdateDialogBody dialogOpen={dialogOpen} />;
};
