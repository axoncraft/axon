import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  loadConnectionState,
  retryProbe,
  switchProfile,
} from '@axon/ui-core/connectionState';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import { useWorkspacesFeed } from '@axon/ui-core/useWorkspacesFeed';
import { goalSessionSelection, originBarFor } from '@axon/ui-core/sessionOpening';
import * as ipc from '@axon/ui-core/ipc';
import { applyTheme, currentTheme } from '@axon/ui-core/theme';
import type { CronJob, SessionItem, ThemeId, WorkspaceItem } from '@axon/ui-core/types';
import { AutomationPage } from '@axon/ui-core/components/AutomationPage';
import { GoalsPage, type GoalSessionTarget } from '@axon/ui-core/components/goals/GoalsPage';
import { MemoryPage } from '@axon/ui-core/components/MemoryPage';
import { SessionOriginBar } from '@axon/ui-core/components/conversation/SessionOriginBar';
import { useExpiringNotice } from '@axon/ui-core/components/conversation/composerNotice';
import { UsageStatistics } from '@axon/ui-core/components/usage/UsageStatistics';
import { Banner, LoadingState } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon } from '@axon/ui-core/icons';
import {
  registerBackHandler,
  registerNewIntentHandler,
  syncSystemBars,
  triggerHaptic,
} from '../layout/nativeBridge';
import { useViewportInsets } from '../layout/useViewportInsets';
import { useMobileShortcuts } from '../layout/useMobileShortcuts';
import { MobileConversationView, type MobileConversationMeta } from './MobileConversationView';
import { resetCallStream } from './callStream';
import { MobileNavDrawer, type MobileNavSection } from './MobileNavDrawer';
import {
  findSessionIn,
  MOBILE_SECTION_TITLE,
  MobileDrawerOverlay,
  MobileLocalNoticeBanner,
  MobileMediumRail,
  MobileWorkspaceOverlays,
  selectionOf,
  type DeepLinkTargetDto,
  type LocalNoticePayload,
  type SharedPayloadDto,
} from './MobileNavigationShell';
import { MobileOfflinePanel } from './MobileOfflinePanel';
import { MobileSettingsView } from './MobileSettingsView';
import { MobileTopBar } from './MobileTopBar';
import { MobileIncomingCall } from './MobileIncomingCall';
import { ensureUpdateChecked } from './mobileUpdate';
import { useCallPortraits } from './useCallPortraits';

export type { MobileWorkspaceHomeProps } from './mobileWorkspaceHomeTypes';
import type { MobileWorkspaceHomeProps } from './mobileWorkspaceHomeTypes';

/** 移动端原生体验主工作台（统一顶栏、边缘手势抽屉、原生底部表单与系统返回栈）。 */
export const MobileWorkspaceHome: React.FC<MobileWorkspaceHomeProps> = ({
  fact,
  windowClass,
  onOpenConnect,
}) => {
  const [section, setSection] = useState<MobileNavSection>('chat');
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [hostSheetOpen, setHostSheetOpen] = useState(false);
  const [incomingCall, setIncomingCall] = useState(false);
  /** 会话视图把「开始语音」挂进来，顶栏电话键用它触发同一条链路。 */
  const voiceStartRef = useRef<(() => void) | null>(null);
  const voiceStopRef = useRef<(() => void) | null>(null);
  const [searchOpen, setSearchOpen] = useState(false);
  const [goalsOpen, setGoalsOpen] = useState(false);
  const [subagentsOpen, setSubagentsOpen] = useState(false);
  const [railExpanded, setRailExpanded] = useState(false);
  const [selection, setSelection] = useState<SessionSelection | null>(null);
  /** 会话详情的增量刷新动作：「回到前台」用它只接新轮次，不动正文与滚动。 */
  const sessionRefreshRef = useRef<(() => void) | null>(null);
  /** 会话详情的整页重开动作：顶栏刷新键用它重置投影并重订阅。 */
  const sessionReloadRef = useRef<(() => void) | null>(null);
  const [pendingDeepLinkSession, setPendingDeepLinkSession] = useState<string | null>(null);
  const [incomingShareText, setIncomingShareText] = useState<string | null>(null);
  const [incomingShareAttachment, setIncomingShareAttachment] = useState<AttachmentRef | null>(null);
  const [localNotice, setLocalNotice] = useState<LocalNoticePayload | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [theme, setTheme] = useState<ThemeId>(() => currentTheme());
  useExpiringNotice(actionNotice, () => setActionNotice(null));
  const [notificationsEnabled, setNotificationsEnabled] = useState(true);
  const [switchingId, setSwitchingId] = useState<string | null>(null);
  const [configRevision, setConfigRevision] = useState(0);
  const [chatMeta, setChatMeta] = useState<MobileConversationMeta>({
    modelLabel: '',
    working: false,
    inSessionDetail: false,
    goalCount: 0,
    subagentCount: 0,
  });
  const swipeStartRef = useRef<{ x: number; y: number } | null>(null);

  const snapshot = fact.snapshot;
  const health = snapshot?.health;
  const isConnected = snapshot !== null && health?.dot === 'done';

  const { imeComposing } = useViewportInsets();
  const { workspaces, setWorkspaces, retry: retryWorkspaces } = useWorkspacesFeed({
    connected: () => isConnected,
    refreshOn: `${isConnected ? '1' : '0'}:${snapshot?.activeId ?? ''}:${selection?.sessionId ?? ''}`,
    intervalMs: isConnected ? 15000 : 0,
  });

  useEffect(() => {
    if (windowClass === 'expanded') setDrawerOpen(false);
  }, [windowClass]);

  /** 回到前台且仍在会话详情时按轮次索引增量补一次：不动正文、滚动与输入草稿。 */
  useEffect(() => {
    const handleVisibilityChange = () => {
      if (document.visibilityState === 'visible' && chatMeta.inSessionDetail) {
        sessionRefreshRef.current?.();
      }
    };
    document.addEventListener('visibilitychange', handleVisibilityChange);
    return () => document.removeEventListener('visibilitychange', handleVisibilityChange);
  }, [chatMeta.inSessionDetail]);

  useEffect(() => {
    void ipc
      .desktopPreferences()
      .then((prefs) => {
        setTheme(prefs.theme);
        setNotificationsEnabled(prefs.notificationsEnabled);
        applyTheme(prefs.theme);
        syncSystemBars(prefs.theme === 'obsidian');
      })
      .catch(() => {
        syncSystemBars(currentTheme() === 'obsidian');
      });
  }, []);

  useEffect(() => {
    if (!drawerOpen) return;
    return registerBackHandler(() => {
      setDrawerOpen(false);
      return true;
    });
  }, [drawerOpen]);

  const originBar = useMemo(() => {
    if (section !== 'chat' || selection === null) return null;
    const base = originBarFor(
      selection,
      (tab) => {
        setSelection(null);
        setSection(tab);
      },
      (prev) => {
        setSelection(prev);
        setSection('chat');
      },
    );
    if (base !== null) return base;
    if (selection.channel === 'agent' || selection.channel === 'subagent') {
      return { backLabel: '返回会话', title: selection.title, onBack: () => setSelection(null) };
    }
    return null;
  }, [section, selection]);

  useEffect(() => {
    return registerBackHandler(() => {
      if (searchOpen) {
        setSearchOpen(false);
        return true;
      }
      if (section === 'chat' && originBar !== null) {
        originBar.onBack();
        return true;
      }
      if (section !== 'chat') {
        setSection('chat');
        return true;
      }
      return false;
    });
  }, [searchOpen, section, originBar]);

  const openSessionById = useCallback(
    (sessionId: string) => {
      const matched = findSessionIn(workspaces, sessionId);
      if (matched !== null) {
        setSelection(selectionOf(matched.ws, matched.session));
        setSection('chat');
        return;
      }
      setPendingDeepLinkSession(sessionId);
      const fallbackWs = workspaces[0];
      if (fallbackWs !== undefined) {
        setSelection({
          workspaceId: fallbackWs.id,
          workspacePath: fallbackWs.path,
          sessionId,
          destination: '',
          title: '远端会话',
          channel: 'mobile',
        });
        setSection('chat');
      }
    },
    [workspaces],
  );

  const consumeDeepLink = useCallback(() => {
    void invoke<DeepLinkTargetDto | null>('mobile_consume_deep_link')
      .then((target) => {
        if (target !== null && target.sessionId.trim().length > 0) {
          openSessionById(target.sessionId.trim());
        }
      })
      .catch(() => {});
    void invoke<SharedPayloadDto | null>('mobile_consume_share')
      .then(async (payload) => {
        if (payload === null) return;
        if (payload.kind === 'text' && payload.text) {
          setIncomingShareText(payload.text);
          setSection('chat');
        } else if (payload.kind === 'image' && payload.name && payload.dataBase64) {
          const staged = await ipc.attachmentStage(payload.name, payload.dataBase64);
          setIncomingShareAttachment(staged);
          setSection('chat');
        }
      })
      .catch(() => {});
  }, [openSessionById]);

  useEffect(() => {
    ensureUpdateChecked();
  }, []);

  useEffect(() => {
    consumeDeepLink();
    const onVisibility = (): void => {
      if (document.visibilityState === 'visible') {
        consumeDeepLink();
        if (!isConnected && snapshot?.activeId && !fact.busy) void retryProbe();
        else void retryWorkspaces();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    const offNewIntent = registerNewIntentHandler(consumeDeepLink);
    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      offNewIntent();
    };
  }, [consumeDeepLink, retryWorkspaces, isConnected, snapshot?.activeId, fact.busy]);

  useEffect(() => {
    let active = true;
    let unlistenActivity: (() => void) | null = null;
    let unlistenNotice: (() => void) | null = null;
    void listen('axon://session-activity', () => void retryWorkspaces()).then((fn) => {
      if (active) unlistenActivity = fn;
      else fn();
    });
    void listen<LocalNoticePayload>('axon://local-notice', (event) => {
      setLocalNotice(event.payload);
    }).then((fn) => {
      if (active) unlistenNotice = fn;
      else fn();
    });
    return () => {
      active = false;
      unlistenActivity?.();
      unlistenNotice?.();
    };
  }, [retryWorkspaces]);

  useEffect(() => {
    if (pendingDeepLinkSession !== null) {
      const matched = findSessionIn(workspaces, pendingDeepLinkSession);
      if (matched !== null) {
        setSelection(selectionOf(matched.ws, matched.session));
        setSection('chat');
        setPendingDeepLinkSession(null);
      }
    }
  }, [workspaces, pendingDeepLinkSession]);

  useEffect(() => {
    void ipc
      .conversationSetActiveSession(selection?.sessionId ?? '', selection?.title ?? '')
      .catch(() => {});
  }, [selection]);

  const activeWorkspace = useMemo(() => {
    if (selection !== null) {
      return workspaces.find((ws) => ws.id === selection.workspaceId) ?? workspaces[0] ?? null;
    }
    return workspaces.find((ws) => ws.active) ?? workspaces[0] ?? null;
  }, [workspaces, selection]);

  const { portraitUrl, userAvatarUrl } = useCallPortraits(workspaces);



  const toggleTheme = useCallback(async () => {
    const next: ThemeId = theme === 'paper' ? 'obsidian' : 'paper';
    applyTheme(next);
    setTheme(next);
    syncSystemBars(next === 'obsidian');
    triggerHaptic('selection');
    try {
      await ipc.desktopSetTheme(next);
    } catch {
      // 允许本地即时生效。
    }
  }, [theme]);

  const toggleNotifications = useCallback(async () => {
    const next = !notificationsEnabled;
    setNotificationsEnabled(next);
    triggerHaptic('selection');
    try {
      const prefs = await ipc.desktopSetNotifications(next);
      setNotificationsEnabled(prefs.notificationsEnabled);
    } catch {
      setNotificationsEnabled(!next);
    }
  }, [notificationsEnabled]);

  const handleSwitchProfile = async (profileId: string): Promise<void> => {
    setSwitchingId(profileId);
    setSelection(null);
    triggerHaptic('selection');
    try {
      await switchProfile(profileId);
      await loadConnectionState();
      void retryWorkspaces();
      setConfigRevision((value) => value + 1);
      setHostSheetOpen(false);
    } finally {
      setSwitchingId(null);
    }
  };

  const handleCreateDraft = useCallback(async () => {
    triggerHaptic('selection');
    setActionNotice(null);
    try {
      let targetWs = activeWorkspace ?? workspaces[0];
      if (targetWs === undefined) {
        const refreshed = await ipc.fetchWorkspaces();
        setWorkspaces(refreshed);
        targetWs = refreshed[0];
      }
      if (targetWs === undefined) {
        setActionNotice('远端主机暂未配置工作区，请先添加或同步工作区后再新建会话');
        return;
      }
      const updated = await ipc.createSessionDraft(targetWs.id);
      setWorkspaces(updated);
      const nextWs = updated.find((item) => item.id === targetWs.id);
      const draft = nextWs?.sessions.find((item) => item.draft) ?? nextWs?.sessions[0];
      if (nextWs !== undefined && draft !== undefined) {
        setSelection(selectionOf(nextWs, draft));
        setSection('chat');
      }
    } catch (caught: unknown) {
      setActionNotice(caught instanceof Error ? caught.message : '新建会话失败');
    }
  }, [activeWorkspace, workspaces, setWorkspaces]);

  useMobileShortcuts(imeComposing, (action) => {
    switch (action) {
      case 'new-draft':
        void handleCreateDraft();
        break;
      case 'toggle-nav':
        if (windowClass === 'expanded') setRailExpanded((value) => !value);
        else setDrawerOpen((value) => !value);
        break;
      case 'section-chat':
        setSection('chat');
        break;
      case 'section-goals':
        setSection('goals');
        break;
      case 'section-memory':
        setSection('memory');
        break;
      case 'section-usage':
        setSection('usage');
        break;
      case 'section-automation':
        setSection('automation');
        break;
      case 'section-settings':
        setSection('settings');
        break;
    }
  });

  const handleTouchStart = (event: React.TouchEvent<HTMLDivElement>): void => {
    const touch = event.touches[0];
    if (touch === undefined) return;
    if (!drawerOpen && windowClass !== 'expanded' && touch.clientX <= 28) {
      swipeStartRef.current = { x: touch.clientX, y: touch.clientY };
    } else if (drawerOpen) {
      swipeStartRef.current = { x: touch.clientX, y: touch.clientY };
    } else {
      swipeStartRef.current = null;
    }
  };

  const handleTouchEnd = (event: React.TouchEvent<HTMLDivElement>): void => {
    const start = swipeStartRef.current;
    swipeStartRef.current = null;
    const touch = event.changedTouches[0];
    if (start === null || touch === undefined) return;
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    if (Math.abs(dx) <= Math.abs(dy) * 1.4) return;
    if (!drawerOpen && dx > 56) {
      triggerHaptic('selection');
      setDrawerOpen(true);
    } else if (drawerOpen && dx < -56) {
      triggerHaptic('selection');
      setDrawerOpen(false);
    }
  };

  const handleGoHome = useCallback(() => {
    setSelection(null);
    setSection('chat');
  }, []);

  const drawerProps = {
    profiles: snapshot?.profiles ?? [],
    activeProfileId: snapshot?.activeId ?? null,
    switchingId,
    onSwitchProfile: (id: string) => void handleSwitchProfile(id),
    onOpenConnect,
    section,
    onSelectSection: setSection,
    onGoHome: handleGoHome,
    onOpenSearch: () => setSearchOpen(true),
    onClearSelection: handleGoHome,
    workspaces,
    selectedSessionId: selection?.sessionId ?? null,
    onSelectSession: (ws: WorkspaceItem, session: SessionItem) =>
      setSelection(selectionOf(ws, session)),
    onWorkspacesUpdated: setWorkspaces,
    onRefreshWorkspaces: () => void retryWorkspaces(),
  };

  const isSecondarySession =
    originBar !== null ||
    (selection !== null &&
      (selection.channel === 'goal' ||
        selection.channel === 'cron' ||
        selection.channel === 'agent' ||
        selection.channel === 'subagent'));
  const autoConnecting =
    !isConnected &&
    snapshot !== null &&
    snapshot.activeId !== null &&
    snapshot.profiles.length > 0 &&
    fact.busy &&
    (health?.dot === 'idle' || health?.dot === 'ongoing');

  const connectionKey = `${snapshot?.activeId ?? ''}:${isConnected ? '1' : '0'}:${configRevision}`;
  const headerTitle =
    section === 'chat'
      ? (selection?.title ?? activeWorkspace?.name ?? '新对话')
      : MOBILE_SECTION_TITLE[section];
  const headerDot =
    fact.busy || (section === 'chat' && chatMeta.working) ? 'ongoing' : (health?.dot ?? 'idle');

  return (
    <div
      onTouchStart={handleTouchStart}
      onTouchEnd={handleTouchEnd}
      className="flex-1 min-h-0 h-full flex bg-sidebar relative overflow-clip"
      style={{
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--safe-bottom)',
        paddingLeft: 'var(--safe-left)',
        paddingRight: 'var(--safe-right)',
      }}
    >
      {windowClass === 'expanded' && railExpanded && (
        <aside className="w-[280px] shrink-0 h-full bg-sidebar hairline-r border-border-hairline">
          <MobileNavDrawer {...drawerProps} />
        </aside>
      )}

      {windowClass === 'medium' && (
        <MobileMediumRail
          onToggleDrawer={() => setDrawerOpen((open) => !open)}
          onOpenConnect={onOpenConnect}
          onSelectSection={setSection}
        />
      )}

      <main className="flex-1 min-w-0 min-h-0 flex flex-col bg-canvas">
        <MobileTopBar
          windowClass={windowClass}
          onToggleNav={() => {
            if (windowClass === 'expanded') setRailExpanded((open) => !open);
            else setDrawerOpen(true);
          }}
          title={headerTitle}
          statusDot={headerDot}
          onOpenHostSheet={() => setHostSheetOpen(true)}
          onStartCall={() => {
            setIncomingCall(true);
            voiceStartRef.current?.();
          }}
          showBack={section === 'settings'}
          onBack={() => setSection('chat')}
          showNewChat={section === 'chat' && isConnected && !isSecondarySession}
          showSessionBadges={section === 'chat' && isConnected}
          showRefresh={!isConnected || (section !== 'chat' && section !== 'settings')}
          inSessionDetail={chatMeta.inSessionDetail}
          goalCount={chatMeta.goalCount}
          subagentCount={chatMeta.subagentCount}
          refreshBusy={fact.busy}
          onCreateDraft={() => void handleCreateDraft()}
          onOpenGoals={() => setGoalsOpen(true)}
          onOpenSubagents={() => setSubagentsOpen(true)}
          onRefresh={() => {
            void retryProbe();
            void retryWorkspaces();
          }}
          onReloadSession={() => sessionReloadRef.current?.()}
        />

        {isConnected && section === 'chat' && originBar !== null && (
          <SessionOriginBar
            backLabel={originBar.backLabel}
            title={originBar.title}
            onBack={originBar.onBack}
          />
        )}

        {(fact.error !== null || actionNotice !== null || localNotice !== null) && (
          <div className="px-3.5 pt-2 space-y-2 shrink-0">
            {fact.error !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={fact.error} />
            )}
            {actionNotice !== null && (
              <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={actionNotice} />
            )}
            {localNotice !== null && (
              <MobileLocalNoticeBanner
                notice={localNotice}
                onOpenSession={openSessionById}
                onDismiss={() => setLocalNotice(null)}
              />
            )}
          </div>
        )}

        {!isConnected && section !== 'settings' && snapshot !== null && health !== undefined && (
          autoConnecting ? (
            <div className="flex-1 min-h-0 flex items-center justify-center">
              <LoadingState label="正在自动连接主机…" />
            </div>
          ) : (
            <MobileOfflinePanel snapshot={snapshot} busy={fact.busy} onOpenConnect={onOpenConnect} />
          )
        )}

        {(isConnected || section === 'settings') && (
          <div className="flex-1 min-h-0 flex flex-col">
            {isConnected && section === 'chat' && (
              <MobileConversationView
                selection={selection}
                workspace={activeWorkspace}
                connectionKey={connectionKey}
                configRevision={configRevision}
                goalsOpen={goalsOpen}
                onCloseGoals={() => setGoalsOpen(false)}
                subagentsOpen={subagentsOpen}
                onCloseSubagents={() => setSubagentsOpen(false)}
                onMetaChange={setChatMeta}
                incomingShareText={incomingShareText}
                incomingShareAttachment={incomingShareAttachment}
                voiceStartHook={(start) => {
                  voiceStartRef.current = start;
                }}
                voiceStopHook={(stop) => {
                  voiceStopRef.current = stop;
                }}
                refreshTurnsHook={(refresh) => {
                  sessionRefreshRef.current = refresh;
                }}
                reloadSessionHook={(reload) => {
                  sessionReloadRef.current = reload;
                }}
                onStartCall={() => setIncomingCall(true)}
                onClearIncomingShareText={() => setIncomingShareText(null)}
                onClearIncomingShareAttachment={() => setIncomingShareAttachment(null)}
                onSelectSession={(next) => {
                  setSelection(next);
                  setSection('chat');
                }}
              />
            )}
            {isConnected && section === 'automation' && (
              <div className="mobile-board-host flex-1 min-h-0 flex flex-col">
                <AutomationPage
                  onOpenSession={(job: CronJob) => {
                    if (!job.workspaceId || !job.sessionId) return;
                    setSelection({
                      workspaceId: job.workspaceId,
                      workspacePath: job.workspacePath ?? '',
                      sessionId: job.sessionId,
                      destination: job.destination ?? '',
                      title: job.name,
                      channel: 'cron',
                    });
                    setSection('chat');
                  }}
                />
              </div>
            )}
            {isConnected && section === 'goals' && (
              <div className="mobile-board-host flex-1 min-h-0 flex flex-col">
                <GoalsPage
                  onOpenSession={(target: GoalSessionTarget) => {
                    setSelection(goalSessionSelection(target, selection));
                    setSection('chat');
                  }}
                />
              </div>
            )}
            {isConnected && section === 'memory' && (
              <div className="mobile-board-host flex-1 min-h-0 flex flex-col">
                <MemoryPage connected={isConnected} mobile />
              </div>
            )}
            {isConnected && section === 'usage' && (
              <div className="flex-1 min-h-0 overflow-y-auto px-3.5 py-3">
                <UsageStatistics mobile />
              </div>
            )}
            {section === 'settings' && (
              <MobileSettingsView
                onConfigChanged={() => setConfigRevision((value) => value + 1)}
                snapshot={snapshot}
                onOpenHostSheet={() => setHostSheetOpen(true)}
                onOpenConnect={onOpenConnect}
                theme={theme}
                onToggleTheme={() => void toggleTheme()}
                notificationsEnabled={notificationsEnabled}
                onToggleNotifications={() => void toggleNotifications()}
              />
            )}
          </div>
        )}
      </main>

      {windowClass !== 'expanded' && (
        <MobileDrawerOverlay
          open={drawerOpen}
          onClose={() => setDrawerOpen(false)}
          drawerProps={drawerProps}
        />
      )}

      <MobileIncomingCall
        open={incomingCall}
        portraitUrl={portraitUrl}
        userAvatarUrl={userAvatarUrl}
        onHangup={() => {
          setIncomingCall(false);
          resetCallStream();
          voiceStopRef.current?.();
        }}
      />

      <MobileWorkspaceOverlays
        hostSheetOpen={hostSheetOpen}
        onCloseHostSheet={() => setHostSheetOpen(false)}
        snapshot={snapshot}
        busy={fact.busy}
        switchingId={switchingId}
        onRetryProbe={() => void retryProbe()}
        onSwitchProfile={(id) => void handleSwitchProfile(id)}
        onOpenConnect={onOpenConnect}
        searchOpen={searchOpen}
        onCloseSearch={() => setSearchOpen(false)}
        workspaces={workspaces}
        selectedSessionId={selection?.sessionId ?? null}
        onSelectSession={(ws, session) => {
          setSelection(selectionOf(ws, session));
          setSection('chat');
        }}
        onCreateNew={() => void handleCreateDraft()}
      />
    </div>
  );
};
