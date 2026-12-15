import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Button,
  SegmentedControl,
  Switch,
  Textarea,
  type SegmentedOption,
} from '@axon/ui-core/components/ui/controls';
import { Select, type SelectOption } from '@axon/ui-core/components/ui/overlays';
import { Banner, Panel, Text, ToggleField } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon } from '@axon/ui-core/icons';
import * as ipc from '@axon/ui-core/ipc';
import type { IslandWakeStatusPayload } from '@axon/ui-core/ipcPreferences';
import {
  ISLAND_SOUND_OPTIONS,
  normalizeIslandSound,
  playIslandCue,
} from '@axon/ui-core/speech/islandCueAudio';
import { openMicrophoneSettings } from '@axon/ui-core/speech/voicePermission';
import { formatWakeWordsText, parseWakeWordsText } from '@axon/ui-core/speech/wakeWord';
import type {
  IslandCapability,
  IslandEdge,
  IslandNotificationSound,
  IslandPreferences,
} from '@axon/ui-core/types';

/*
 * 设置 › 系统设置中的「桌面灵动岛」与「语音唤醒通话」分区。
 *
 * 生动度固定为 L2 并随形象资产自动无感降级，不在此暴露档位开关。
 * 唤醒词按行编辑（一行一个），失焦或按 Ctrl+Enter 时去空行去重并原子写回客户端状态。
 */

const EDGE_OPTIONS: readonly SegmentedOption<IslandEdge>[] = [
  { value: 'top', label: '上' },
  { value: 'bottom', label: '下' },
  { value: 'left', label: '左' },
  { value: 'right', label: '右' },
];

const SOUND_SELECT_OPTIONS: SelectOption[] = ISLAND_SOUND_OPTIONS.map((item) => ({
  value: item.value,
  label: item.label,
}));

export interface IslandSettingsSectionProps {
  /** 灵动岛与唤醒词当前持久化偏好。 */
  island: IslandPreferences | null;
  /** 当前平台的独立浮窗支持结论。 */
  capability: IslandCapability | null;
  /** 回写保存后的偏好快照。 */
  onChange: (next: IslandPreferences) => void;
  /** 写盘失败回执。 */
  onError: (message: string | null) => void;
}

export const IslandSettingsSection: React.FC<IslandSettingsSectionProps> = ({
  island,
  capability,
  onChange,
  onError,
}) => {
  const [draftWakeWords, setDraftWakeWords] = useState('');
  const [testingWake, setTestingWake] = useState(false);
  const [testingNotice, setTestingNotice] = useState(false);
  const [wakeStatus, setWakeStatus] = useState<IslandWakeStatusPayload | null>(null);
  const latestIslandRef = useRef<IslandPreferences | null>(island);
  latestIslandRef.current = island;

  useEffect(() => {
    if (island !== null) {
      setDraftWakeWords(formatWakeWordsText(island.wakeWords));
    }
  }, [island]);

  useEffect(() => {
    let cancelled = false;
    void ipc
      .islandGetWakeStatus()
      .then((status) => {
        if (!cancelled) setWakeStatus(status);
      })
      .catch(() => undefined);
    let unlisten: (() => void) | null = null;
    void ipc
      .listenIslandWakeStatus((next) => {
        if (!cancelled) setWakeStatus(next);
      })
      .then((dispose) => {
        if (cancelled) dispose();
        else unlisten = dispose;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  const persist = useCallback(
    async (patch: Partial<IslandPreferences>) => {
      const base = latestIslandRef.current;
      if (base === null) return;
      const optimistic: IslandPreferences = { ...base, ...patch };
      latestIslandRef.current = optimistic;
      onChange(optimistic);
      onError(null);
      try {
        const saved = await ipc.desktopSetIslandPreferences(optimistic);
        if (saved.island !== undefined) {
          latestIslandRef.current = saved.island;
          onChange(saved.island);
        }
      } catch (failure: unknown) {
        onError(failure instanceof Error ? failure.message : '保存灵动岛设置失败');
        try {
          const current = await ipc.desktopPreferences();
          if (current.island !== undefined) {
            latestIslandRef.current = current.island;
            onChange(current.island);
          }
        } catch {
          // 忽略二次读取错误。
        }
      }
    },
    [onChange, onError],
  );

  const resetPosition = useCallback(async () => {
    onError(null);
    try {
      const saved = await ipc.desktopResetIslandPosition();
      if (saved.island !== undefined) onChange(saved.island);
    } catch (failure: unknown) {
      onError(failure instanceof Error ? failure.message : '重置灵动岛位置失败');
    }
  }, [onChange, onError]);

  const commitWakeWords = useCallback(() => {
    if (island === null) return;
    const normalized = parseWakeWordsText(draftWakeWords);
    setDraftWakeWords(formatWakeWordsText(normalized));
    const unchanged =
      normalized.length === island.wakeWords.length &&
      normalized.every((word, idx) => word === island.wakeWords[idx]);
    if (!unchanged) {
      void persist({ wakeWords: normalized });
    }
  }, [draftWakeWords, island, persist]);

  const triggerTestWake = useCallback(async () => {
    setTestingWake(true);
    onError(null);
    try {
      const words = parseWakeWordsText(draftWakeWords);
      await ipc.islandTriggerWakeCall({
        wakeWord: words[0] ?? '知微',
        source: 'settings-test',
      });
    } catch (failure: unknown) {
      onError(failure instanceof Error ? failure.message : '试唤灵动岛通话失败');
    } finally {
      setTestingWake(false);
    }
  }, [draftWakeWords, onError]);

  const currentSound: IslandNotificationSound = normalizeIslandSound(island?.notificationSound);

  const chooseNotificationSound = useCallback(
    (nextRaw: string) => {
      const next = normalizeIslandSound(nextRaw);
      void persist({ notificationSound: next });
      if (next !== 'off') {
        void playIslandCue(next, 'ok', { bypassThrottle: true });
      }
    },
    [persist],
  );

  const previewNotification = useCallback(async () => {
    setTestingNotice(true);
    onError(null);
    try {
      if (currentSound !== 'off') {
        void playIslandCue(currentSound, 'ok', { bypassThrottle: true });
      }
      await ipc.islandTestNotification({
        title: '灵动岛消息提醒',
        body: '后台任务完成或需要确认时，将在此以微动画与提示音轻柔送达。',
        tone: 'ok',
        silent: true,
      });
    } catch (failure: unknown) {
      onError(failure instanceof Error ? failure.message : '预览灵动岛消息失败');
    } finally {
      setTestingNotice(false);
    }
  }, [currentSound, onError]);

  const supported = capability?.supported !== false;
  const controlsDisabled = !supported || island === null || !island.enabled;
  const wordCount = parseWakeWordsText(draftWakeWords).length;

  return (
    <div className="space-y-3">
      {!supported && capability?.reason && (
        <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={capability.reason} />
      )}

      <Panel clip>
        <div className="px-3.5 py-3 hairline-b border-border-hairline">
          <ToggleField
            label="桌面灵动岛"
            description="独立置顶浮窗，主窗口收进托盘后仍常驻桌面"
            control={
              island === null ? (
                <Text tone="tertiary" size="xs">
                  读取中
                </Text>
              ) : (
                <Switch
                  checked={supported && island.enabled}
                  disabled={!supported}
                  onChange={(next) => void persist({ enabled: next })}
                  label="桌面灵动岛"
                />
              )
            }
          />
        </div>

        <div className="flex items-center justify-between gap-3 px-3.5 py-3 hairline-b border-border-hairline">
          <div className="min-w-0 space-y-0.5">
            <Text size="sm">停靠位置</Text>
            <Text tone="secondary" size="xs" className="block">
              停靠左右边缘时自动切换为竖向窄条
            </Text>
          </div>
          <SegmentedControl<IslandEdge>
            label="停靠位置"
            options={EDGE_OPTIONS.map((item) => ({ ...item, disabled: controlsDisabled }))}
            value={island?.edge ?? 'top'}
            onChange={(edge) => void persist({ edge })}
          />
        </div>

        <div className="flex items-center justify-between gap-3 px-3.5 py-3 hairline-b border-border-hairline">
          <div className="min-w-0 space-y-0.5">
            <Text size="sm">允许拖拽移动</Text>
            <Text tone="secondary" size="xs" className="block">
              拖动灵动岛自动磁吸到最近边缘，双击胶囊复位居中
            </Text>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <Button
              variant="outline"
              size="sm"
              disabled={controlsDisabled}
              onClick={() => void resetPosition()}
            >
              居中
            </Button>
            <Switch
              checked={island?.draggable ?? true}
              disabled={controlsDisabled}
              onChange={(next) => void persist({ draggable: next })}
              label="允许拖拽移动"
            />
          </div>
        </div>

        <div className="px-3.5 py-3 hairline-b border-border-hairline">
          <ToggleField
            label="贴边自动隐身"
            description="待机时极限吸边几乎不可见，鼠标移入感应区即刻恢复待命，移开自动隐身"
            control={
              <Switch
                checked={island?.autoSleep ?? false}
                disabled={controlsDisabled}
                onChange={(next) => void persist({ autoSleep: next })}
                label="贴边自动隐身"
              />
            }
          />
        </div>

        <div className="flex items-center justify-between gap-3 px-3.5 py-3 hairline-b border-border-hairline">
          <div className="min-w-0 space-y-0.5">
            <Text size="sm">消息提示音</Text>
            <Text tone="secondary" size="xs" className="block">
              开启灵动岛时接管系统消息，到达时伴随微动画与提示音
            </Text>
          </div>
          <div className="flex shrink-0 items-center gap-2">
            <Select
              label="灵动岛消息提示音"
              value={currentSound}
              options={SOUND_SELECT_OPTIONS}
              disabled={controlsDisabled}
              onChange={chooseNotificationSound}
              className="w-[140px]"
            />
            <Button
              variant="outline"
              size="sm"
              disabled={controlsDisabled || testingNotice}
              onClick={() => void previewNotification()}
            >
              {testingNotice ? '预览中' : '试听'}
            </Button>
          </div>
        </div>

        <div className="px-3.5 py-3 hairline-b border-border-hairline space-y-2">
          <ToggleField
            label="语音唤醒通话"
            description="识别到唤醒词后自动展开灵动岛并接通语音通话"
            control={
              <Switch
                checked={island?.wakeWordEnabled ?? false}
                disabled={controlsDisabled}
                onChange={(next) => {
                  const normalized = parseWakeWordsText(draftWakeWords);
                  setDraftWakeWords(formatWakeWordsText(normalized));
                  void persist({ wakeWords: normalized, wakeWordEnabled: next });
                }}
                label="语音唤醒通话"
              />
            }
          />
          {supported && island?.enabled === true && island.wakeWordEnabled && wakeStatus !== null && (
            <div className="flex items-center justify-between gap-2 rounded-sm bg-surface-sunken hairline border-border-hairline px-2.5 py-1.5">
              <div className="flex min-w-0 items-center gap-2">
                <span
                  aria-hidden="true"
                  className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                    wakeStatus.state === 'listening'
                      ? 'bg-ok'
                      : wakeStatus.state === 'denied' || wakeStatus.state === 'unavailable'
                        ? 'bg-danger'
                        : 'bg-state-idle'
                  }`}
                />
                <Text
                  size="xs"
                  tone={
                    wakeStatus.state === 'denied' || wakeStatus.state === 'unavailable'
                      ? 'danger'
                      : 'secondary'
                  }
                  truncate
                >
                  {wakeStatus.detail}
                </Text>
              </div>
              {wakeStatus.state === 'denied' && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => void openMicrophoneSettings().catch(() => undefined)}
                >
                  麦克风设置
                </Button>
              )}
              {wakeStatus.state === 'unavailable' && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() =>
                    window.dispatchEvent(
                      new CustomEvent('axon:open-settings-section', { detail: 'voice' }),
                    )
                  }
                >
                  前往语音设置
                </Button>
              )}
            </div>
          )}
        </div>

        <div className="px-3.5 py-3 space-y-2">
          <div className="flex items-center justify-between gap-3">
            <div className="min-w-0 space-y-0.5">
              <Text size="sm">唤醒词</Text>
              <Text tone="secondary" size="xs" className="block">
                一行一个（当前 {wordCount} 个）
              </Text>
            </div>
            <Button
              variant="outline"
              size="sm"
              disabled={!supported || testingWake}
              onClick={() => void triggerTestWake()}
            >
              {testingWake ? '正在唤起' : '试唤通话'}
            </Button>
          </div>

          <Textarea
            rows={3}
            aria-label="唤醒词（每行一个）"
            disabled={!supported || island === null}
            value={draftWakeWords}
            placeholder={'知微\n小知'}
            onChange={(event) => setDraftWakeWords(event.target.value)}
            onBlur={commitWakeWords}
            onKeyDown={(event) => {
              if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
                event.preventDefault();
                commitWakeWords();
              }
            }}
          />
        </div>
      </Panel>
    </div>
  );
};
