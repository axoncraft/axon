import test from 'node:test';
import assert from 'node:assert/strict';
import {
  filterSearchSessions,
  formatSessionSearchTime,
} from '@axon/ui-core/components/sessionSearch';
import {
  formatMobileContextSummary,
  pickMetricsSummaryForLayout,
  pickMobileMetricsSummary,
} from '../src/components/mobileMetricsSummary.ts';

function makeSession(overrides = {}) {
  return {
    id: 's-1',
    title: '默认会话',
    channel: 'app',
    destination: 'app:s-1',
    audience: 'user',
    interaction_count: 1,
    created_at: 1000,
    updated_at: 2000,
    pinned: false,
    archived: false,
    pending: false,
    draft: false,
    running: false,
    ...overrides,
  };
}

test('filterSearchSessions 默认仅返回非归档会话并按置顶与时间倒序', () => {
  const workspaces = [
    {
      id: 'ws-1',
      name: 'alpha-repo',
      path: '/work/alpha',
      active: true,
      removable: true,
      sessions: [
        makeSession({ id: 's-old', title: '早先对话', updated_at: 100 }),
        makeSession({ id: 's-archived', title: '历史归档', archived: true, updated_at: 999 }),
        makeSession({ id: 's-pin', title: '置顶对话', pinned: true, updated_at: 50 }),
        makeSession({ id: 's-new', title: '最新对话', updated_at: 500 }),
      ],
    },
  ];

  const defaultList = filterSearchSessions(workspaces, '', 'hide');
  assert.deepEqual(
    defaultList.map((e) => e.session.id),
    ['s-pin', 's-new', 's-old'],
  );

  const allList = filterSearchSessions(workspaces, '', 'show');
  assert.deepEqual(
    allList.map((e) => e.session.id),
    ['s-pin', 's-archived', 's-new', 's-old'],
  );

  const archivedOnly = filterSearchSessions(workspaces, '', 'only');
  assert.deepEqual(
    archivedOnly.map((e) => e.session.id),
    ['s-archived'],
  );
});

test('filterSearchSessions 排除草稿与尚未产生任何一轮的空会话', () => {
  const workspaces = [
    {
      id: 'ws-1',
      name: 'alpha-repo',
      path: '/work/alpha',
      active: true,
      removable: true,
      sessions: [
        makeSession({ id: 's-draft', title: '新会话', interaction_count: 0, pending: true, draft: true }),
        makeSession({ id: 's-empty', title: '空会话', interaction_count: 0, pending: true }),
        makeSession({ id: 's-real', title: '真实对话' }),
      ],
    },
  ];

  assert.deepEqual(
    filterSearchSessions(workspaces, '', 'hide').map((e) => e.session.id),
    ['s-real'],
  );
});

test('filterSearchSessions 支持同时匹配会话标题与工作区名称', () => {
  const workspaces = [
    {
      id: 'ws-1',
      name: 'mobile-app',
      path: '/work/mobile',
      active: true,
      removable: true,
      sessions: [makeSession({ id: 's-1', title: '首页优化' })],
    },
    {
      id: 'ws-2',
      name: 'daemon-core',
      path: '/work/daemon',
      active: false,
      removable: true,
      sessions: [makeSession({ id: 's-2', title: '隧道配对调试' })],
    },
  ];

  assert.deepEqual(
    filterSearchSessions(workspaces, 'MOBILE', 'hide').map((e) => e.session.id),
    ['s-1'],
  );
  assert.deepEqual(
    filterSearchSessions(workspaces, '配对', 'hide').map((e) => e.session.id),
    ['s-2'],
  );
});

test('formatSessionSearchTime 格式化当天、同年与跨年时间戳', () => {
  const now = new Date(2026, 11, 4, 15, 30, 0).getTime();
  const sameDay = new Date(2026, 11, 4, 12, 5, 0).getTime();
  const sameYear = new Date(2026, 11, 2, 4, 59, 0).getTime();
  const prevYear = new Date(2025, 10, 18, 9, 0, 0).getTime();

  assert.equal(formatSessionSearchTime(0, now), '');
  assert.equal(formatSessionSearchTime(sameDay, now), '12:05');
  assert.equal(formatSessionSearchTime(sameYear, now), '12月2日 04:59');
  assert.equal(formatSessionSearchTime(prevYear, now), '2025年11月18日');
});

test('pickMobileMetricsSummary 把上下文消耗与累计 Token 排在最前', () => {
  const segments = [
    { kind: 'lsp', text: 'LSP 2', tone: 'default' },
    { kind: 'elapsed', text: '耗时 1.79s', tone: 'default' },
    { kind: 'sessionTokens', text: '累计 42K', tone: 'default' },
    { kind: 'cacheHit', text: '命中率 88.00%', tone: 'default' },
    { kind: 'context', text: '122K/1M', tone: 'warning' },
  ];

  assert.deepEqual(
    pickMobileMetricsSummary(segments, 4).map((s) => s.kind),
    ['context', 'sessionTokens'],
  );
  assert.deepEqual(
    pickMobileMetricsSummary(segments, 1).map((s) => s.kind),
    ['context'],
  );
});

test('formatMobileContextSummary 拼接明确的上下文消耗读数与占比', () => {
  assert.equal(formatMobileContextSummary('122K/1M', '12%'), '上下文 122K/1M (12%)');
  assert.equal(formatMobileContextSummary('64K/未知', null), '上下文 64K/未知');
});

test('pickMetricsSummaryForLayout 按三档窗口尺寸分别返回 2 段、4 段与全量', () => {
  const segments = [
    { kind: 'lsp', text: 'LSP 2', tone: 'default' },
    { kind: 'elapsed', text: '耗时 1.79s', tone: 'default' },
    { kind: 'sessionTokens', text: '累计 42K', tone: 'default' },
    { kind: 'cacheHit', text: '命中率 88.00%', tone: 'default' },
    { kind: 'context', text: '122K/1M', tone: 'warning' },
  ];

  assert.deepEqual(
    pickMetricsSummaryForLayout(segments, 'compact').map((s) => s.kind),
    ['context', 'sessionTokens'],
  );
  assert.deepEqual(
    pickMetricsSummaryForLayout(segments, 'medium').map((s) => s.kind),
    ['context', 'sessionTokens', 'lsp', 'elapsed'],
  );
  assert.equal(pickMetricsSummaryForLayout(segments, 'expanded').length, 5);
});
