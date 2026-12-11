import test from 'node:test';
import assert from 'node:assert/strict';
import {
  GOAL_MOBILE_TABS,
  MOBILE_GROUP_ORDER,
  countMobileTabs,
  mobileGoalCue,
  mobileGoalGroups,
  mobileSessionBlockedHint,
  mobileTabEmptyCopy,
  mobileTabSlice,
  sortMobileGoals,
} from '@axon/ui-core/goals/model';

function card(overrides = {}) {
  return {
    goalId: 'goal-1',
    title: '优化移动端目标看板',
    status: 'active',
    revision: 1,
    objectivePreview: '改用页签与自适应流式卡片提升窄屏可读性',
    stepCount: 3,
    nextStep: '实现状态页签条',
    waitingReason: null,
    priority: 0,
    deadlineMs: null,
    scopeKind: 'workspace',
    workspaceId: 'ws-1',
    workspaceName: 'axon-code',
    workspacePath: '/repo/axon-code',
    createdAtMs: 1_000,
    updatedAtMs: 2_000,
    lastActivityAtMs: 3_000,
    latestExecution: {
      executionId: 'exec-1',
      status: 'running',
      attempt: 1,
      sessionId: 'goal-session-1',
      hasTranscript: true,
      createdAtMs: 1_000,
      updatedAtMs: 2_000,
    },
    latestResult: null,
    ...overrides,
  };
}

test('移动端页签顺序与全部页签下的分组紧要序符合契约', () => {
  assert.deepEqual(
    GOAL_MOBILE_TABS.map((tab) => [tab.id, tab.label]),
    [
      ['all', '全部'],
      ['running', '进行中'],
      ['proposed', '待开始'],
      ['paused', '已暂停'],
      ['settled', '已结束'],
    ],
  );
  assert.deepEqual(MOBILE_GROUP_ORDER, ['running', 'paused', 'proposed', 'settled']);
});

test('页签计数正确聚合七态并归入五档页签', () => {
  const goals = [
    card({ goalId: 'g1', status: 'proposed' }),
    card({ goalId: 'g2', status: 'active' }),
    card({ goalId: 'g3', status: 'waiting' }),
    card({ goalId: 'g4', status: 'paused' }),
    card({ goalId: 'g5', status: 'completed' }),
    card({ goalId: 'g6', status: 'failed' }),
    card({ goalId: 'g7', status: 'cancelled' }),
  ];
  assert.deepEqual(countMobileTabs(goals), {
    all: 7,
    running: 2,
    proposed: 1,
    paused: 1,
    settled: 3,
  });
});

test('移动端组内按最近活动降序排列，同时刻等待优先于普通进行中', () => {
  const sorted = sortMobileGoals([
    card({ goalId: 'older', status: 'waiting', lastActivityAtMs: 1_000 }),
    card({ goalId: 'same-active', status: 'active', lastActivityAtMs: 5_000, updatedAtMs: 5_000 }),
    card({ goalId: 'same-waiting', status: 'waiting', lastActivityAtMs: 5_000, updatedAtMs: 5_000 }),
    card({ goalId: 'newest', status: 'completed', lastActivityAtMs: 9_000 }),
  ]);
  assert.deepEqual(
    sorted.map((item) => item.goalId),
    ['newest', 'same-waiting', 'same-active', 'older'],
  );
});

test('全部页签跳过空分组并按进行中、已暂停、待开始、已结束排序', () => {
  const goals = [
    card({ goalId: 'done', status: 'completed', lastActivityAtMs: 4_000 }),
    card({ goalId: 'wait', status: 'waiting', lastActivityAtMs: 2_000 }),
    card({ goalId: 'run', status: 'active', lastActivityAtMs: 5_000 }),
  ];
  const groups = mobileGoalGroups(goals, []);
  assert.deepEqual(
    groups.map((group) => [group.id, group.total]),
    [
      ['running', 2],
      ['settled', 1],
    ],
  );
  assert.deepEqual(
    groups[0].visible.map((item) => item.goalId),
    ['run', 'wait'],
  );
});

test('单页签切片支持折叠与展开全部', () => {
  const goals = Array.from({ length: 24 }, (_, idx) =>
    card({ goalId: `s-${idx}`, status: 'completed', lastActivityAtMs: idx * 100 }),
  );
  const collapsed = mobileTabSlice(goals, 'settled', []);
  assert.equal(collapsed.total, 24);
  assert.equal(collapsed.visible.length, 20);
  assert.equal(collapsed.hidden, 4);
  assert.equal(collapsed.visible[0].goalId, 's-23');

  const expanded = mobileTabSlice(goals, 'settled', ['settled']);
  assert.equal(expanded.visible.length, 24);
  assert.equal(expanded.hidden, 0);
});

test('卡片进展焦点按等待原因、下一步、结果摘要依次降级', () => {
  const waiting = mobileGoalCue(
    card({ waitingReason: '等先生确认布局样式', nextStep: '不应该优先展示' }),
  );
  assert.deepEqual(waiting, {
    kind: 'waiting',
    label: '等待',
    text: '等先生确认布局样式',
    tone: 'warning',
  });

  const next = mobileGoalCue(card({ waitingReason: null, nextStep: '运行门禁检查' }));
  assert.deepEqual(next, {
    kind: 'next',
    label: '下一步',
    text: '运行门禁检查',
    tone: 'default',
  });

  const okResult = mobileGoalCue(
    card({
      waitingReason: null,
      nextStep: null,
      latestResult: {
        resultId: 'r1',
        succeeded: true,
        summaryPreview: '已通过 `npm test` 全部校验',
        createdAtMs: 5_000,
      },
    }),
  );
  assert.deepEqual(okResult, {
    kind: 'result',
    label: '结果',
    text: '已通过 npm test 全部校验',
    tone: 'ok',
  });

  const failResult = mobileGoalCue(
    card({
      waitingReason: null,
      nextStep: null,
      latestResult: {
        resultId: 'r2',
        succeeded: false,
        summaryPreview: '构建命令超时中断',
        createdAtMs: 5_000,
      },
    }),
  );
  assert.equal(failResult.label, '异常');
  assert.equal(failResult.tone, 'danger');

  const empty = mobileGoalCue(card({ waitingReason: null, nextStep: null, latestResult: null }));
  assert.equal(empty, null);
});

test('页签空态文案全为中文且不含破折号或英文枚举', () => {
  for (const tab of ['all', 'running', 'proposed', 'paused', 'settled']) {
    const idleEmpty = mobileTabEmptyCopy(tab, false);
    const searchEmpty = mobileTabEmptyCopy(tab, true);
    for (const copy of [idleEmpty, searchEmpty]) {
      assert.ok(copy.title.length > 0);
      assert.ok(!/[\u2013\u2014]/.test(copy.title + copy.description));
      assert.ok(!/[a-z]/i.test(copy.title));
    }
  }
});

test('进入会话不可用时给出可执行的原因，且四类情况互不混淆', () => {
  assert.equal(mobileSessionBlockedHint(card()), null);

  const neverRan = card({ status: 'cancelled', latestExecution: null });
  assert.equal(
    mobileSessionBlockedHint(neverRan),
    '这个目标还没有执行记录，暂时没有可进入的目标会话',
  );

  const notStarted = card({
    latestExecution: {
      executionId: 'exec-2',
      status: 'queued',
      attempt: 1,
      sessionId: 'goal-session-2',
      hasTranscript: false,
      unavailableReason: 'execution-not-started',
      createdAtMs: 1_000,
      updatedAtMs: 2_000,
    },
  });
  assert.equal(mobileSessionBlockedHint(notStarted), '这次执行还没开始，没有可回看的逐字稿');

  const globalWithTranscript = card({ workspaceId: null, workspaceName: null, workspacePath: null });
  assert.equal(mobileSessionBlockedHint(globalWithTranscript), '这条执行会话需要在详情里打开');
});
