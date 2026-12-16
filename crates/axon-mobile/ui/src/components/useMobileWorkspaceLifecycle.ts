import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { ConnectionFact } from '@axon/ui-core/connectionState';
import { retryProbe } from '@axon/ui-core/connectionState';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import { originBarFor } from '@axon/ui-core/sessionOpening';
import * as ipc from '@axon/ui-core/ipc';
import { applyTheme, currentTheme } from '@axon/ui-core/theme';
import type { ThemeId, WorkspaceItem } from '@axon/ui-core/types';
import { useExpiringNotice } from '@axon/ui-core/components/conversation/composerNotice';
import { registerBackHandler, registerNewIntentHandler, syncSystemBars, triggerHaptic } from '../layout/nativeBridge';
import { type MobileNavSection } from './MobileNavDrawer';
import {
  findSessionIn,
  selectionOf,
  type DeepLinkTargetDto,
  type LocalNoticePayload,
  type SharedPayloadDto,
} from './MobileNavigationShell';
import { ensureUpdateChecked } from './mobileUpdate';
import { useCallPortraits } from './useCallPortraits';

export interface MobileWorkspaceLifecycleArgs {
  snapshot: ConnectionFact['snapshot'];
  factBusy: boolean;
  isConnected: boolean;
  section: MobileNavSection;
  setSection: React.Dispatch<React.SetStateAction<MobileNavSection>>;
  selection: SessionSelection | null;
  setSelection: React.Dispatch<React.SetStateAction<SessionSelection | null>>;
  workspaces: WorkspaceItem[];
  setWorkspaces: (list: WorkspaceItem[]) => void;
  retryWorkspaces: () => Promise<string | null>;
  drawerOpen: boolean;
  setDrawerOpen: React.Dispatch<React.SetStateAction<boolean>>;
  searchOpen: boolean;
  setSearchOpen: React.Dispatch<React.SetStateAction<boolean>>;
  inSessionDetail: boolean;
  configRevision?: number;
  onSidebarCollapsedLoaded?: (collapsed: boolean) => void;
  onStartVoiceCall?: () => void;
}

/** 集中编排移动工作台的深链、分享入口、本地通知、主题偏好、返回栈与新会话生命周期。 */
export function useMobileWorkspaceLifecycle({
  snapshot,
  factBusy,
  isConnected,
  section,
  setSection,
  selection,
  setSelection,
  workspaces,
  setWorkspaces,
  retryWorkspaces,
  drawerOpen,
  setDrawerOpen,
  searchOpen,
  setSearchOpen,
  inSessionDetail,
  configRevision = 0,
  onSidebarCollapsedLoaded,
  onStartVoiceCall,
}: MobileWorkspaceLifecycleArgs) {
  const sessionReloadRef = useRef<(() => void) | null>(null);
  const handleCreateDraftRef = useRef<(() => Promise<void>) | null>(null);
  const onStartVoiceCallRef = useRef(onStartVoiceCall);
  onStartVoiceCallRef.current = onStartVoiceCall;
  const isConnectedRef = useRef(isConnected);
  isConnectedRef.current = isConnected;
  const sectionRef = useRef(section);
  sectionRef.current = section;
  const selectionRef = useRef(selection);
  selectionRef.current = selection;
  const inSessionDetailRef = useRef(inSessionDetail);
  inSessionDetailRef.current = inSessionDetail;
  const [pendingDeepLinkSession, setPendingDeepLinkSession] = useState<string | null>(null);
  const [pendingDeepLinkAction, setPendingDeepLinkAction] = useState<
    'new-chat' | 'voice-call' | 'goals' | null
  >(null);
  const [incomingShareText, setIncomingShareText] = useState<string | null>(null);
  const [incomingShareSource, setIncomingShareSource] = useState<'share' | 'clipboard'>('share');
  const [incomingShareAttachment, setIncomingShareAttachment] = useState<AttachmentRef | null>(null);
  const [localNotice, setLocalNotice] = useState<LocalNoticePayload | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [theme, setTheme] = useState<ThemeId>(() => currentTheme());
  useExpiringNotice(actionNotice, () => setActionNotice(null));
  const [notificationsEnabled, setNotificationsEnabled] = useState(true);

  const activeWorkspace = useMemo(() => {
    if (selection !== null) {
      return workspaces.find((ws) => ws.id === selection.workspaceId) ?? workspaces[0] ?? null;
    }
    return workspaces.find((ws) => ws.active) ?? workspaces[0] ?? null;
  }, [workspaces, selection]);

  const {
    personaName,
    personaRole,
    personaReady,
    userName,
    portraitUrl,
    visuals: personaVisuals,
    userAvatarUrl,
  } = useCallPortraits({
    workspaces,
    isConnected,
    profileKey: snapshot?.activeId ?? '',
    refreshKey: configRevision,
  });

  /** 回到前台且仍在会话详情时整页重开一次：重置投影、重订阅并重取最近一页。 */
  useEffect(() => {
    const handleVisibilityChange = () => {
      if (document.visibilityState === 'visible' && inSessionDetail) {
        sessionReloadRef.current?.();
      }
    };
    document.addEventListener('visibilitychange', handleVisibilityChange);
    return () => document.removeEventListener('visibilitychange', handleVisibilityChange);
  }, [inSessionDetail]);

  useEffect(() => {
    void ipc
      .desktopPreferences()
      .then((prefs) => {
        setTheme(prefs.theme);
        setNotificationsEnabled(prefs.notificationsEnabled);
        onSidebarCollapsedLoaded?.(prefs.sidebarCollapsed === true);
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
  }, [drawerOpen, setDrawerOpen]);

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
  }, [section, selection, setSelection, setSection]);

  const originBackRef = useRef<(() => void) | null>(null);
  originBackRef.current = originBar?.onBack ?? null;

  useEffect(() => {
    if (section === 'chat') return undefined;
    return registerBackHandler(() => {
      setSection('chat');
      return true;
    });
  }, [section, setSection]);

  const hasOriginBar = section === 'chat' && originBar !== null;
  useEffect(() => {
    if (!hasOriginBar) return undefined;
    return registerBackHandler(() => {
      originBackRef.current?.();
      return true;
    });
  }, [hasOriginBar]);

  useEffect(() => {
    if (!searchOpen) return undefined;
    return registerBackHandler(() => {
      setSearchOpen(false);
      return true;
    });
  }, [searchOpen, setSearchOpen]);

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
    [workspaces, setSelection, setSection],
  );

  const consumeDeepLink = useCallback(() => {
    void invoke<DeepLinkTargetDto | null>('mobile_consume_deep_link')
      .then((target) => {
        if (target === null) return;
        const action = target.action?.trim() ?? '';
        if (action === 'new-chat' || action === 'voice-call' || action === 'goals') {
          if (!isConnectedRef.current) {
            setPendingDeepLinkAction(action);
            return;
          }
          if (action === 'new-chat') {
            void handleCreateDraftRef.current?.();
          } else if (action === 'voice-call') {
            onStartVoiceCallRef.current?.();
          } else {
            setSection('goals');
          }
          return;
        }
        if (target.sessionId.trim().length > 0) {
          openSessionById(target.sessionId.trim());
        }
      })
      .catch(() => {});
    void invoke<SharedPayloadDto | null>('mobile_consume_share')
      .then(async (payload) => {
        if (payload === null) return;
        if (payload.kind === 'error' && payload.text) {
          setActionNotice(payload.text);
          return;
        }
        if (payload.kind === 'text' && payload.text) {
          setIncomingShareSource('share');
          setIncomingShareText(payload.text);
          setSection('chat');
        } else if (
          (payload.kind === 'image' || payload.kind === 'file') &&
          payload.name &&
          payload.dataBase64
        ) {
          const staged = await ipc.attachmentStage(payload.name, payload.dataBase64);
          setIncomingShareAttachment(staged);
          setSection('chat');
        }
      })
      .catch(() => {});
  }, [openSessionById, setSection]);

  // 冷启动经 Android 快捷方式进入时，等主机自动连上再派发挂起动作，避免在离线空窗被吞掉。
  useEffect(() => {
    if (!isConnected || pendingDeepLinkAction === null) return undefined;
    const action = pendingDeepLinkAction;
    if (action === 'goals') {
      setPendingDeepLinkAction(null);
      setSection('goals');
      return undefined;
    }
    if (action === 'new-chat') {
      if (workspaces.length === 0) return undefined;
      setPendingDeepLinkAction(null);
      void handleCreateDraftRef.current?.();
      return undefined;
    }
    if (workspaces.length === 0) return undefined;
    const timer = window.setTimeout(() => {
      setPendingDeepLinkAction(null);
      onStartVoiceCallRef.current?.();
    }, 80);
    return () => window.clearTimeout(timer);
  }, [isConnected, pendingDeepLinkAction, workspaces.length, setSection]);

  useEffect(() => {
    ensureUpdateChecked();
  }, []);

  useEffect(() => {
    consumeDeepLink();
    const onVisibility = (): void => {
      if (document.visibilityState === 'visible') {
        consumeDeepLink();
        // 回到前台顺便看一眼新版本；内部有 6 小时节流，不会每次打接口。
        ensureUpdateChecked();
        if (!isConnected && snapshot?.activeId && !factBusy) void retryProbe();
        else void retryWorkspaces();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    const offNewIntent = registerNewIntentHandler(consumeDeepLink);
    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      offNewIntent();
    };
  }, [consumeDeepLink, retryWorkspaces, isConnected, snapshot?.activeId, factBusy]);

  useEffect(() => {
    let active = true;
    let unlistenActivity: (() => void) | null = null;
    let unlistenNotice: (() => void) | null = null;
    void listen('axon://session-activity', () => void retryWorkspaces()).then((fn) => {
      if (active) unlistenActivity = fn;
      else fn();
    });
    void listen<LocalNoticePayload>('axon://local-notice', (event) => {
      const payload = event.payload;
      const viewingId =
        sectionRef.current === 'chat' && inSessionDetailRef.current
          ? (selectionRef.current?.sessionId ?? '')
          : '';
      // 用户正停留在该会话正文页时直接吸收，不落进横幅队列，避免稍后切栏时突然弹出旧横幅。
      if (viewingId.length > 0 && payload.sessionId.trim() === viewingId) {
        return;
      }
      setLocalNotice(payload);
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
    if (
      localNotice !== null &&
      section === 'chat' &&
      inSessionDetail &&
      selection !== null &&
      localNotice.sessionId.trim() === selection.sessionId
    ) {
      setLocalNotice(null);
    }
  }, [localNotice, section, inSessionDetail, selection]);

  useEffect(() => {
    if (pendingDeepLinkSession !== null) {
      const matched = findSessionIn(workspaces, pendingDeepLinkSession);
      if (matched !== null) {
        setSelection(selectionOf(matched.ws, matched.session));
        setSection('chat');
        setPendingDeepLinkSession(null);
      }
    }
  }, [workspaces, pendingDeepLinkSession, setSelection, setSection]);

  useEffect(() => {
    void ipc
      .conversationSetActiveSession(selection?.sessionId ?? '', selection?.title ?? '')
      .catch(() => {});
  }, [selection]);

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
  }, [activeWorkspace, workspaces, setWorkspaces, setSelection, setSection]);

  handleCreateDraftRef.current = handleCreateDraft;

  const stageShareText = useCallback((text: string) => {
    const cleaned = text.trim();
    if (cleaned.length > 0) {
      setIncomingShareSource('clipboard');
      setIncomingShareText(cleaned);
    }
  }, []);
  const clearIncomingShareText = useCallback(() => setIncomingShareText(null), []);
  const clearIncomingShareAttachment = useCallback(() => setIncomingShareAttachment(null), []);
  const dismissLocalNotice = useCallback(() => setLocalNotice(null), []);

  return {
    sessionReloadRef,
    incomingShareText,
    incomingShareSource,
    stageShareText,
    clearIncomingShareText,
    incomingShareAttachment,
    clearIncomingShareAttachment,
    localNotice,
    dismissLocalNotice,
    actionNotice,
    theme,
    toggleTheme,
    notificationsEnabled,
    toggleNotifications,
    activeWorkspace,
    personaName,
    personaRole,
    personaReady,
    personaVisuals,
    userName,
    portraitUrl,
    userAvatarUrl,
    originBar,
    openSessionById,
    handleCreateDraft,
  };
}
