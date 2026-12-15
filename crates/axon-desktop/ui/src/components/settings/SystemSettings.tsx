import React, { useCallback, useEffect, useState } from 'react';
import { Button, Switch } from '@axon/ui-core/components/ui/controls';
import { Banner, Panel, Text, ToggleField } from '@axon/ui-core/components/ui/surfaces';
import { ThemeCardPicker } from '@axon/ui-core/components/settings/ThemeCardPicker';
import * as ipc from '@axon/ui-core/ipc';
import { applyTheme } from '@axon/ui-core/theme';
import { AlertCircleIcon } from '@axon/ui-core/icons';
import type { IslandCapability, IslandPreferences, ThemeId } from '@axon/ui-core/types';
import { IslandSettingsSection } from './IslandSettingsSection';
import { ShortcutsDialog } from './ShortcutsDialog';

/*
 * 系统设置：只放桌面外壳自身的偏好，即「改了立刻生效、且与运行态无关」的开关。
 *
 * 运行态读数（后台服务状态、租约与排队、往返延迟、能力摘要）与连接档案都在
 * 设置 › 连接 分区，网关端口监听与配置目录这类本机实现细节不再出现在界面上；
 * 产品身份与发布渠道属于「关于」。
 */

function themeDisplayName(theme: ThemeId): string {
  if (theme === 'obsidian') return '黑曜石';
  return '纸白';
}

export const SystemSettings: React.FC = () => {
  const [notifications, setNotifications] = useState<boolean | null>(null);
  /** 快捷键速查弹窗是否打开。 */
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [theme, setTheme] = useState<ThemeId | null>(null);
  const [island, setIsland] = useState<IslandPreferences | null>(null);
  const [islandCapability, setIslandCapability] = useState<IslandCapability | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void ipc
      .desktopPreferences()
      .then((value) => {
        if (cancelled) return;
        setNotifications(value.notificationsEnabled);
        setTheme(value.theme);
        if (value.island !== undefined) setIsland(value.island);
        if (value.islandCapability !== undefined) setIslandCapability(value.islandCapability);
      })
      .catch((failure: unknown) => {
        if (cancelled) return;
        setError(failure instanceof Error ? failure.message : '读取系统设置失败');
      });

    let unlisten: (() => void) | null = null;
    void ipc
      .listenIslandPreferencesChanged((next) => {
        if (!cancelled) setIsland(next);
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

  const toggleNotifications = useCallback(async (next: boolean) => {
    setNotifications(next);
    setError(null);
    try {
      const saved = await ipc.desktopSetNotifications(next);
      setNotifications(saved.notificationsEnabled);
    } catch (failure: unknown) {
      setError(failure instanceof Error ? failure.message : '保存系统设置失败');
      // 写入失败就回到磁盘上的真实值，不能让开关停在未生效的状态上。
      try {
        const current = await ipc.desktopPreferences();
        setNotifications(current.notificationsEnabled);
      } catch {
        setNotifications(null);
      }
    }
  }, []);

  const chooseTheme = useCallback(async (next: ThemeId) => {
    // 先上屏再落盘：主题是纯外观，等待往返只会让切换显得迟钝。
    setTheme(next);
    applyTheme(next);
    setError(null);
    try {
      const saved = await ipc.desktopSetTheme(next);
      setTheme(saved.theme);
      applyTheme(saved.theme);
    } catch (failure: unknown) {
      setError(failure instanceof Error ? failure.message : '保存主题失败');
      // 写入失败回到磁盘上的真实主题，界面与服务端不能各说一套。
      try {
        const current = await ipc.desktopPreferences();
        setTheme(current.theme);
        applyTheme(current.theme);
      } catch {
        setTheme(null);
      }
    }
  }, []);

  return (
    <div className="space-y-3">
      {error !== null && (
        <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={`系统设置不可用：${error}`} />
      )}

      <Panel clip>
        <div className="px-3.5 py-3 hairline-b border-border-hairline">
          <div className="flex items-start justify-between gap-4">
            <div className="min-w-0 space-y-0.5">
              <Text size="sm">主题</Text>
              <Text tone="secondary" size="xs" className="block">
                {theme === null ? '读取中' : `当前使用${themeDisplayName(theme)}`}
              </Text>
            </div>
            <ThemeCardPicker value={theme} onChange={(next) => void chooseTheme(next)} />
          </div>
        </div>

        {/*
          快捷键速查：只读清单，点开是「有哪些键可按」，不做键位自定义。
          放在系统设置最前：它是外壳自身的操作约定，与下面的通知开关同一层级。
        */}
        <div className="flex items-center justify-between gap-3 px-3.5 py-3 hairline-b border-border-hairline">
          <div className="min-w-0 space-y-0.5">
            <Text size="sm">快捷键</Text>
            <Text tone="secondary" size="xs" className="block">
              查看当前支持的快捷键与输入操作
            </Text>
          </div>
          <Button variant="outline" size="sm" onClick={() => setShortcutsOpen(true)}>
            查看快捷键
          </Button>
        </div>
        <div className="px-3.5 py-3 hairline-b border-border-hairline">
          <ToggleField
            label="消息通知"
            description={
              islandCapability?.supported !== false && island?.enabled === true
                ? '已开启桌面灵动岛：后台消息改为灵动岛轻提示与提示音送达；关闭后不再提醒'
                : '轮次结束时发送系统通知，标题区分完成、失败与已中断；关闭后不再发送'
            }
            control={
              notifications === null ? (
                <Text tone="tertiary" size="xs">
                  读取中
                </Text>
              ) : (
                <Switch
                  checked={notifications}
                  onChange={(next) => void toggleNotifications(next)}
                  label="消息通知"
                />
              )
            }
          />
        </div>

        <ShortcutsDialog open={shortcutsOpen} onClose={() => setShortcutsOpen(false)} />
      </Panel>

      <IslandSettingsSection
        island={island}
        capability={islandCapability}
        onChange={setIsland}
        onError={setError}
      />
    </div>
  );
};
