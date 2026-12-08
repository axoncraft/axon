import React, { useCallback, useEffect, useState } from 'react';
import { AlertCircleIcon, DownloadIcon, RefreshIcon } from '@axon/ui-core/icons';
import { AxonLogo } from '@axon/ui-core/icons';
import type { GithubInfo, SystemInfo } from '@axon/ui-core/types';
import * as ipc from '@axon/ui-core/ipc';
import {
  checkForUpdate,
  ensureUpdateChecked,
  openUpdateDialog,
  startUpdateDownload,
  useDesktopUpdate,
} from '../../desktopUpdate';
import { desktopStatusText } from '../../updateNotice';
import { BRAND_SLOGAN } from '@axon/ui-core/brand';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Banner, Panel, Text } from '@axon/ui-core/components/ui/surfaces';
import { UpdateProgressBar } from '@axon/ui-core/components/ui/UpdateProgressBar';

/*
 * 关于页：产品身份、版本事实、发布渠道入口与版本检测。
 *
 * 与侧栏底栏、更新弹窗共用 `desktopUpdate` 的同一份更新快照，
 * 在本页即可检测更新、查看下载进度或唤起重启更新确认。
 */

const ChannelLink: React.FC<{ label: string; url: string; onOpen: (url: string) => void }> = ({
  label,
  url,
  onOpen,
}) => (
  <button
    type="button"
    title={url}
    disabled={url.length === 0}
    onClick={() => onOpen(url)}
    className="text-row text-text-link transition-colors duration-100 hover:text-text-primary hover:underline disabled:text-text-tertiary disabled:cursor-not-allowed"
  >
    {label}
  </button>
);

export const SystemInfoSettings: React.FC = () => {
  const [info, setInfo] = useState<SystemInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const { snapshot, submitting, commandError } = useDesktopUpdate();

  const load = useCallback(async () => {
    try {
      setInfo(await ipc.systemInfo());
      setError(null);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '读取版本信息失败');
    }
  }, []);

  useEffect(() => {
    void load();
    ensureUpdateChecked();
  }, [load]);

  const openUrl = useCallback((url: string) => {
    void ipc
      .openExternalUrl(url)
      .then(() => setError(null))
      .catch((failure: unknown) =>
        setError(failure instanceof Error ? failure.message : `无法打开 ${url}`),
      );
  }, []);

  const github: GithubInfo | null = info?.github ?? null;
  const phase = snapshot?.phase ?? 'idle';
  const checking = phase === 'checking';
  const busy = phase === 'checking' || phase === 'downloading' || phase === 'verifying' || phase === 'installing';
  const canInAppUpdate = snapshot?.inAppSupported ?? snapshot?.managedInstall ?? false;
  const snapshotError = phase === 'error' && snapshot && snapshot.error.length > 0 ? snapshot.error : null;
  const failure = (commandError && commandError.length > 0 ? commandError : null) ?? snapshotError ?? error;
  const failureDetails =
    commandError === null && phase === 'error' && snapshot && snapshot.hint.length > 0
      ? [snapshot.hint]
      : undefined;
  const fallbackUrl = snapshot?.downloadUrl || snapshot?.releaseUrl || '';

  return (
    <div className="flex flex-1 flex-col items-center justify-center gap-6 pb-16 text-center">
      <div className="flex flex-col items-center gap-4">
        <AxonLogo size={44} />
        <div className="flex flex-col items-center gap-1.5">
          <span className="block text-heading-3 leading-6 font-medium text-text-primary">Axon</span>
          <p className="text-heading-4 leading-6 text-text-primary">{BRAND_SLOGAN}</p>
          <Text tone="secondary" size="xs" className="block">
            版本 {info?.app_version ?? snapshot?.currentVersion ?? '未知'}
            {github !== null ? ` · ${github.license}` : ''}
          </Text>
        </div>
      </div>

      <div className="flex flex-wrap items-center justify-center gap-x-4 gap-y-2">
        <ChannelLink
          label="项目主页"
          url={github?.repository_url ?? ''}
          onOpen={openUrl}
        />
        <ChannelLink label="发布说明" url={github?.releases_url ?? ''} onOpen={openUrl} />
        <ChannelLink label="问题反馈" url={github?.issues_url ?? ''} onOpen={openUrl} />
      </div>

      <div className="flex flex-col items-center gap-2.5 w-full max-w-[320px]">
        <div className="flex items-center justify-center gap-2">
          {phase === 'available' && canInAppUpdate ? (
            <Button
              variant="primary"
              size="md"
              disabled={submitting}
              onClick={() => void startUpdateDownload()}
            >
              <DownloadIcon size={13} />
              下载更新
            </Button>
          ) : phase === 'ready' ? (
            <Button variant="primary" size="md" onClick={openUpdateDialog}>
              <DownloadIcon size={13} />
              重启更新
            </Button>
          ) : phase === 'installing' ? (
            <Button variant="primary" size="md" disabled>
              正在更新…
            </Button>
          ) : phase === 'downloading' || phase === 'verifying' ? (
            <Button variant="outline" size="md" onClick={openUpdateDialog}>
              查看进度
            </Button>
          ) : phase === 'error' && snapshot?.failedOperation !== 'check' ? (
            <Button variant="primary" size="md" onClick={openUpdateDialog}>
              查看详情并重试
            </Button>
          ) : (
            <Button
              variant="primary"
              size="md"
              disabled={busy}
              onClick={() => void checkForUpdate(true)}
            >
              <RefreshIcon size={13} />
              {checking ? '检测中' : '检测更新'}
            </Button>
          )}
        </div>

        <Text tone="secondary" size="xs">
          {desktopStatusText(snapshot)}
        </Text>

        {phase === 'downloading' && snapshot !== null && (
          <Panel className="w-full p-3 text-left">
            <UpdateProgressBar
              downloadedBytes={snapshot.downloadedBytes}
              totalBytes={snapshot.totalBytes}
              percent={snapshot.percent}
              speedBps={snapshot.speedBps}
              stageLabel={snapshot.stageLabel}
            />
          </Panel>
        )}

        {(phase === 'available' || phase === 'error') && fallbackUrl.length > 0 && (
          <ChannelLink
            label={canInAppUpdate ? '在浏览器中打开发布页' : '前往下载'}
            url={fallbackUrl}
            onOpen={openUrl}
          />
        )}
      </div>

      {failure !== null && failure.length > 0 && (
        <Banner
          tone="danger"
          icon={<AlertCircleIcon size={13} />}
          title={failure}
          details={failureDetails}
        />
      )}
    </div>
  );
};
