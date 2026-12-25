import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { CronJob, DesktopPreferences, NavTab, SettingsSection, WorkspaceItem } from '@axon/ui-core/types';
import * as ipc from '@axon/ui-core/ipc';
import { listenSessionActivity, listenOpenSession } from '@axon/ui-core/sessionEvents';
import { useWindowTitle } from './useWindowTitle';
import { Sidebar } from './components/Sidebar';
import { BasicSettingsPanel } from './components/BasicSettingsPanel';
import { GatewayUnconnected, GatewayUnavailableStage } from '@axon/ui-core/components/GatewayUnconnected';
import { ConversationView } from './components/conversation/ConversationView';
import { ErrorBoundary } from '@axon/ui-core/components/conversation/ErrorBoundary';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import { useConversationMcp } from '@axon/ui-core/conversation/useConversationMcp';
import { useSkillCatalog } from '@axon/ui-core/conversation/skillCatalog';
import { clearedAtSettle, markForNotice } from '@axon/ui-core/conversation/sessionMarks';
import { sameRuntimeFacts, type SessionRuntimeFacts } from '@axon/ui-core/conversation/runtimeFacts';
import { LoadingState, Text } from '@axon/ui-core/components/ui/surfaces';
import { Dialog } from '@axon/ui-core/components/ui/modal';
import { WindowChrome } from './components/ui/WindowChrome';
import { CommandPalette } from './components/ui/CommandPalette';
import { AutomationPage } from '@axon/ui-core/components/AutomationPage';
import { GoalsPage } from '@axon/ui-core/components/goals/GoalsPage';
import {
  cronJobSelection,
  cronSessionSelection,
  goalSessionSelection,
  originBarFor,
} from '@axon/ui-core/sessionOpening';
import { useLastViewRestore } from '@axon/ui-core/useLastViewRestore';
import { useSessionPresence } from '@axon/ui-core/useSessionPresence';
import { buildPaletteItems } from './paletteItems';
import { MemoryPage } from '@axon/ui-core/components/MemoryPage';
import { MemoryNavigation } from '@axon/ui-core/components/MemoryCitationBadge';
import { WorkspaceOverview } from '@axon/ui-core/components/WorkspaceOverview';
import {
  FOCUS_COMPOSER_EVENT,
  FOCUS_COMPOSER_WINDOW_EVENT,
  OPEN_COMMAND_PALETTE_EVENT,
  installDesktopGuards,
} from './desktopGuards';
import { ensureUpdateChecked } from './desktopUpdate';
import { UpdateDialog } from './components/UpdateDialog';
import {
  ensureConnectionLoaded,
  loadConnectionState,
  registerSwitchGuard,
  switchProfile,
  useConnectionFact,
} from '@axon/ui-core/connectionState';
import { useConnectionProbe } from '@axon/ui-core/useConnectionProbe';
import { composerHasDraft } from '@axon/ui-core/composerDraft';
import { OnboardingWindow } from './components/onboarding/OnboardingWindow';
import { notifyDesktopReady, useWindowDynamicSurfaces } from './windowSurfaces';
import { useCompanionIslandBridge } from './useCompanionIslandBridge';
import { useWorkspacesFeed } from '@axon/ui-core/useWorkspacesFeed';

/*
 * 应用外壳：左侧工作区与会话，右侧主区域，设置以浮层弹窗叠加。
 *
 * 壳层持有三件跨视图的状态：当前顶层视图、当前会话目标、右侧栏可见性。
 * 业务数据仍由各视图自行从后端读取，壳层不做缓存也不维护第二份事实。
 */

/** 工作区与会话清单的静默刷新间隔（全壳层唯一一份定时器）。 */
const SESSION_REFRESH_MS = 15000;
/** 侧栏折叠组合键。 */
const SIDEBAR_TOGGLE_KEY = 'b';
/** 设置弹窗组合键。 */
const SETTINGS_KEY = ',';
/** 窗口窄于此值时侧栏自动收成 56px 图标轨。 */
const AUTO_COLLAPSE_WIDTH = 1024;

export const App: React.FC = () => {
  const [currentTab, setCurrentTab] = useState<NavTab>('chat');
  const [memoryId, setMemoryId] = useState<string | null>(null);
  const openMemory = useCallback((id: string) => { setMemoryId(id); setCurrentTab('memory'); }, []);
  /**
   * 用户手动开合的偏好；为空表示「还没表过态」，此时按窗口宽度自动决定。
   *
   * 偏好只活在本会话里：用户把窄窗里的侧栏手动展开之后，它会一直生效，
   * 窗口回宽也不会被自动值顶掉；反之亦然。
   */
  const [sidebarPreference, setSidebarPreference] = useState<boolean | null>(null);
  const sidebarPreferenceGeneration = useRef(0);
  const sidebarWriteQueue = useRef(Promise.resolve());
  /** 窗口是否窄到该自动收起侧栏。 */
  const [autoCollapsed, setAutoCollapsed] = useState(false);
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  /*
   * 连接档案事实：首开引导与侧栏连接胶囊读的是同一份快照，壳层不另存第二份。
   * 探活本身也收敛在一处（useConnectionProbe），壳层只消费它的结论。
   */
  const connection = useConnectionFact();
  /** 还没有可用档案时整个窗口交给首开引导，背后不留可点可读的界面。 */
  const needsOnboarding = connection.snapshot?.needsOnboarding === true;
  const {
    health,
    lastFailure,
    connectionDismissed,
    setConnectionDismissed,
    connectionRef,
    probeGateway,
    refreshConnection,
  } = useConnectionProbe();
  /*
   * 切档确认：输入框有草稿时先问一次。resolve 存在 ref 里，弹窗开关才是 state，
   * 避免把函数塞进 state 后触发不必要的重渲染。
   */
  const [switchPromptOpen, setSwitchPromptOpen] = useState(false);
  const switchResolveRef = useRef<((ok: boolean) => void) | null>(null);
  const [settingsSection, setSettingsSection] = useState<SettingsSection>('general');
  // 启动一律落在首屏：会话目标是本次使用的临时上下文，
  // 自动恢复上次的会话会把「打开应用」变成「接着上次干活」，与首屏语义冲突。
  const [selection, setSelection] = useState<SessionSelection | null>(null);
  const [configRevision, setConfigRevision] = useState(0);
  /**
   * 工作区与会话清单：外壳持有唯一一份（含唯一一条静默轮询），侧栏与命令面板
   * 消费同一份，见 `useWorkspacesFeed`。
   */
  const workspaceFeed = useWorkspacesFeed({
    connected: () => connectionRef.current === true,
    refreshOn: `${selection?.sessionId ?? ''}:${health?.available ?? ''}`,
    intervalMs: SESSION_REFRESH_MS,
  });
  const workspaces = workspaceFeed.workspaces;
  /** 当前会话的运行时事实；归档前需要知道它是不是还在跑。 */
  const [sessionRuntime, setSessionRuntime] = useState<SessionRuntimeFacts | null>(null);
  /**
   * 有新结果的会话：车道标识到终态。
   *
   * 应用在前台时它是系统通知的替代品，看过即清；收进托盘时两者同时出现。
   * 只存最近一次终态，不落盘：它是「这次打开应用期间发生了什么」的提示，
   * 跨启动保留会让旧标识永远挂在那里。
   */
  const [sessionMarks, setSessionMarks] = useState<Record<string, string>>({});
  /** 命令面板是否打开。 */
  const [paletteOpen, setPaletteOpen] = useState(false);
  /** 订阅回调里要读当前选中会话，用 ref 避免每次选择变化都重订阅。 */
  const selectionRef = useRef<SessionSelection | null>(null);
  selectionRef.current = selection;
  /** 订阅回调里要读最新车道清单，理由同上。 */
  const workspacesRef = useRef<WorkspaceItem[]>([]);
  workspacesRef.current = workspaces;

  /** 选中会话即视为已查看：清掉它的状态标识。 */
  const selectSession = useCallback((next: SessionSelection | null) => {
    setSelection(next);
    if (next === null) return;
    setSessionMarks((current) => {
      if (current[next.sessionId] === undefined) return current;
      const next_marks = { ...current };
      delete next_marks[next.sessionId];
      return next_marks;
    });
  }, []);

  /** 页面里的后台会话直达：选中并切到对话页；目标不成立时原地不动。 */
  const openBackgroundSession = useCallback(
    (next: SessionSelection | null) => {
      if (next === null) return;
      selectSession(next);
      setCurrentTab('chat');
    },
    [selectSession],
  );

  // 删除与归档后主区回到首屏；判定与观察集中在一个 hook 里（见 useSessionPresence）。
  useSessionPresence(selection, workspaces, selectSession);

  /*
   * 窗口宽度是这一层唯一的外形事实：窄窗自动收成 56px 图标轨，
   * 让中间内容列拿回整条宽度（页面内容自己滚动，不产生窗口级滚动条）。
   * 用 matchMedia 而不是监听 scroll：断点只在跨越时触发一次，也不参与滚动路径。
   */
  useEffect(() => {
    if (typeof window.matchMedia !== 'function') return undefined;
    const query = window.matchMedia(`(max-width: ${AUTO_COLLAPSE_WIDTH - 1}px)`);
    const apply = () => setAutoCollapsed(query.matches);
    apply();
    /*
     * 两套订阅口径：新引擎走 addEventListener，旧 WebKit（macOS 10.15 的 WKWebView）
     * 只有已废弃的 addListener。三平台都在支持范围内，因此两条路都要留。
     */
    const legacy = query as MediaQueryList & {
      addListener?: (listener: () => void) => void;
      removeListener?: (listener: () => void) => void;
    };
    if (typeof query.addEventListener === 'function') {
      query.addEventListener('change', apply);
      return () => query.removeEventListener('change', apply);
    }
    // MediaQueryList 的旧 WebKit 兼容入口已废弃，但 macOS 10.15 仍只提供它。
    // 这里保留运行时兼容，避免把支持范围收窄到新 WebKit。
    const addLegacyListener = legacy.addListener as unknown as
      | ((listener: () => void) => void)
      | undefined;
    const removeLegacyListener = legacy.removeListener as unknown as
      | ((listener: () => void) => void)
      | undefined;
    addLegacyListener?.call(query, apply);
    return () => removeLegacyListener?.call(query, apply);
  }, []);

  /** 实际开合：用户表过态就听用户的，没表过态才按窗口宽度自动决定。 */
  const isSidebarOpen = sidebarPreference ?? !autoCollapsed;
  const toggleSidebar = useCallback(
    () => {
      const nextCollapsed = isSidebarOpen;
      const generation = ++sidebarPreferenceGeneration.current;
      setSidebarPreference(!nextCollapsed);
      sidebarWriteQueue.current = sidebarWriteQueue.current
        .catch(() => undefined)
        .then(async () => {
          const saved = await ipc.desktopSetSidebarCollapsed(nextCollapsed);
          if (generation === sidebarPreferenceGeneration.current) {
            setSidebarPreference(
              saved.sidebarCollapsed === null ? !nextCollapsed : !saved.sidebarCollapsed,
            );
          }
        })
        .catch(() => {
          if (generation === sidebarPreferenceGeneration.current) {
            setSidebarPreference(nextCollapsed);
          }
        });
    },
    [isSidebarOpen],
  );

  useEffect(() => {
    let cancelled = false;
    void ipc.desktopPreferences()
      .then((preferences: DesktopPreferences) => {
        if (cancelled || sidebarPreferenceGeneration.current !== 0) return;
        setSidebarPreference(
          preferences.sidebarCollapsed === null ? null : !preferences.sidebarCollapsed,
        );
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);

  /*
   * 启动恢复：展开上次打开的工作区并打开它最后一条会话。
   *
   * 事实来自本地状态文件，不向服务端推导；恢复只做一次，之后用户手动收起或换会话，
   * 轮询回来不会抢回选中的那一屏。
   */
  const viewRestore = useLastViewRestore({
    workspaces,
    selection,
    onRestore: selectSession,
  });

  /*
   * 启动即检测一次新版本，并读一次连接档案事实。
   *
   * 更新结论落在两个地方：侧栏底部的入口（确认有新版本时才出现）与设置 › 关于。
   * 一次检测供两处读，因此侧栏不会在用户每次打开应用时各发一遍请求。
   * 连接读数同理，全世界只有 connectionState 那一份；两者都不阻塞首帧：先出界面，
   * 结论回来再落到读数上（主窗口首帧不得以任何网络探测为前置）。
   */
  useEffect(() => {
    ensureUpdateChecked();
    ensureConnectionLoaded();
  }, []);

  /*
   * 通知点击回到对应会话。
   *
   * 系统通知与窗口之间没有直接回调：宿主在窗口重新获得焦点时把车道标识交下来，
   * 会话选择由界面完成（它持有真实工作区与会话清单）。标识不在清单里时什么也不做，
   * 绝不凭空造一条会话出来。
   */
  useEffect(() => {
    let dispose: (() => void) | null = null;
    let cancelled = false;
    void listenOpenSession((sessionId) => {
      for (const workspace of workspacesRef.current) {
        const session = workspace.sessions.find((item) => item.id === sessionId);
        if (session === undefined) continue;
        selectSession({
          workspaceId: workspace.id,
          workspacePath: workspace.path,
          sessionId: session.id,
          destination: session.destination,
          title: session.title,
          channel: session.channel,
          pending: session.pending,
          draft: session.draft,
        });
        return;
      }
    })
      .then((unlisten) => {
        if (cancelled) unlisten();
        else dispose = unlisten;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      dispose?.();
    };
  }, [selectSession]);

  // 轮次结束的推送：标记「有新结果」的会话。
  useEffect(() => {
    let dispose: (() => void) | null = null;
    let cancelled = false;
    void listenSessionActivity((activity) => {
      /*
       * 待答与新结果是两回事，不能共用「看过即清」：判定见 conversation/sessionMarks，
       * 那里同时是它唯一的测试入口。
       */
      const mark = markForNotice(activity, selectionRef.current?.sessionId ?? null);
      if (mark === null) return;
      setSessionMarks((marks) => ({ ...marks, [mark.sessionId]: mark.status }));
    })
      .then((unlisten) => {
        if (cancelled) unlisten();
        else dispose = unlisten;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      dispose?.();
    };
  }, []);

  /** 结算一次切档确认。 */
  const resolveSwitchPrompt = useCallback((ok: boolean) => {
    const resolve = switchResolveRef.current;
    switchResolveRef.current = null;
    setSwitchPromptOpen(false);
    resolve?.(ok);
  }, []);

  // 切档守卫：输入框有未发送正文时先确认一次，三个入口共用这一处。
  useEffect(() => {
    registerSwitchGuard(() => {
      if (!composerHasDraft()) return true;
      return new Promise<boolean>((resolve) => {
        switchResolveRef.current = resolve;
        setSwitchPromptOpen(true);
      });
    });
    return () => registerSwitchGuard(null);
  }, []);

  /** 主区域当前工作区：优先跟随选中的会话，否则取运行态标记的当前工作区。 */
  const activeWorkspace = useMemo(() => {
    if (selection !== null) {
      const matched = workspaces.find((item) => item.id === selection.workspaceId);
      if (matched !== undefined) return matched;
      // Cron 等独立会话的目录可以不在侧栏注册，仍须使用会话的真实工作区。
      if (selection.workspacePath) return {
        id: selection.workspaceId,
        name: selection.workspacePath.split(/[\\/]/).filter(Boolean).pop() ?? selection.workspacePath,
        path: selection.workspacePath,
        active: false,
        removable: false,
        sessions: [],
      } satisfies WorkspaceItem;
      return null;
    }
    return workspaces.find((item) => item.active) ?? workspaces[0] ?? null;
  }, [selection, workspaces]);

  /**
   * 侧栏底栏的常驻辅助读数：MCP 台数与技能条数。
   *
   * 这两项原本挂在对话页指标条上，现在收进连接行：它们是「这台机器上挂着什么」，
   * 与打开哪条会话无关，因此不该跟着会话读数一起在首屏消失。实例由外壳持有唯一一份，
   * 输入坞的 `/mcp` 重载之后侧栏读数与回执读的是同一份结论，不会各说一套。
   */
  const mcp = useConversationMcp(activeWorkspace?.path ?? null);
  const skillCount = useSkillCatalog()?.length ?? null;

  const selectedSession = selection === null ? null :
    activeWorkspace?.sessions.find((session) => session.id === selection.sessionId);
  const hasPendingQuestion = Boolean(
    (selectedSession?.pending_question_count ?? 0) > 0 ||
    (selection && sessionMarks[selection.sessionId]?.startsWith('question_')),
  );
  const selectedRunning = Boolean(
    selectedSession?.running ||
    (selection !== null && sessionRuntime?.sessionId === selection.sessionId && sessionRuntime.turnRunning),
  );
  const baseTitle = selectedSession?.title || selection?.title;
  // 待答与运行状态用文字前缀表达：窗口标题栏里不放彩色表情符号，与侧栏的状态语言同源。
  const windowTitle = selection === null
    ? undefined
    : hasPendingQuestion
      ? `待答 · ${baseTitle}`
      : selectedRunning
        ? `运行中 · ${baseTitle}`
        : baseTitle;

  useWindowTitle(windowTitle);

  /*
   * 桌面外壳三件装配（互不阻塞，各自回收自己的监听）：
   * 1. 浏览器特征压制：右键菜单、刷新、打印、查看源码与开发者工具；
   * 2. 窗口动态表面：焦点与最大化只在侧栏容器上落属性，不动根节点；
   * 3. 首帧就绪：渲染完成才告诉宿主显示窗口，白底闪烁与窗口瞬移都不会出现。
   */
  useEffect(() => installDesktopGuards(), []);
  // 侧栏在展开与图标轨之间切换时会整棵换掉，容器换了要重新落一次状态。
  useWindowDynamicSurfaces(`${isSidebarOpen}:${currentTab}`);
  useEffect(() => {
    void notifyDesktopReady();
  }, []);

  /*
   * 全局快捷键（Ctrl + Alt + Space）唤回窗口后的落点：回到对话页，并把焦点交给输入坞。
   * 宿主只负责显示窗口与推送，具体落点由界面决定（它才知道当前视图与输入坞在哪）。
   */
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void import('@tauri-apps/api/event')
      .then(({ listen }) => listen(FOCUS_COMPOSER_EVENT, () => {
        setCurrentTab('chat');
        window.dispatchEvent(new CustomEvent(FOCUS_COMPOSER_WINDOW_EVENT));
      }))
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  /** 命令面板的打开手势来自全局压制器（Ctrl + K 与 Ctrl + F 都翻译到同一条事件）。 */
  useEffect(() => {
    const openPalette = () => setPaletteOpen(true);
    window.addEventListener(OPEN_COMMAND_PALETTE_EVENT, openPalette);
    return () => window.removeEventListener(OPEN_COMMAND_PALETTE_EVENT, openPalette);
  }, []);

  /*
   * 待答标识的清除：这条会话已经没有在等回答的提问了。
   *
   * 标识说明的是「有事等你做」而不是「有新结果没看」，因此它不随开关会话消失，
   * 只随提问结算消失；结算事实来自会话视图，因此前台一问完标识就落。
   */
  useEffect(() => {
    const sessionId = clearedAtSettle(
      sessionMarks,
      sessionRuntime?.sessionId ?? null,
      sessionRuntime?.hasPendingQuestion ?? true,
    );
    if (sessionId === null) return;
    setSessionMarks((marks) => {
      const next = { ...marks };
      delete next[sessionId];
      return next;
    });
  }, [sessionMarks, sessionRuntime]);

  /*
   * 登记当前会话：系统通知的标题与点击跳转都按它归属，会话一换就必须跟着写。
   * 标题取车道清单里的最新值（重命名后仍正确），清单里还没有这条会话时回落到
   * 选中项自带的名字；没有选中会话时显式清空，免得通知挂到上一条会话上。
   */
  useEffect(() => {
    const sessionId = selection?.sessionId ?? '';
    const title = selectedSession?.title ?? selection?.title ?? '';
    void ipc.conversationSetActiveSession(sessionId, title).catch(() => undefined);
  }, [selection, selectedSession?.title]);

  /** 打开设置并定位到指定分区。 */
  const openSettingsAt = useCallback((target: SettingsSection) => {
    setSettingsSection(target);
    setIsSettingsOpen(true);
  }, []);

  const { heroPendingQuestion } = useCompanionIslandBridge({
    workspaces, activeWorkspace, selection, sessionTitle: selectedSession?.title ?? null,
    sessionRuntime, health, configRevision, onSelectSession: selectSession, onOpenSettingsAt: openSettingsAt,
    onWorkspacesChange: workspaceFeed.setWorkspaces, onRefreshWorkspaces: workspaceFeed.retry,
  });

  /** 命令面板候选：清单与动作由 `paletteItems` 独占，壳层只注入依赖。 */
  const paletteItems = useMemo(
    () =>
      buildPaletteItems({
        workspaces,
        profiles: connection.snapshot?.profiles ?? [],
        navigate: setCurrentTab,
        openSettingsAt,
        switchProfile: (profileId) => {
          void switchProfile(profileId);
        },
        selectSession,
      }),
    [connection.snapshot, openSettingsAt, selectSession, workspaces],
  );

  /** 接收会话视图上报的运行态事实（按值比较防止自激循环）。 */
  const applyRuntimeFacts = useCallback((facts: SessionRuntimeFacts) => {
    setSessionRuntime((previous) => (sameRuntimeFacts(previous, facts) ? previous : facts));
  }, []);

  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      /*
       * 首开引导独占整屏：背后的侧栏与设置面板都不渲染，快捷键也不能绕过它把
       * 那些界面叫出来。判据与渲染分支同源，两处不会分叉。
       */
      if (needsOnboarding) return;
      const modifier = event.ctrlKey || event.metaKey;
      if (!modifier) return;
      if (event.key.toLowerCase() === SIDEBAR_TOGGLE_KEY) {
        event.preventDefault();
        toggleSidebar();
      } else if (event.key === SETTINGS_KEY) {
        event.preventDefault();
        setIsSettingsOpen(true);
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [toggleSidebar, needsOnboarding]);

  // 零档案：整个窗口交给整屏引导，主界面一块都不渲染，因此没有可点可读的背后内容。
  if (needsOnboarding) {
    return <OnboardingWindow onDone={() => void loadConnectionState()} />;
  }

  return (
    // 外层是沉底托盘（bg-sidebar），主工作区是嵌在托盘里的圆角舞台（Inset Sheet）。
    // 托盘同时承载系统材质：材质可用时它取半透色，失焦或最大化立刻退回实色。
    <div className="app-shell-tray h-full w-full flex overflow-clip">
      <Sidebar
        currentTab={currentTab}
        onSelectTab={setCurrentTab}
        isOpen={isSidebarOpen}
        onToggleSidebar={toggleSidebar}
        onOpenSettings={() => setIsSettingsOpen(true)}
        onOpenConnection={() => openSettingsAt('connection')}
        health={health}
        onSelectSession={selectSession}
        selectedSessionId={selection?.sessionId ?? null}
        sessionMarks={sessionMarks}
        runtime={sessionRuntime}
        mcpReading={mcp.reading}
        skillCount={skillCount}
        preferredWorkspaceId={viewRestore.preferredWorkspaceId}
        expandedWorkspaceIds={viewRestore.expandedWorkspaceIds}
        onExpandedChange={viewRestore.rememberExpanded}
        workspaces={workspaces}
        workspacesLoaded={workspaceFeed.loaded}
        workspacesError={workspaceFeed.error}
        onWorkspacesChange={workspaceFeed.setWorkspaces}
        onRefreshWorkspaces={workspaceFeed.retry}
      />

      {/*
        主舞台。窗口三键画在这块舞台的顶栏里，而不是托盘外框上：按钮与标题栏同属
        一个表面，才读得成「一体的窗口」，否则它们像贴在边框外的附件。
        舞台自己只保留一圈发丝描边，不再叠投影：外框已有系统窗口阴影，
        两道阴影并排会把窗口读成框套框。
      */}
      <div className="relative flex-1 min-w-0 my-1.5 mr-1.5 ml-0 flex flex-col rounded-[12px] bg-canvas hairline border-border-hairline overflow-clip">
        <WindowChrome />
        {/*
          静态微晶纹理：一张 64x64 的 Base64 PNG 平铺，单次采样、零实时滤镜。
          它盖在画布之上、正文之下感觉不到存在，但能抹掉大面积纯色与毛玻璃背景下的
          色彩断层，读起来像阳极氧化铝表面而不是一块纯色塑料。
        */}
        <span aria-hidden="true" className="noise-underlay absolute inset-0" />
        {/*
          视图切换只动 opacity 与 transform：`key` 换掉整块内容，入场动画由
          `.view-swap-in` 承担，因此切页没有白屏，也不会有上一屏残影。
        */}
        <MemoryNavigation.Provider value={openMemory}>
        <div key={currentTab} className="view-swap-in flex-1 min-h-0 min-w-0 flex">
        {health === null ? (
          <main className="flex-1 min-w-0 h-full flex flex-col bg-canvas">
            <div data-tauri-drag-region className="h-10 shrink-0" />
            <div className="flex-1 flex items-center justify-center">
              <LoadingState label="正在连接 Axon 后台服务" />
            </div>
          </main>
        ) : !health.available ? (
          <GatewayUnavailableStage
            health={health}
            detail={lastFailure}
            onRetry={async () => {
              await refreshConnection();
              if (connectionRef.current === true) await workspaceFeed.retry();
            }}
            onOpenSettings={() => openSettingsAt('connection')}
          />
        ) : currentTab === 'workspace' ? (
          <WorkspaceOverview />
        ) : currentTab === 'automation' ? (
          <AutomationPage
            onOpenSession={(job: CronJob) => openBackgroundSession(cronJobSelection(job))}
            /* 会话列表直达：带上工作区、投递目标与模型事实，与目标看板同一套口径。 */
            onOpenSessionTarget={(target) => openBackgroundSession(cronSessionSelection(target))}
          />
        ) : currentTab === 'memory' ? (
          <MemoryPage connected={health.available} defaultWorkspacePath={activeWorkspace?.path}
            initialMemoryId={memoryId} onConsumeInitialMemoryId={() => setMemoryId(null)} />
        ) : currentTab === 'goals' ? (
          <GoalsPage
            /* 目标执行会话交给主舞台：与自动化页共用同一套 session 目标口径。 */
            onOpenSession={(target) => openBackgroundSession(goalSessionSelection(target))}
          />
        ) : (
          <ErrorBoundary>
            <ConversationView
              selection={selection}
              workspace={activeWorkspace}
              configRevision={configRevision}
              onSelectSession={selectSession}
              onRuntimeFacts={applyRuntimeFacts}
              originBar={originBarFor(selection, setCurrentTab, selectSession)}
              mcp={mcp}
              heroPendingQuestion={heroPendingQuestion}
            />
          </ErrorBoundary>
        )}
        </div>
        </MemoryNavigation.Provider>
      </div>

      {health !== null && !health.available && (
        <GatewayUnconnected
          health={health}
          detail={lastFailure}
          open={!connectionDismissed && !isSettingsOpen}
          onClose={() => setConnectionDismissed(true)}
          /*
           * 与主舞台那张断连页同一套重试：网关可用性与连接档案读数一起复探。
           * 只探可用性时，正文已经接回来了，侧栏胶囊却还停在「连不上」；
           * 那条读数走的是另一份快照，不跟着可用性自己变。
           */
          onRetry={async () => {
            await refreshConnection();
            if (connectionRef.current === true) await workspaceFeed.retry();
          }}
          onOpenSettings={() => {
            setConnectionDismissed(true);
            openSettingsAt('connection');
          }}
        />
      )}

      {!needsOnboarding && (
        <>
          <CommandPalette
            open={paletteOpen}
            onClose={() => setPaletteOpen(false)}
            items={paletteItems}
          />

          <BasicSettingsPanel
            open={isSettingsOpen}
            onClose={() => {
              setIsSettingsOpen(false);
              setConfigRevision((value) => value + 1);
              void probeGateway();
            }}
            onConfigChanged={() => setConfigRevision((value) => value + 1)}
            initialSection={settingsSection}
          />
          <UpdateDialog />
        </>
      )}

      {/*
        切档确认：切档以重启应用实现，输入坞里没发出去的内容会丢。
        三个入口都经 `switchProfile` 的守卫走到这里，因此确认只在一处实现。
      */}
      <Dialog
        open={switchPromptOpen}
        onClose={() => resolveSwitchPrompt(false)}
        title="切换连接档案"
        primary={{ label: '仍然切换', onClick: () => resolveSwitchPrompt(true) }}
        secondary={{ label: '取消', onClick: () => resolveSwitchPrompt(false) }}
      >
        <Text tone="secondary" size="sm" className="block">
          输入框里还有未发送的内容。切换档案会重启应用，这些内容会丢失。
        </Text>
      </Dialog>
    </div>
  );
};
