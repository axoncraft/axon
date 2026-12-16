import type { TurnProgressSnapshot } from '@axon/ui-core/conversation/turnProgress';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import type { SessionItem, WorkspaceItem } from '@axon/ui-core/types';
import type { LocalNoticePayload } from './MobileNavigationShell';
import type { MobileNavSection } from './MobileNavDrawer';

/*
 * 移动端「App 内随身微岛」纯状态裁决模型。
 *
 * 静息时返回 null（彻底隐藏，不与 52px 顶栏叠双头），有跨页活跃事实时按严格优先级返回唯一形态：
 * 1. 通话最小化悬浮条（call）：用户主动收成微岛时最高优先，支持一键静音、挂断或还原全屏；
 * 2. 跨会话待确认提问（question）：非当前正在查看的会话有待答提问时亮琥珀点，一键直达速答；
 * 3. 应用内活态消息横幅（alert）：展示完成/待确认结果并可直达会话，6.5 秒自动收口且支持上滑关闭；
 * 4. 跨页后台运行进度（progress）：离开运行会话浏览其他页面或会话时展示实时阶段与计划进度。
 */

export interface PendingQuestionHit {
  workspace: WorkspaceItem;
  session: SessionItem;
  count: number;
}

export interface PendingQuestionSummary {
  totalCount: number;
  firstTarget: PendingQuestionHit | null;
}

export type MobileIslandState =
  | {
      kind: 'call';
      phase: VoicePhase;
      muted: boolean;
      startedAtMs: number | null;
    }
  | {
      kind: 'question';
      totalCount: number;
      workspace: WorkspaceItem;
      session: SessionItem;
    }
  | {
      kind: 'progress';
      sessionId: string;
      workspace: WorkspaceItem | null;
      session: SessionItem | null;
      title: string;
      stage: string;
      detail: string | null;
      planProgress: string | null;
      runningCount: number;
    }
  | {
      kind: 'alert';
      notice: LocalNoticePayload;
    };

export interface MobileIslandResolveInput {
  enabled: boolean;
  isConnected: boolean;
  section: MobileNavSection;
  activeSessionId: string | null;
  inSessionDetail: boolean;
  callActive: boolean;
  callMinimized: boolean;
  callPhase: VoicePhase;
  callMuted: boolean;
  callStartedAtMs: number | null;
  workspaces: readonly WorkspaceItem[];
  turnProgress: TurnProgressSnapshot;
  localNotice: LocalNoticePayload | null;
}

function questionCountOf(session: SessionItem): number {
  const raw = session.pending_question_count;
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw <= 0) return 0;
  return Math.floor(raw);
}

/** 汇总所有未归档会话中的待确认提问总数，并按最近活跃顺序定位首条目标会话。 */
export function summarizePendingQuestions(
  workspaces: readonly WorkspaceItem[],
  excludeSessionId: string | null = null,
): PendingQuestionSummary {
  let totalCount = 0;
  let firstTarget: PendingQuestionHit | null = null;

  for (const workspace of workspaces) {
    for (const session of workspace.sessions) {
      if (session.archived) continue;
      if (excludeSessionId !== null && session.id === excludeSessionId) continue;
      const count = questionCountOf(session);
      if (count <= 0) continue;
      totalCount += count;
      if (
        firstTarget === null ||
        (session.updated_at ?? 0) > (firstTarget.session.updated_at ?? 0)
      ) {
        firstTarget = { workspace, session, count };
      }
    }
  }
  return { totalCount, firstTarget };
}

/** 查找未归档且正在后台运行的会话（按排除当前查看会话可选过滤）。 */
export function findRunningSessions(
  workspaces: readonly WorkspaceItem[],
  excludeSessionId: string | null = null,
): Array<{ workspace: WorkspaceItem; session: SessionItem }> {
  const hits: Array<{ workspace: WorkspaceItem; session: SessionItem }> = [];
  for (const workspace of workspaces) {
    for (const session of workspace.sessions) {
      if (session.archived || !session.running) continue;
      if (excludeSessionId !== null && session.id === excludeSessionId) continue;
      hits.push({ workspace, session });
    }
  }
  hits.sort((a, b) => (b.session.updated_at ?? 0) - (a.session.updated_at ?? 0));
  return hits;
}

/** 裁决当前应展示的 App 内随身微岛形态；静息或关闭时返回 null。 */
export function resolveMobileIslandState(
  input: MobileIslandResolveInput,
): MobileIslandState | null {
  if (!input.enabled) return null;

  // 1. 最小化语音通话条：只要通话仍活跃且被用户收成微岛，始终最高优先。
  if (input.callActive && input.callMinimized) {
    return {
      kind: 'call',
      phase: input.callPhase,
      muted: input.callMuted,
      startedAtMs: input.callStartedAtMs,
    };
  }

  if (!input.isConnected) return null;

  const viewingSessionId =
    input.section === 'chat' && input.inSessionDetail ? input.activeSessionId : null;

  // 2. 跨会话待确认提问：当前未停留在该会话详情页时立刻上岛提示，支持一键直达确认。
  const pending = summarizePendingQuestions(input.workspaces, viewingSessionId);
  if (pending.totalCount > 0 && pending.firstTarget !== null) {
    return {
      kind: 'question',
      totalCount: pending.totalCount,
      workspace: pending.firstTarget.workspace,
      session: pending.firstTarget.session,
    };
  }

  // 3. 应用内新消息横幅：与桌面 IslandAlertCard 同源语义，当前已在看同一会话时不再重复打扰。
  if (
    input.localNotice !== null &&
    (viewingSessionId === null || input.localNotice.sessionId.trim() !== viewingSessionId)
  ) {
    return {
      kind: 'alert',
      notice: input.localNotice,
    };
  }

  // 4. 跨页/后台运行进度：当用户不在该运行会话正文页时，将实时阶段或后台活跃会话挂上微岛。
  const runningElsewhere = findRunningSessions(input.workspaces, viewingSessionId);
  const liveProgressApplies =
    input.turnProgress.working &&
    input.turnProgress.sessionId !== null &&
    input.turnProgress.sessionId !== viewingSessionId;

  if (liveProgressApplies && input.turnProgress.sessionId !== null) {
    const matched = runningElsewhere.find(
      (item) => item.session.id === input.turnProgress.sessionId,
    );
    return {
      kind: 'progress',
      sessionId: input.turnProgress.sessionId,
      workspace: matched?.workspace ?? null,
      session: matched?.session ?? null,
      title: matched?.session.title || '后台会话运行中',
      stage: input.turnProgress.stage || '正在推进',
      detail: input.turnProgress.detail,
      planProgress: input.turnProgress.planProgress,
      runningCount: Math.max(1, runningElsewhere.length),
    };
  }

  if (runningElsewhere.length > 0) {
    const lead = runningElsewhere[0];
    return {
      kind: 'progress',
      sessionId: lead.session.id,
      workspace: lead.workspace,
      session: lead.session,
      title: lead.session.title || lead.workspace.name,
      stage:
        runningElsewhere.length > 1
          ? `${runningElsewhere.length} 个会话运行中`
          : '后台执行中',
      detail: lead.workspace.name,
      planProgress: null,
      runningCount: runningElsewhere.length,
    };
  }

  return null;
}

/** 根据计划步骤文本（如 "2/5"）计算进度条横向缩放比例（0.08..1）。 */
export function parsePlanProgressRatio(planProgress: string | null): number | null {
  if (planProgress === null) return null;
  const match = /^\s*(\d+)\s*\/\s*(\d+)\s*$/.exec(planProgress);
  if (match === null) return null;
  const done = Number(match[1]);
  const total = Number(match[2]);
  if (!Number.isFinite(done) || !Number.isFinite(total) || total <= 0) return null;
  return Math.max(0.08, Math.min(1, done / total));
}
