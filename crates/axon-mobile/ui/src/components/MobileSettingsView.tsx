import React, { useEffect, useRef, useState } from 'react';
import type { ConnectionSnapshot } from '@axon/ui-core/connectionTypes';
import type { SettingsSection, ThemeId } from '@axon/ui-core/types';
import { SETTINGS_SECTIONS } from '@axon/ui-core/components/settings/settingsSections';
import { ChevronRightIcon } from '@axon/ui-core/icons';
import { HairlineStack, ListRow, Text } from '@axon/ui-core/components/ui/surfaces';
import type { MobileWindowClass } from '../layout/windowClass';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileSettingsDetail } from './MobileSettingsDetail';

export interface MobileSettingsViewProps {
  /** 窗口尺寸分级：expanded 下启用 Master-Detail 双栏布局。 */
  windowClass: MobileWindowClass;
  /** 写入远端配置后通知对话输入坞刷新模型与推理选项。 */
  onConfigChanged?: () => void;
  /** 当前主机连接快照。 */
  snapshot: ConnectionSnapshot | null;
  /** 打开主机切换弹出面板。 */
  onOpenHostSheet: () => void;
  /** 打开新增或配对主机页面。 */
  onOpenConnect: () => void;
  /** 当前界面主题。 */
  theme: ThemeId;
  /** 切换主题回调。 */
  onToggleTheme: () => void;
  /** 系统通知开关状态。 */
  notificationsEnabled: boolean;
  /** 切换系统通知开关。 */
  onToggleNotifications: () => void;
  /** 从外部直达指定设置子分区（如抽屉伙伴卡直达「人设」）。 */
  initialSection?: SettingsSection | null;
  /** 消费完外部直达分区后回调清空。 */
  onConsumeInitialSection?: () => void;
}

const SECTION_GROUPS: ReadonlyArray<{ title: string; ids: ReadonlyArray<SettingsSection> }> = [
  { title: '连接与运行', ids: ['connection', 'general', 'models', 'pricing', 'voice', 'location'] },
  { title: '路由与能力', ids: ['balancer', 'remote', 'memory', 'mcp', 'skills'] },
  { title: '人设与行为', ids: ['soul', 'agents'] },
  { title: '统计与客户端', ids: ['usage', 'system', 'about'] },
];

/** 移动端与平板设置页：Compact/Medium 走推入式单栏，Expanded 走左侧导航 + 右侧详情双栏。 */
export const MobileSettingsView: React.FC<MobileSettingsViewProps> = ({
  windowClass,
  onConfigChanged,
  snapshot,
  onOpenHostSheet,
  onOpenConnect,
  theme,
  onToggleTheme,
  notificationsEnabled,
  onToggleNotifications,
  initialSection = null,
  onConsumeInitialSection,
}) => {
  const [activeSection, setActiveSection] = useState<SettingsSection | null>(initialSection);
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [containerWidth, setContainerWidth] = useState<number | null>(null);

  useEffect(() => {
    if (initialSection === null) return;
    setActiveSection(initialSection);
    onConsumeInitialSection?.();
  }, [initialSection, onConsumeInitialSection]);

  useEffect(() => {
    const node = hostRef.current;
    if (node === null || typeof ResizeObserver === 'undefined') return undefined;
    const sync = (): void => setContainerWidth(node.getBoundingClientRect().width);
    sync();
    const observer = new ResizeObserver(sync);
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const splitMode = containerWidth === null ? windowClass === 'expanded' : containerWidth >= 680;
  const currentSection: SettingsSection = activeSection ?? 'connection';
  const detailCompact = splitMode
    ? containerWidth !== null && containerWidth - 232 < 560
    : windowClass === 'compact';
  const showList = splitMode || activeSection === null;
  const showDetail = splitMode || activeSection !== null;

  return (
    <div
      ref={hostRef}
      className={
        splitMode
          ? 'flex-1 min-h-0 flex flex-row bg-surface-sunken overflow-clip'
          : 'flex-1 min-h-0 flex flex-col bg-surface-sunken overflow-clip'
      }
    >
      {showList && (
        <nav
          aria-label="设置分区"
          className={
            splitMode
              ? 'w-[232px] shrink-0 h-full overflow-y-auto px-3 py-3.5 hairline-r border-border-hairline bg-surface-sunken'
              : 'flex-1 min-h-0 overflow-y-auto px-3.5 py-4 bg-surface-sunken'
          }
        >
          <div className="space-y-4">
            {SECTION_GROUPS.map((group) => (
              <section key={group.title} className="space-y-1.5">
                <Text tone="tertiary" size="micro" className="block px-1 font-medium">
                  {group.title}
                </Text>
                <HairlineStack className="bg-surface rounded-lg overflow-clip">
                  {group.ids.map((id) => {
                    const spec = SETTINGS_SECTIONS.find((item) => item.id === id);
                    if (spec === undefined) return null;
                    const Icon = spec.icon;
                    const selected = splitMode && currentSection === spec.id;
                    return (
                      <ListRow
                        key={spec.id}
                        selected={selected}
                        onClick={() => {
                          triggerHaptic('selection');
                          setActiveSection(spec.id);
                        }}
                        className={`${splitMode ? 'min-h-[44px]' : 'min-h-[54px]'} px-3 py-2 gap-3 mobile-pressable`}
                      >
                        <Icon size={16} className="shrink-0 text-text-secondary" />
                        <div className="min-w-0 flex-1">
                          <Text size="sm" strong={selected || !splitMode} className="block truncate">
                            {spec.label}
                          </Text>
                        </div>
                        {!splitMode && <ChevronRightIcon size={15} className="shrink-0 text-text-tertiary" />}
                      </ListRow>
                    );
                  })}
                </HairlineStack>
              </section>
            ))}
          </div>
        </nav>
      )}
      {showDetail && (
        <div className={splitMode ? 'flex-1 min-w-0 min-h-0 flex flex-col bg-surface' : 'flex-1 min-h-0 flex flex-col'}>
          <MobileSettingsDetail
            section={splitMode ? currentSection : (activeSection as SettingsSection)}
            windowClass={windowClass}
            compactContent={detailCompact}
            embedded={splitMode}
            onBack={() => setActiveSection(null)}
            onConfigChanged={onConfigChanged}
            snapshot={snapshot}
            onOpenHostSheet={onOpenHostSheet}
            onOpenConnect={onOpenConnect}
            theme={theme}
            onToggleTheme={onToggleTheme}
            notificationsEnabled={notificationsEnabled}
            onToggleNotifications={onToggleNotifications}
          />
        </div>
      )}
    </div>
  );
};
