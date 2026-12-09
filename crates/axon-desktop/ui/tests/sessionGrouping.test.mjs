import test from 'node:test';
import assert from 'node:assert/strict';

import {
  GROUP_MODE_STORAGE_KEY,
  buildWorkspaceTree,
  classifySessionStatus,
  flattenWorkspaces,
  groupSessionsByStatus,
  normalizeGroupMode,
  readStoredGroupMode,
  writeStoredGroupMode,
} from '../../../../packages/axon-ui-core/src/sessionGrouping.ts';
import { groupModeTitle } from '../../../../packages/axon-ui-core/src/components/ViewOptionsMenu.tsx';

function sessionOf(id, overrides = {}) {
  return {
    id,
    title: id,
    channel: 'desktop',
    destination: `workbench-${id}`,
    audience: '私密',
    interaction_count: 1,
    pending_question_count: 0,
    created_at: 1,
    updated_at: 10,
    pinned: false,
    archived: false,
    pending: false,
    draft: false,
    running: false,
    ...overrides,
  };
}

function workspaceOf(id, path, sessions = []) {
  return { id, name: id, path, active: false, removable: true, sessions };
}

test('classifySessionStatus：待回复优先于在跑，静息与终态归入已结束', () => {
  assert.equal(
    classifySessionStatus(sessionOf('q1', { running: true, pending_question_count: 1 })),
    'waiting',
  );
  assert.equal(
    classifySessionStatus(sessionOf('q2'), 'question_pending', 'q2'),
    'waiting',
  );
  assert.equal(
    classifySessionStatus(sessionOf('run1', { running: true })),
    'active',
  );
  assert.equal(
    classifySessionStatus(sessionOf('live1'), undefined, 'live1'),
    'active',
  );
  assert.equal(
    classifySessionStatus(sessionOf('done1'), 'completed'),
    'ended',
  );
  assert.equal(
    classifySessionStatus(sessionOf('err1'), 'failed'),
    'ended',
  );
  assert.equal(
    classifySessionStatus(sessionOf('stop1'), 'interrupted'),
    'ended',
  );
  assert.equal(
    classifySessionStatus(sessionOf('arch1', { archived: true })),
    'ended',
  );
});

test('groupSessionsByStatus：固定输出活跃/待回复/已结束三组且保留空组', () => {
  const wsA = workspaceOf('ws-a', 'E:/repo-a', [
    sessionOf('s-ended-old', { updated_at: 5 }),
    sessionOf('s-run', { running: true, updated_at: 12 }),
    sessionOf('s-wait', { running: true, pending_question_count: 2, updated_at: 8 }),
  ]);
  const wsB = workspaceOf('ws-b', 'E:/repo-b', [
    sessionOf('s-ended-pin', { pinned: true, updated_at: 1 }),
    sessionOf('s-live', { updated_at: 20 }),
    sessionOf('s-wait', { running: true, pending_question_count: 2, updated_at: 8 }),
  ]);

  const groups = groupSessionsByStatus([wsA, wsB], {
    liveRunningSessionId: 's-live',
    orderBy: 'updated',
  });

  assert.deepEqual(
    groups.map((g) => g.id),
    ['active', 'waiting', 'ended'],
  );
  assert.deepEqual(
    groups.map((g) => g.label),
    ['活跃', '待回复', '已结束'],
  );
  assert.deepEqual(
    groups[0].entries.map((e) => [e.workspace.id, e.session.id]),
    [
      ['ws-b', 's-live'],
      ['ws-a', 's-run'],
    ],
  );
  assert.deepEqual(
    groups[1].entries.map((e) => [e.workspace.id, e.session.id]),
    [['ws-a', 's-wait']],
  );
  assert.deepEqual(
    groups[2].entries.map((e) => [e.workspace.id, e.session.id]),
    [
      ['ws-b', 's-ended-pin'],
      ['ws-a', 's-ended-old'],
    ],
  );

  const onlyActive = groupSessionsByStatus([
    workspaceOf('ws-c', 'E:/repo-c', [sessionOf('only-run', { running: true })]),
  ]);
  assert.equal(onlyActive[0].entries.length, 1);
  assert.equal(onlyActive[1].entries.length, 0);
  assert.equal(onlyActive[2].entries.length, 0);
});

test('groupSessionsByStatus：manual 模式保留输入顺序', () => {
  const ws = workspaceOf('ws-a', 'E:/repo', [
    sessionOf('first', { updated_at: 1 }),
    sessionOf('second-pin', { pinned: true, updated_at: 100 }),
  ]);
  const groups = groupSessionsByStatus([ws], { orderBy: 'manual' });
  assert.deepEqual(
    groups[2].entries.map((e) => e.session.id),
    ['first', 'second-pin'],
  );
});

test('flattenWorkspaces：跨工作区平铺、去重并支持排序', () => {
  const wsA = workspaceOf('ws-a', 'E:/a', [
    sessionOf('s1', { updated_at: 10 }),
    sessionOf('s2', { pinned: true, updated_at: 1 }),
  ]);
  const wsB = workspaceOf('ws-b', 'E:/b', [
    sessionOf('s3', { updated_at: 30 }),
    sessionOf('s1', { updated_at: 10 }),
  ]);
  assert.deepEqual(
    flattenWorkspaces([wsA, wsB], 'updated').map((e) => e.session.id),
    ['s2', 's3', 's1'],
  );
  assert.deepEqual(
    flattenWorkspaces([wsA, wsB], 'manual').map((e) => e.session.id),
    ['s1', 's2', 's3'],
  );
});

test('buildWorkspaceTree：兼容正反斜杠、尾部斜杠与最长祖先匹配', () => {
  const root = workspaceOf('root', 'E:\\work\\mono\\');
  const pkg = workspaceOf('pkg', 'E:\\work\\mono/packages');
  const sub = workspaceOf('sub', 'E:\\work\\mono/packages/ui');
  const other = workspaceOf('other', 'E:\\work\\mono-other');

  const tree = buildWorkspaceTree([sub, other, pkg, root]);
  assert.deepEqual(
    tree.roots.map((w) => w.id),
    ['other', 'root'],
  );
  assert.deepEqual(
    (tree.children.get('root') ?? []).map((w) => w.id),
    ['pkg'],
  );
  assert.deepEqual(
    (tree.children.get('pkg') ?? []).map((w) => w.id),
    ['sub'],
  );
});

test('分组方式归一化、存储读写与标题文案', () => {
  assert.equal(normalizeGroupMode('status'), 'status');
  assert.equal(normalizeGroupMode('workspaceTree'), 'workspaceTree');
  assert.equal(normalizeGroupMode('flat'), 'flat');
  assert.equal(normalizeGroupMode('unknown'), 'workspace');
  assert.equal(normalizeGroupMode(null), 'workspace');

  const mem = new Map();
  const storage = {
    getItem: (key) => mem.get(key) ?? null,
    setItem: (key, value) => mem.set(key, value),
  };
  assert.equal(readStoredGroupMode(storage), 'workspace');
  writeStoredGroupMode('status', storage);
  assert.equal(mem.get(GROUP_MODE_STORAGE_KEY), 'status');
  assert.equal(readStoredGroupMode(storage), 'status');

  assert.equal(groupModeTitle('workspace'), '工作区');
  assert.equal(groupModeTitle('workspaceTree'), '工作区');
  assert.equal(groupModeTitle('status'), '会话状态');
  assert.equal(groupModeTitle('flat'), '会话');
});
