import React, { useEffect, useState } from 'react';
import { ChevronDownIcon, MicrophoneIcon, SettingsIcon } from '@axon/ui-core/icons';
import * as ipc from '@axon/ui-core/ipc';
import { usePersonaProfile } from '@axon/ui-core/personaAssets';
import { LivingPortrait } from '@axon/ui-core/components/persona/LivingPortrait';
import { Dropdown, MenuItem, MenuSeparator } from '@axon/ui-core/components/ui/overlays';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import type { IslandCapability, IslandPreferences } from '@axon/ui-core/types';
import { ROW_ICON_COLUMN, ROW_STATE } from './SidebarRows';

/*
 * 侧栏伴侣入口行：紧邻底栏连接胶囊上方，与连接行、设置行严格共用同一侧栏栅格
 * （24px 图标列 + 8px 间距 + 32px 行高 + 14px 界面行字号）。
 *
 * 未配置人设且无形象资产时整行不渲染，不占高度；
 * 菜单统一复用全站唯一的 `Dropdown` + `MenuItem`（Portal 到 body 并自动窗口夹取）。
 */

interface SidebarPartnerRowProps {
  /** 打开设置页并定位到人设分区。 */
  onOpenPersonaSettings: () => void;
}

export const SidebarPartnerRow: React.FC<SidebarPartnerRowProps> = ({ onOpenPersonaSettings }) => {
  const persona = usePersonaProfile();
  const [island, setIsland] = useState<IslandPreferences | null>(null);
  const [capability, setCapability] = useState<IslandCapability | null>(null);

  useEffect(() => {
    let cancelled = false;
    void ipc
      .desktopPreferences()
      .then((prefs) => {
        if (cancelled) return;
        if (prefs.island !== undefined) setIsland(prefs.island);
        if (prefs.islandCapability !== undefined) setCapability(prefs.islandCapability);
      })
      .catch(() => undefined);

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

  if (!persona.ready && persona.visuals.baseUrl === null) {
    return null;
  }

  const name = persona.name || 'Axon';
  const islandSupported = capability?.supported !== false;
  const islandEnabled = island?.enabled === true;

  const toggleIsland = async (): Promise<void> => {
    if (!islandSupported || island === null) return;
    const next: IslandPreferences = { ...island, enabled: !island.enabled };
    setIsland(next);
    try {
      const saved = await ipc.desktopSetIslandPreferences(next);
      if (saved.island !== undefined) setIsland(saved.island);
    } catch {
      void ipc
        .desktopPreferences()
        .then((prefs) => {
          if (prefs.island !== undefined) setIsland(prefs.island);
        })
        .catch(() => undefined);
    }
  };

  const startVoiceCall = (): void => {
    // 尊重用户灵动岛总开关：关闭或不支持时回落主窗输入坞语音舞台，不违背偏好强开浮窗。
    if (!islandSupported || !islandEnabled) {
      window.dispatchEvent(new CustomEvent('axon:start-composer-voice'));
      return;
    }
    void ipc.islandTriggerWakeCall({ source: 'sidebar' });
  };

  return (
    <Dropdown
      className="w-full"
      align="start"
      placement="above"
      closeOnSelect
      menuClassName="min-w-[196px]"
      trigger={({ open, toggle }) => (
        <button
          type="button"
          onClick={toggle}
          aria-expanded={open}
          aria-haspopup="menu"
          aria-label={`伴侣入口：${name}`}
          className={`${ROW_STATE} hover:bg-hover active:bg-active w-full h-8 text-left select-none focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus`}
        >
          <span className={ROW_ICON_COLUMN}>
            <LivingPortrait visuals={persona.visuals} name={name} size="xs" mood="idle" showStatusDot />
          </span>
          <Text size="body" className="flex-1 min-w-0 leading-5 font-medium" truncate>
            {name}
          </Text>
          <ChevronDownIcon
            size={12}
            className={`shrink-0 text-text-tertiary transition-transform duration-150 ${
              open ? 'rotate-180' : ''
            }`}
          />
        </button>
      )}
    >
      {islandSupported && island !== null && (
        <MenuItem
          hint={islandEnabled ? '已开启' : '已关闭'}
          onSelect={() => void toggleIsland()}
        >
          {islandEnabled ? '隐藏灵动岛' : '显示灵动岛'}
        </MenuItem>
      )}
      <MenuItem icon={<MicrophoneIcon size={13} />} onSelect={startVoiceCall}>
        语音通话
      </MenuItem>
      <MenuSeparator />
      <MenuItem icon={<SettingsIcon size={13} />} onSelect={onOpenPersonaSettings}>
        人格设置
      </MenuItem>
    </Dropdown>
  );
};
