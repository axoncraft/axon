import React, { useCallback, useEffect, useRef, useState } from 'react';
import type { ConnectionFact } from '@axon/ui-core/connectionState';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import {
  cronJobSelection,
  cronSessionSelection,
  goalSessionSelection,
} from '@axon/ui-core/sessionOpening';
import type { CronJob, ThemeId, WorkspaceItem } from '@axon/ui-core/types';
import { AutomationPage } from '@axon/ui-core/components/AutomationPage';
import {
  GoalsPage,
  type GoalDetailRenderProps,
  type GoalSessionTarget,
} from '@axon/ui-core/components/goals/GoalsPage';
import { MemoryPage } from '@axon/ui-core/components/MemoryPage';
import { UsageStatistics } from '@axon/ui-core/components/usage/UsageStatistics';
import { registerBackHandler } from '../layout/nativeBridge';
import type { MobileWindowClass } from '../layout/windowClass';
import { MobileConversationView, type MobileConversationMeta } from './MobileConversationView';
import type { MobileNavSection } from './MobileNavDrawer';
import { MobileSettingsView } from './MobileSettingsView';
import { MobileGoalDetailSheet } from './MobileGoalDetailSheet';

export interface MobileWorkspaceSectionHostProps {
  section: MobileNavSection;
  isConnected: boolean;
  windowClass: MobileWindowClass;
  shortViewport: boolean;
  enterSubmits: boolean;
  selection: SessionSelection | null;
  onSelectSelection: (selection: SessionSelection | null) => void;
  onSelectSection: (section: MobileNavSection) => void;
  activeWorkspace: WorkspaceItem | null;
  connectionKey: string;
  configRevision: number;
  metricsOpenRef: React.MutableRefObject<(() => void) | null>;
  goalsRefreshRef: React.MutableRefObject<(() => void) | null>;
  goalsOpen: boolean;
  onCloseGoals: () => void;
  subagentsOpen: boolean;
  onCloseSubagents: () => void;
  jobsOpen: boolean;
  onCloseJobs: () => void;
  onChatMetaChange: (meta: MobileConversationMeta) => void;
  incomingShareText: string | null;
  incomingShareAttachment: AttachmentRef | null;
  onClearIncomingShareText: () => void;
  onClearIncomingShareAttachment: () => void;
  voiceStartRef: React.MutableRefObject<(() => void) | null>;
  voiceStopRef: React.MutableRefObject<(() => void) | null>;
  sessionReloadRef: React.MutableRefObject<(() => void) | null>;
  onStartCall: () => void;
  onBumpConfigRevision: () => void;
  snapshot: ConnectionFact['snapshot'];
  onOpenHostSheet: () => void;
  onOpenConnect: () => void;
  theme: ThemeId;
  onToggleTheme: () => void;
  notificationsEnabled: boolean;
  onToggleNotifications: () => void;
}

/** 工作台主区各业务视图装配容器（对话 / 自动化 / 目标 / 记忆 / 用量 / 设置）。 */
export const MobileWorkspaceSectionHost: React.FC<MobileWorkspaceSectionHostProps> = ({
  section,
  isConnected,
  windowClass,
  shortViewport,
  enterSubmits,
  selection,
  onSelectSelection,
  onSelectSection,
  activeWorkspace,
  connectionKey,
  configRevision,
  metricsOpenRef,
  goalsRefreshRef,
  goalsOpen,
  onCloseGoals,
  subagentsOpen,
  onCloseSubagents,
  jobsOpen,
  onCloseJobs,
  onChatMetaChange,
  incomingShareText,
  incomingShareAttachment,
  onClearIncomingShareText,
  onClearIncomingShareAttachment,
  voiceStartRef,
  voiceStopRef,
  sessionReloadRef,
  onStartCall,
  onBumpConfigRevision,
  snapshot,
  onOpenHostSheet,
  onOpenConnect,
  theme,
  onToggleTheme,
  notificationsEnabled,
  onToggleNotifications,
}) => {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [hostWidth, setHostWidth] = useState(0);
  const [automationDetailOpen, setAutomationDetailOpen] = useState(false);
  const [automationCloseTrigger, setAutomationCloseTrigger] = useState(0);
  const registerGoalsRefresh = useCallback(
    (refresh: (() => void) | null) => {
      goalsRefreshRef.current = refresh;
    },
    [goalsRefreshRef],
  );

  const renderGoalDetail = useCallback(
    (detailProps: GoalDetailRenderProps) => <MobileGoalDetailSheet {...detailProps} />,
    [],
  );

  useEffect(() => {
    const node = hostRef.current;
    if (node === null || typeof ResizeObserver === 'undefined') return undefined;
    const sync = (): void => setHostWidth(node.getBoundingClientRect().width);
    sync();
    const observer = new ResizeObserver(sync);
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (section !== 'automation') {
      setAutomationDetailOpen(false);
    }
  }, [section]);

  useEffect(() => {
    if (section !== 'automation' || !automationDetailOpen || hostWidth >= 808) return undefined;
    return registerBackHandler(() => {
      setAutomationCloseTrigger((value) => value + 1);
      return true;
    });
  }, [section, automationDetailOpen, hostWidth]);

  return (
    <div ref={hostRef} className="flex-1 min-h-0 flex flex-col">
      {isConnected && section === 'chat' && (
        <MobileConversationView
          selection={selection}
          windowClass={windowClass}
          enterSubmits={enterSubmits}
          workspace={activeWorkspace}
          connectionKey={connectionKey}
          configRevision={configRevision}
          shortViewport={shortViewport}
          metricsOpenHook={(open) => {
            metricsOpenRef.current = open;
          }}
          goalsOpen={goalsOpen}
          onCloseGoals={onCloseGoals}
          subagentsOpen={subagentsOpen}
          onCloseSubagents={onCloseSubagents}
          jobsOpen={jobsOpen}
          onCloseJobs={onCloseJobs}
          onMetaChange={onChatMetaChange}
          incomingShareText={incomingShareText}
          incomingShareAttachment={incomingShareAttachment}
          voiceStartHook={(start) => {
            voiceStartRef.current = start;
          }}
          voiceStopHook={(stop) => {
            voiceStopRef.current = stop;
          }}
          reloadSessionHook={(reload) => {
            sessionReloadRef.current = reload;
          }}
          onStartCall={onStartCall}
          onClearIncomingShareText={onClearIncomingShareText}
          onClearIncomingShareAttachment={onClearIncomingShareAttachment}
          onSelectSession={(next) => {
            onSelectSelection(next);
            onSelectSection('chat');
          }}
        />
      )}
      {isConnected && section === 'automation' && (
        <div className="mobile-board-host flex-1 min-h-0 flex flex-col">
          <AutomationPage
            mobile
            onDetailOpenChange={setAutomationDetailOpen}
            closeDetailTrigger={automationCloseTrigger}
            onOpenSession={(job: CronJob) => {
              const next = cronJobSelection(job);
              if (next === null) return;
              onSelectSelection(next);
              onSelectSection('chat');
            }}
            onOpenSessionTarget={(target) => {
              onSelectSelection(cronSessionSelection(target));
              onSelectSection('chat');
            }}
          />
        </div>
      )}
      {isConnected && section === 'goals' && (
        <div className="flex-1 min-h-0 flex flex-col">
          <GoalsPage
            mobile={windowClass !== 'expanded'}
            embedded
            onRegisterRefresh={registerGoalsRefresh}
            renderDetail={renderGoalDetail}
            onOpenSession={(target: GoalSessionTarget) => {
              onSelectSelection(goalSessionSelection(target, selection));
              onSelectSection('chat');
            }}
          />
        </div>
      )}
      {isConnected && section === 'memory' && (
        <div className="mobile-board-host flex-1 min-h-0 flex flex-col">
          <MemoryPage connected={isConnected} mobile={windowClass === 'compact'} />
        </div>
      )}
      {isConnected && section === 'usage' && (
        <div className="flex-1 min-h-0 overflow-y-auto px-3.5 py-3">
          <UsageStatistics mobile={windowClass === 'compact'} />
        </div>
      )}
      {section === 'settings' && (
        <MobileSettingsView
          windowClass={windowClass}
          onConfigChanged={onBumpConfigRevision}
          snapshot={snapshot}
          onOpenHostSheet={onOpenHostSheet}
          onOpenConnect={onOpenConnect}
          theme={theme}
          onToggleTheme={onToggleTheme}
          notificationsEnabled={notificationsEnabled}
          onToggleNotifications={onToggleNotifications}
        />
      )}
    </div>
  );
};
