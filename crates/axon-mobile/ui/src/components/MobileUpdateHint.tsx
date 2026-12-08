import React from 'react';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Banner, Panel, StateDot, Text } from '@axon/ui-core/components/ui/surfaces';
import { UpdateProgressBar, formatBytes } from '@axon/ui-core/components/ui/UpdateProgressBar';
import { AlertCircleIcon, DownloadIcon, SpinnerIcon } from '@axon/ui-core/icons';
import { MobileBottomSheet } from './MobileBottomSheet';
import { triggerHaptic } from '../layout/nativeBridge';
import {
  cancelMobileUpdateDownload,
  closeUpdatePrompt,
  installUpdate,
  isVersionSkipped,
  openUpdatePrompt,
  setPreferProxy,
  skipCurrentVersion,
  useMobileUpdate,
} from './mobileUpdate';

/*
 * 抽屉底部的「新版本」入口与全局唯一的底部确认/进度弹层。
 */

export interface MobileUpdateHintProps {
  /** 窄栏形态：只放图标与角标，不显示版本号。 */
  compact?: boolean;
}

/** 全局唯一的更新确认与进度弹层：独立挂载在工作台顶层，避免重复挂载与跳过隐藏失效。 */
export const MobileUpdatePrompt: React.FC = () => {
  const {
    result,
    phase,
    error,
    acting,
    cancelling,
    promptOpen,
    downloadedBytes,
    totalBytes,
    percent,
    speedBps,
    source,
    preferProxy,
  } = useMobileUpdate();
  if (result === null || !promptOpen) return null;
  const latest = result.latest.replace(/^v/, '');
  const sizeBytes = totalBytes > 0 ? totalBytes : (result.asset_size ?? 0);
  const busy =
    phase === 'downloading' || phase === 'verifying' || phase === 'installing' || cancelling;

  return (
    <MobileBottomSheet open={promptOpen} onClose={closeUpdatePrompt} title={`发现新版本 ${latest}`}>
      <div className="space-y-3 pb-2">
        <div className="flex items-center justify-between gap-2">
          <Text size="sm" tone="secondary">
            当前版本 {result.current} -&gt; {latest}
          </Text>
          {sizeBytes > 0 && (
            <Text size="xs" tone="tertiary" className="tabular-nums">
              {formatBytes(sizeBytes)}
            </Text>
          )}
        </div>

        {(result.release_notes ?? '').length > 0 && (
          <div className="max-h-36 overflow-y-auto scroll-visible rounded-sm bg-surface-sunken p-2.5 text-xs text-text-secondary whitespace-pre-wrap leading-5">
            {result.release_notes}
          </div>
        )}

        {phase === 'downloading' && (
          <Panel className="p-3 space-y-1.5">
            <UpdateProgressBar
              downloadedBytes={downloadedBytes}
              totalBytes={sizeBytes}
              percent={percent}
              speedBps={speedBps}
              stageLabel={
                cancelling
                  ? '正在取消下载…'
                  : source === 'proxy'
                    ? '正在经主机代理下载…'
                    : '正在直连下载安装包…'
              }
            />
          </Panel>
        )}

        {(phase === 'verifying' || phase === 'installing') && acting !== null && (
          <Panel className="p-3 flex items-center gap-2">
            <StateDot state="ongoing" tone="accent" />
            <Text size="sm" tone="secondary">
              {acting}
            </Text>
          </Panel>
        )}

        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
        )}

        {phase === 'downloading' ? (
          <div className="space-y-2">
            <Button
              variant="primary"
              className="w-full min-h-[48px]"
              onClick={closeUpdatePrompt}
            >
              后台下载
            </Button>
            <Button
              variant="danger"
              className="w-full min-h-[44px]"
              disabled={cancelling}
              onClick={() => void cancelMobileUpdateDownload()}
            >
              {cancelling ? '正在取消…' : '取消下载'}
            </Button>
          </div>
        ) : phase === 'waiting_permission' ? (
          <div className="space-y-2">
            <Button
              variant="primary"
              className="w-full min-h-[48px]"
              disabled={cancelling}
              onClick={() => void installUpdate()}
            >
              已开启权限，继续安装
            </Button>
            <Button
              variant="ghost"
              className="w-full min-h-[44px]"
              onClick={closeUpdatePrompt}
            >
              稍后
            </Button>
          </div>
        ) : (
          <div className="space-y-2">
            <Button
              variant="primary"
              className="w-full min-h-[48px]"
              disabled={busy}
              onClick={() => void installUpdate(preferProxy)}
            >
              {cancelling
                ? '正在取消…'
                : phase === 'ready'
                  ? '安装新版本'
                  : '立即更新'}
            </Button>
            {result.proxy_available === true && phase !== 'ready' && (
              <Button
                variant="outline"
                className="w-full min-h-[44px]"
                disabled={busy}
                onClick={() => {
                  setPreferProxy(true);
                  void installUpdate(true);
                }}
              >
                经主机代理下载并安装
              </Button>
            )}
            <div className="flex items-center gap-2">
              {phase !== 'ready' && (
                <Button
                  variant="ghost"
                  className="flex-1 min-h-[44px]"
                  disabled={busy}
                  onClick={skipCurrentVersion}
                >
                  跳过此版本
                </Button>
              )}
              <Button
                variant="ghost"
                className="flex-1 min-h-[44px]"
                onClick={closeUpdatePrompt}
              >
                稍后
              </Button>
            </div>
          </div>
        )}
      </div>
    </MobileBottomSheet>
  );
};

/** 抽屉与窄栏共用的「新版本」入口。 */
export const MobileUpdateHint: React.FC<MobileUpdateHintProps> = ({ compact = false }) => {
  const { result, phase, percent, acting, cancelling, skippedVersion } = useMobileUpdate();
  const skipped = isVersionSkipped(result, skippedVersion);
  const busy =
    phase === 'downloading' || phase === 'verifying' || phase === 'installing' || cancelling;
  if (
    result === null ||
    !result.update_available ||
    (result.download_url.length === 0 && result.proxy_available !== true) ||
    (skipped && !busy && phase !== 'ready' && phase !== 'waiting_permission')
  ) {
    return null;
  }
  const latest = result.latest.replace(/^v/, '');
  const open = (): void => {
    triggerHaptic('selection');
    openUpdatePrompt();
  };

  let label = `新版本 ${latest}`;
  if (cancelling) label = '取消中…';
  else if (phase === 'downloading') label = `下载中 ${percent}%`;
  else if (phase === 'verifying') label = '校验中…';
  else if (phase === 'ready') label = '点击安装';
  else if (phase === 'waiting_permission') label = '待授权安装';
  else if (acting !== null) label = acting;

  if (compact) {
    return (
      <IconButton
        label={label}
        className="relative min-w-[44px] min-h-[44px] mobile-pressable"
        onClick={open}
      >
        {busy ? <SpinnerIcon size={18} className="state-spinner" /> : <DownloadIcon size={18} />}
        <span className="absolute top-1.5 right-1.5 w-2 h-2 rounded-full bg-primary" />
      </IconButton>
    );
  }

  return (
    <Button
      variant={phase === 'ready' ? 'primary' : 'outline'}
      size="sm"
      className="w-full min-h-[44px] mb-1.5 mobile-pressable tabular-nums"
      onClick={open}
    >
      {busy ? <SpinnerIcon size={15} className="state-spinner" /> : <DownloadIcon size={15} />}
      {label}
    </Button>
  );
};
