import React from 'react';
import { DownloadIcon, SpinnerIcon } from '@axon/ui-core/icons';
import { Button } from '@axon/ui-core/components/ui/controls';
import { openUpdateDialog, useDesktopUpdateSelector } from '../desktopUpdate';
import { desktopUpdateHint, type UpdateHintView } from '../updateNotice';

function sameHint(a: UpdateHintView, b: UpdateHintView): boolean {
  return (
    a.visible === b.visible &&
    a.label === b.label &&
    a.detail === b.detail &&
    a.href === b.href &&
    a.tone === b.tone &&
    a.spinning === b.spinning
  );
}

/*
 * 侧栏底部的「新版本」入口。
 *
 * 消费宿主唯一的更新状态机，在原位随阶段切换为：
 * 新版本 -> 下载中 N% -> 校验中… -> 重启更新 -> 正在更新… / 更新失败。
 */
export const UpdateHint: React.FC = () => {
  const hint = useDesktopUpdateSelector(
    (view) => desktopUpdateHint(view.snapshot),
    sameHint,
  );

  if (!hint.visible) return null;
  return (
    <Button
      variant={hint.tone}
      size="md"
      aria-label={hint.detail}
      title={hint.detail}
      onClick={openUpdateDialog}
      className="shrink-0 tabular-nums"
    >
      {hint.spinning ? (
        <SpinnerIcon size={13} className="state-spinner" />
      ) : (
        <DownloadIcon size={13} />
      )}
      {hint.label}
    </Button>
  );
};
