/*
 * 自动化会话列表的纯函数契约：标题口径、状态点、读数文案与空态去向。
 *
 * 会话标题优先用会话自己的名字，没有名字才回落到任务名；两者相同时副行
 * 不再重复同一句话。轮次优先、消息条数兜底，从未执行时不编造读数。
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import {
  SESSION_FILTERS,
  sessionCountText,
  sessionEmptyState,
  sessionJobLabel,
  sessionResultText,
  sessionRunState,
  sessionTargetOf,
  sessionTitleOf,
  taskSessionHint,
} from '../src/components/automation/sessionList.ts';

test('会话筛选固定三档', () => {
  assert.deepEqual(
    SESSION_FILTERS.map((item) => item.value),
    ['all', 'running', 'attention'],
  );
});

test('标题优先会话名，同名时不重复任务名', () => {
  assert.equal(sessionTitleOf({ sessionTitle: '每日健康自检总结', jobName: 'health-audit' }), '每日健康自检总结');
  assert.equal(sessionTitleOf({ sessionTitle: null, jobName: 'health-audit' }), 'health-audit');
  assert.equal(sessionJobLabel({ sessionTitle: '每日健康自检总结', jobName: 'health-audit' }), 'health-audit');
  assert.equal(sessionJobLabel({ sessionTitle: '同名', jobName: '同名' }), null);
  assert.equal(sessionJobLabel({ sessionTitle: null, jobName: 'health-audit' }), null);
});

test('状态点：运行中优先，其次中断、失败与成功', () => {
  assert.equal(sessionRunState({ running: true, lastRunSuccess: false, lastRunInterrupted: true }), 'ongoing');
  assert.equal(sessionRunState({ running: false, lastRunSuccess: false, lastRunInterrupted: true }), 'warning');
  assert.equal(sessionRunState({ running: false, lastRunSuccess: false }), 'error');
  assert.equal(sessionRunState({ running: false, lastRunSuccess: true }), 'done');
  assert.equal(sessionRunState({ running: false, lastRunSuccess: null }), 'idle');
});

test('轮次读数优先，没有轮次退回消息条数', () => {
  assert.equal(sessionCountText({ turnCount: 6, interactionCount: 3 }), '6 轮');
  assert.equal(sessionCountText({ turnCount: 0, interactionCount: 2 }), '2 条消息');
  assert.equal(sessionCountText({ turnCount: 0, interactionCount: 0 }), '尚无轮次');
});

test('上次运行结论按三态分派，时长只在有值时追加', () => {
  assert.equal(
    sessionResultText({ lastRunSuccess: true, lastRunInterrupted: false, lastRunDurationMs: 61_000 }),
    '上次成功 · 1分1秒',
  );
  assert.equal(
    sessionResultText({ lastRunSuccess: false, lastRunInterrupted: true, lastRunDurationMs: null }),
    '上次已中断',
  );
  assert.equal(sessionResultText({ lastRunSuccess: false, lastRunInterrupted: false }), '上次失败');
  assert.equal(sessionResultText({ lastRunSuccess: null, lastRunInterrupted: null }), null);
});

test('空态按筛选档说明去向，搜索优先', () => {
  assert.equal(sessionEmptyState('all', true).title, '没有匹配的会话');
  assert.equal(sessionEmptyState('running', false).title, '没有运行中的会话');
  assert.equal(sessionEmptyState('attention', false).title, '没有异常的会话');
  assert.equal(sessionEmptyState('all', false).title, '还没有自动化会话');
});

test('会话转进入目标：缺工作区时不给入口', () => {
  const target = sessionTargetOf({
    sessionId: 'session-01',
    jobId: 'cron-01',
    jobName: 'health-audit',
    jobStatus: 'active',
    schedule: '0 9 * * *',
    system: false,
    noAgent: false,
    workspaceId: 'ws-1',
    workspacePath: '/workspace',
    destination: 'cron:cron-01',
    model: 'test-model',
    reasoningEffort: 'medium',
    sessionTitle: null,
    title: 'health-audit',
    running: false,
    turnCount: 2,
    interactionCount: 2,
    subagentCount: 0,
    lastActivityAtMs: 1_000,
  });
  assert.equal(target?.workspaceId, 'ws-1');
  assert.equal(target?.title, 'health-audit');
  assert.equal(target?.model, 'test-model');
  assert.equal(
    sessionTargetOf({
      sessionId: 'session-02',
      jobId: 'cron-02',
      jobName: 'no-workspace',
      jobStatus: 'active',
      schedule: '0 9 * * *',
      system: false,
      noAgent: false,
      workspaceId: null,
      workspacePath: '',
      destination: '',
      sessionTitle: null,
      title: 'no-workspace',
      running: false,
      turnCount: 0,
      interactionCount: 0,
      subagentCount: 0,
      lastActivityAtMs: 0,
    }),
    null,
  );
});

test('任务副行会话读数：运行中优先，其次轮次，最后只说已绑定', () => {
  assert.equal(taskSessionHint({ sessionId: 's', sessionTurnCount: 3, running: true }), '正在运行');
  assert.equal(taskSessionHint({ sessionId: 's', sessionTurnCount: 3, running: false }), '3 轮会话');
  assert.equal(taskSessionHint({ sessionId: 's', sessionTurnCount: 0, running: false }), '已绑定会话');
  assert.equal(taskSessionHint({ sessionId: undefined, sessionTurnCount: 0, running: false }), null);
});
