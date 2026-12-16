import React from 'react';
import { LivingPortrait } from '@axon/ui-core/components/persona/LivingPortrait';
import { Button, Switch } from '@axon/ui-core/components/ui/controls';
import { Panel, StateDot, Text, ToggleField } from '@axon/ui-core/components/ui/surfaces';
import { ChevronRightIcon, MicrophoneIcon, SettingsIcon } from '@axon/ui-core/icons';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobilePartnerRowProps {
  personaName: string;
  personaRole?: string;
  personaReady: boolean;
  visuals: PersonaVisualBundle;
  /** 所在抽屉当前是否可见；离屏收起时关闭 L2 眨眼定时器以节省待机电量。 */
  active?: boolean;
  onClick: () => void;
}

/**
 * 导航抽屉底栏的克制伙伴入口行（与桌面端 SidebarPartnerRow 同源语义）。
 *
 * 未配置人格且无形象资产时自动隐藏，不制造空占位。
 */
export const MobilePartnerRow: React.FC<MobilePartnerRowProps> = ({
  personaName,
  personaRole = '',
  personaReady,
  visuals,
  active = true,
  onClick,
}) => {
  if (!personaReady && visuals.baseUrl === null) return null;
  const label = personaName.trim() || 'Axon';
  const role = personaRole.trim();

  return (
    <button
      type="button"
      className="w-full min-h-[48px] px-2.5 py-2 mb-2 rounded-xl bg-surface hairline border-border-hairline shadow-card flex items-center gap-2.5 text-left mobile-pressable"
      onClick={() => {
        triggerHaptic('selection');
        onClick();
      }}
    >
      <LivingPortrait
        visuals={visuals}
        name={label}
        size="sm"
        mood="idle"
        showStatusDot
        active={active}
      />
      <div className="min-w-0 flex-1">
        <Text size="sm" strong className="block truncate">
          {label}
        </Text>
        <Text tone="tertiary" size="micro" className="block truncate">
          {role.length > 0 ? role : '专属伙伴 · 形象与随身微岛'}
        </Text>
      </div>
      <ChevronRightIcon size={15} className="shrink-0 text-text-tertiary" />
    </button>
  );
};

export interface MobilePartnerSheetProps {
  open: boolean;
  onClose: () => void;
  personaName: string;
  personaRole: string;
  visuals: PersonaVisualBundle;
  isConnected: boolean;
  islandEnabled: boolean;
  onToggleIsland: (next: boolean) => void;
  onStartVoiceCall: () => void;
  onOpenPersonaSettings: () => void;
}

/** 移动端伙伴速览底单：展示 L2 活态头像、发起语音通话、随身微岛开关与直达人设设置。 */
export const MobilePartnerSheet: React.FC<MobilePartnerSheetProps> = ({
  open,
  onClose,
  personaName,
  personaRole,
  visuals,
  isConnected,
  islandEnabled,
  onToggleIsland,
  onStartVoiceCall,
  onOpenPersonaSettings,
}) => {
  const label = personaName.trim() || 'Axon';
  const role = personaRole.trim();
  const statusLabel = !isConnected
    ? '离线'
    : visuals.hasL2Overlays
      ? 'L2 活态在线'
      : '在线就绪';

  return (
    <MobileBottomSheet open={open} onClose={onClose} title="专属伙伴">
      <div className="space-y-3 pb-2">
        <div className="flex flex-col items-center gap-2 pt-1 text-center">
          <span className="p-1.5 rounded-full bg-surface shadow-lift hairline border-border inline-flex items-center justify-center">
            <LivingPortrait
              visuals={visuals}
              name={label}
              size="lg"
              mood={isConnected ? 'idle' : 'offline'}
              showStatusDot
              active={open}
            />
          </span>
          <div className="space-y-1">
            <div className="inline-flex items-center justify-center gap-1.5">
              <Text size="base" strong className="block">
                {label}
              </Text>
              <span className="inline-flex items-center gap-1 rounded-full bg-surface-sunken px-2 py-0.5 text-[11px] leading-[15px] font-medium text-text-secondary">
                <StateDot state={isConnected ? 'done' : 'idle'} />
                <span>{statusLabel}</span>
              </span>
            </div>
            <Text tone="secondary" size="xs" className="block">
              {role.length > 0 ? role : '你的专属工作区智能伙伴'}
            </Text>
          </div>
        </div>

        <Panel clip className="p-3.5">
          <ToggleField
            label="App 内随身微岛"
            description="静息时自动隐藏；通话最小化、后台任务推进或跨会话待确认时浮出顶栏下方"
            control={
              <Switch
                checked={islandEnabled}
                onChange={(next) => {
                  triggerHaptic('selection');
                  onToggleIsland(next);
                }}
                label="App 内随身微岛"
              />
            }
          />
        </Panel>

        <div className="grid grid-cols-2 gap-2">
          <Button
            variant="primary"
            size="md"
            className="min-h-[48px] mobile-pressable"
            disabled={!isConnected}
            onClick={() => {
              triggerHaptic('selection');
              onClose();
              onStartVoiceCall();
            }}
          >
            <MicrophoneIcon size={15} />
            语音通话
          </Button>
          <Button
            variant="outline"
            size="md"
            className="min-h-[48px] mobile-pressable"
            onClick={() => {
              triggerHaptic('selection');
              onClose();
              onOpenPersonaSettings();
            }}
          >
            <SettingsIcon size={15} />
            人设与形象
          </Button>
        </div>
      </div>
    </MobileBottomSheet>
  );
};
