import type { IslandRuntimeSyncState } from '@axon/ui-core/ipcPreferences';
import type { LivingPortraitMood } from '@axon/ui-core/components/persona/LivingPortrait';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import type { WakeListenerStatus } from '@axon/ui-core/speech/wakeWord';
import type { IslandPreferences, WorkspaceItem } from '@axon/ui-core/types';
import type { IslandRecentNotice, StagedIslandFile } from './IslandDrawer';

/*
 * 独立系统级桌面灵动岛的纯模型与派生辅助。
 *
 * 从 CompanionIslandApp.tsx 拆出，使容器组件专注于状态协调与事件桥接，
 * 纯函数可直接被单测锁定且无需加载 React DOM。
 */

/** 灵动岛单个拖放/粘贴附件的体积上限（64 MiB，与网关 `/meta.uploadLimitBytes` 同源）。 */
export const MAX_ISLAND_ATTACHMENT_BYTES = 64 * 1024 * 1024;

export const DEFAULT_ISLAND_PREFS: IslandPreferences = {
  enabled: true,
  edge: 'top',
  offsetPermille: 5_000,
  draggable: true,
  autoSleep: false,
  notificationSound: 'bubble',
  wakeWordEnabled: false,
  wakeWords: ['知微', '小知'],
};

export const EMPTY_ISLAND_SYNC_STATE: IslandRuntimeSyncState = {
  workspaceId: null,
  workspaceName: null,
  sessionId: null,
  sessionTitle: null,
  destination: null,
  working: false,
  workingText: null,
  workingDetail: null,
  planProgress: null,
  workingStartedAtMs: null,
  canInterrupt: false,
  lastReplyPreview: null,
  mainFocused: false,
  pendingQuestion: null,
  gatewayAvailable: true,
};

export interface ResolvedSessionTarget {
  workspaceId: string;
  sessionId: string;
  destination: string;
}

/** 判定当前灵动岛是否应进入极限吸边隐身态（纯函数，便于单测锁定）。 */
export function shouldTuckIsland(params: {
  autoSleep: boolean;
  mainFocused: boolean;
  expanded: boolean;
  hasAlert: boolean;
  hovered: boolean;
  dragOver: boolean;
  voiceActive: boolean;
}): boolean {
  // 正在直接交互（展开抽屉、消息横幅、鼠标聚焦、拖入文件、语音通话）时绝不自动收起。
  if (params.expanded || params.hasAlert || params.hovered || params.dragOver || params.voiceActive) {
    return false;
  }
  // 主窗在前台聚焦，或用户开启「贴边自动隐身」时（即便后台正在执行任务），均自动极限吸边隐身。
  return params.mainFocused || params.autoSleep;
}

/** 从主窗同步态与本地兜底目标中原子解析当前可用会话，绝不拼出跨工作区的错配组合。 */
export function resolveActiveIslandTarget(
  syncState: Pick<IslandRuntimeSyncState, 'workspaceId' | 'sessionId' | 'destination'>,
  fallbackTarget: ResolvedSessionTarget | null,
): ResolvedSessionTarget | null {
  if (syncState.workspaceId && syncState.sessionId && syncState.destination) {
    return {
      workspaceId: syncState.workspaceId,
      sessionId: syncState.sessionId,
      destination: syncState.destination,
    };
  }
  if (
    fallbackTarget !== null &&
    (syncState.workspaceId === null || fallbackTarget.workspaceId === syncState.workspaceId)
  ) {
    return fallbackTarget;
  }
  return null;
}

/** 按优先级从工作区清单中挑选目标工作区及最新一条未归档正式会话（纯函数，绝不新建会话）。 */
export function pickWorkspaceSessionTarget(
  workspaces: readonly WorkspaceItem[],
  preferredWorkspaceId: string | null,
): { workspace: WorkspaceItem | null; existing: ResolvedSessionTarget | null } {
  const workspace =
    (preferredWorkspaceId !== null
      ? workspaces.find((item) => item.id === preferredWorkspaceId)
      : undefined) ??
    workspaces.find((item) => item.active) ??
    workspaces[0] ??
    null;
  if (workspace === null) {
    return { workspace: null, existing: null };
  }
  const latest = workspace.sessions.find((session) => !session.archived && !session.draft);
  if (latest !== undefined) {
    return {
      workspace,
      existing: {
        workspaceId: workspace.id,
        sessionId: latest.id,
        destination: latest.destination,
      },
    };
  }
  // 当前工作区尚无正式会话时，安全兜底查找其余工作区的最新正式会话（供语音唤醒 ASR 校验使用）。
  for (const fallbackWs of workspaces) {
    const candidate = fallbackWs.sessions.find((session) => !session.archived && !session.draft);
    if (candidate !== undefined) {
      return {
        workspace,
        existing: {
          workspaceId: fallbackWs.id,
          sessionId: candidate.id,
          destination: candidate.destination,
        },
      };
    }
  }
  return { workspace, existing: null };
}

/** 按路径去重追加暂存附件清单（纯函数）。 */
export function mergeStagedFiles(
  existing: readonly StagedIslandFile[],
  incoming: readonly StagedIslandFile[],
): StagedIslandFile[] {
  const next = [...existing];
  for (const item of incoming) {
    if (!next.some((entry) => entry.path === item.path)) {
      next.push({ name: item.name, path: item.path });
    }
  }
  return next;
}

/** 读取拖入的浏览器 File 对象为纯 Base64 字符串。 */
export function readFileAsBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : '';
      const comma = result.indexOf(',');
      resolve(comma >= 0 ? result.slice(comma + 1) : result);
    };
    reader.onerror = () => reject(new Error('读取文件失败'));
    reader.readAsDataURL(file);
  });
}

/** 超过上限的附件提示文案。 */
export function formatIslandFileTooLarge(name: string): string {
  return `「${name}」超过 64 MiB 上限，请改用更小的文件`;
}

/** 按语音相位、待确认问题、运行态与连接健康推导活态头像表达相位。 */
export function deriveIslandMood(
  voicePhase: VoicePhase,
  syncState: Pick<IslandRuntimeSyncState, 'pendingQuestion' | 'working' | 'gatewayAvailable'>,
): LivingPortraitMood {
  if (voicePhase === 'speaking') return 'speaking';
  if (voicePhase === 'listening') return 'listening';
  if (voicePhase === 'interrupted' || syncState.pendingQuestion !== null) return 'attention';
  if (syncState.working || voicePhase === 'thinking' || voicePhase === 'arming') return 'thinking';
  return syncState.gatewayAvailable ? 'idle' : 'offline';
}

/** 按语音相位、运行态、最近轮次回执推导折叠态胶囊副文案（唤醒态由头像微标承担，不占文字位）。 */
export function derivePillStatusLine(
  voicePhase: VoicePhase,
  syncState: Pick<IslandRuntimeSyncState, 'pendingQuestion' | 'working' | 'workingText' | 'gatewayAvailable'>,
  recentNotice: IslandRecentNotice | null,
  _wakeStatus?: WakeListenerStatus,
): string {
  if (voicePhase === 'speaking') return '语音回复中';
  if (voicePhase === 'listening') return '正在聆听…';
  if (voicePhase === 'arming') return '正在接通通话…';
  if (voicePhase === 'thinking') return '语音思考中…';
  if (voicePhase === 'interrupted') return '已打断，请继续';
  if (syncState.pendingQuestion !== null) return '等待确认';
  if (syncState.working) return syncState.workingText || '处理中…';
  if (!syncState.gatewayAvailable) return '服务未连接';
  if (recentNotice !== null) {
    const prefix =
      recentNotice.status === 'failed'
        ? '失败'
        : recentNotice.status === 'interrupted'
          ? '已中断'
          : '完成';
    return `${prefix} · ${recentNotice.title}`;
  }
  return '随时待命';
}

/** 左右停靠竖向窄条的 2-3 字紧凑状态标签，随真实阶段细化而不只写「处理中」。 */
export function deriveVerticalShortLabel(
  voicePhase: VoicePhase,
  syncState: Pick<IslandRuntimeSyncState, 'pendingQuestion' | 'working' | 'workingText' | 'gatewayAvailable'>,
  recentNotice: IslandRecentNotice | null,
  dragOver: boolean,
): string {
  if (dragOver) return '松手';
  if (voicePhase === 'speaking') return '播报';
  if (voicePhase === 'listening') return '聆听';
  if (voicePhase !== 'idle') return '通话';
  if (syncState.pendingQuestion !== null) return '待确认';
  if (syncState.working) {
    const text = syncState.workingText ?? '';
    if (text.includes('思考')) return '思考中';
    if (text.includes('回复') || text.includes('生成')) return '回复中';
    if (text.includes('工具') || text.includes('命令') || text.includes('文件') || text.includes('搜索') || text.includes('检索')) {
      return '用工具';
    }
    return '处理中';
  }
  if (!syncState.gatewayAvailable) return '离线';
  if (recentNotice !== null) {
    return recentNotice.status === 'failed'
      ? '失败'
      : recentNotice.status === 'interrupted'
        ? '已中断'
        : '已完成';
  }
  return '待命';
}
