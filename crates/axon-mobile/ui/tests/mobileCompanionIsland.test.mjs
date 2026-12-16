import test from 'node:test';
import assert from 'node:assert/strict';
import {
  findRunningSessions,
  parsePlanProgressRatio,
  resolveMobileIslandState,
  summarizePendingQuestions,
} from '../src/components/mobileIslandModel.ts';
import {
  getCallControlSnapshot,
  markCallStarted,
  resetCallControlState,
  setCallControls,
  setCallMuted,
  setCallStarting,
  triggerCallCommitUtterance,
  triggerCallInterrupt,
  triggerCallToggleMute,
} from '../src/components/callControlStore.ts';

function makeWorkspace(id, name, sessions) {
  return {
    id,
    name,
    path: `/work/${name}`,
    active: false,
    sessions,
  };
}

function makeSession(overrides) {
  return {
    id: 's1',
    title: '测试会话',
    destination: 'app',
    channel: 'mobile',
    updated_at: 1700000100,
    running: false,
    archived: false,
    pinned: false,
    pending: false,
    draft: false,
    interaction_count: 1,
    pending_question_count: 0,
    ...overrides,
  };
}

const EMPTY_TURN_PROGRESS = {
  sessionId: null,
  working: false,
  stage: null,
  detail: null,
  planProgress: null,
  startedAtMs: null,
  canInterrupt: false,
  lastReplyPreview: null,
};

function baseInput(overrides = {}) {
  return {
    enabled: true,
    isConnected: true,
    section: 'chat',
    activeSessionId: null,
    inSessionDetail: false,
    callActive: false,
    callMinimized: false,
    callPhase: 'idle',
    callMuted: false,
    callStartedAtMs: null,
    workspaces: [],
    turnProgress: EMPTY_TURN_PROGRESS,
    localNotice: null,
    ...overrides,
  };
}

test('summarizePendingQuestions: 汇总未归档会话的待确认数并按更新时间取最新目标', () => {
  const workspaces = [
    makeWorkspace('w1', 'axon-code', [
      makeSession({
        id: 's-old',
        title: '旧会话',
        updated_at: 1700000050,
        pending_question_count: 1,
      }),
      makeSession({
        id: 's-archived',
        title: '已归档会话',
        archived: true,
        updated_at: 1700000300,
        pending_question_count: 3,
      }),
    ]),
    makeWorkspace('w2', 'mobile', [
      makeSession({
        id: 's-new',
        title: '最新待答会话',
        updated_at: 1700000200,
        pending_question_count: 2,
      }),
    ]),
  ];

  const all = summarizePendingQuestions(workspaces);
  assert.equal(all.totalCount, 3);
  assert.equal(all.firstTarget?.session.id, 's-new');
  assert.equal(all.firstTarget?.workspace.id, 'w2');

  const excluded = summarizePendingQuestions(workspaces, 's-new');
  assert.equal(excluded.totalCount, 1);
  assert.equal(excluded.firstTarget?.session.id, 's-old');
});

test('findRunningSessions: 仅返回未归档的运行中会话并按最近更新降序排列', () => {
  const workspaces = [
    makeWorkspace('w1', 'repo-a', [
      makeSession({ id: 'r1', running: true, updated_at: 1700000090 }),
      makeSession({ id: 'r-arch', running: true, archived: true, updated_at: 1700000190 }),
      makeSession({ id: 'idle', running: false, updated_at: 1700000290 }),
    ]),
    makeWorkspace('w2', 'repo-b', [
      makeSession({ id: 'r2', running: true, updated_at: 1700000150 }),
    ]),
  ];

  const hits = findRunningSessions(workspaces);
  assert.deepEqual(
    hits.map((item) => item.session.id),
    ['r2', 'r1'],
  );

  const filtered = findRunningSessions(workspaces, 'r2');
  assert.deepEqual(
    filtered.map((item) => item.session.id),
    ['r1'],
  );
});

test('resolveMobileIslandState: 静息与关闭开关时返回 null，避免双顶栏', () => {
  assert.equal(resolveMobileIslandState(baseInput()), null);
  assert.equal(
    resolveMobileIslandState(
      baseInput({
        enabled: false,
        callActive: true,
        callMinimized: true,
        callPhase: 'speaking',
      }),
    ),
    null,
  );
  assert.equal(
    resolveMobileIslandState(
      baseInput({
        isConnected: false,
        localNotice: { title: '完成', body: '已结束', sessionId: 's1' },
      }),
    ),
    null,
  );
});

test('resolveMobileIslandState: 严格遵守优先级 通话最小化 > 跨会话待确认 > 通知横幅 > 后台运行进度', () => {
  const ws = makeWorkspace('w1', 'axon', [
    makeSession({ id: 's-q', title: '确认部署', pending_question_count: 1, running: true }),
    makeSession({ id: 's-run', title: '跑回归', running: true }),
  ]);
  const notice = { title: '回复完成', body: '已通过全部检查', sessionId: 's-run' };

  // 1. 最小化通话压过一切
  const callState = resolveMobileIslandState(
    baseInput({
      workspaces: [ws],
      localNotice: notice,
      callActive: true,
      callMinimized: true,
      callPhase: 'listening',
      callMuted: true,
      callStartedAtMs: 12345,
    }),
  );
  assert.equal(callState?.kind, 'call');
  if (callState?.kind === 'call') {
    assert.equal(callState.muted, true);
    assert.equal(callState.phase, 'listening');
    assert.equal(callState.startedAtMs, 12345);
  }

  // 2. 跨会话待确认压过通知横幅与运行进度
  const questionState = resolveMobileIslandState(
    baseInput({
      workspaces: [ws],
      localNotice: notice,
      section: 'goals',
    }),
  );
  assert.equal(questionState?.kind, 'question');
  if (questionState?.kind === 'question') {
    assert.equal(questionState.totalCount, 1);
    assert.equal(questionState.session.id, 's-q');
  }

  // 3. 当前已停留在待确认会话详情时，不再重复上岛提示同一条提问，转而展示其他告警/进度
  const alertState = resolveMobileIslandState(
    baseInput({
      workspaces: [ws],
      localNotice: notice,
      section: 'chat',
      inSessionDetail: true,
      activeSessionId: 's-q',
    }),
  );
  assert.equal(alertState?.kind, 'alert');

  // 3b. 当前已在查看同一会话详情时，不重复弹出该会话的 localNotice 横幅
  const sameSessionSuppressed = resolveMobileIslandState(
    baseInput({
      workspaces: [makeWorkspace('w1', 'axon', [makeSession({ id: 's-run', title: '跑回归', running: false })])],
      localNotice: notice,
      section: 'chat',
      inSessionDetail: true,
      activeSessionId: 's-run',
    }),
  );
  assert.equal(sameSessionSuppressed, null);

  // 4. 无待确认与告警时，跨页显示实时 turnProgress
  const liveProgressState = resolveMobileIslandState(
    baseInput({
      workspaces: [makeWorkspace('w1', 'axon', [makeSession({ id: 's-run', title: '跑回归', running: true })])],
      section: 'memory',
      turnProgress: {
        sessionId: 's-run',
        working: true,
        stage: '执行命令',
        detail: '运行前端门禁',
        planProgress: '2/4',
        startedAtMs: 1000,
        canInterrupt: true,
        lastReplyPreview: null,
      },
    }),
  );
  assert.equal(liveProgressState?.kind, 'progress');
  if (liveProgressState?.kind === 'progress') {
    assert.equal(liveProgressState.stage, '执行命令');
    assert.equal(liveProgressState.planProgress, '2/4');
    assert.equal(liveProgressState.detail, '运行前端门禁');
  }
});

test('parsePlanProgressRatio: 正确换算步骤进度并拦截非法文本', () => {
  assert.equal(parsePlanProgressRatio(null), null);
  assert.equal(parsePlanProgressRatio(''), null);
  assert.equal(parsePlanProgressRatio('0/0'), null);
  assert.equal(parsePlanProgressRatio('abc'), null);
  assert.equal(parsePlanProgressRatio('0/5'), 0.08);
  assert.equal(parsePlanProgressRatio('2/4'), 0.5);
  assert.equal(parsePlanProgressRatio('5/4'), 1);
});

test('callControlStore: 静音、起呼准备态、开播时间戳保持与真实控制句柄转发', () => {
  resetCallControlState();
  setCallControls(null);

  assert.deepEqual(getCallControlSnapshot(), {
    muted: false,
    startedAtMs: null,
    starting: false,
  });

  setCallStarting(true);
  assert.equal(getCallControlSnapshot().starting, true);

  markCallStarted(1000);
  markCallStarted(5000);
  assert.equal(getCallControlSnapshot().startedAtMs, 1000);

  setCallMuted(true);
  assert.equal(getCallControlSnapshot().muted, true);

  const calls = [];
  setCallControls({
    interrupt: () => calls.push('interrupt'),
    toggleMute: () => calls.push('toggleMute'),
    commitUtterance: () => calls.push('commitUtterance'),
  });
  triggerCallInterrupt();
  triggerCallToggleMute();
  triggerCallCommitUtterance();
  assert.deepEqual(calls, ['interrupt', 'toggleMute', 'commitUtterance']);

  setCallControls(null);
  resetCallControlState();
  assert.deepEqual(getCallControlSnapshot(), {
    muted: false,
    startedAtMs: null,
    starting: false,
  });
});
