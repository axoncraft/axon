import test from 'node:test';
import assert from 'node:assert/strict';

import { filterMobileWorkspaces } from '../src/components/MobileSessionList.tsx';
import { groupSessionsByStatus } from '../../../../packages/axon-ui-core/src/sessionGrouping.ts';

function sessionOf(id, overrides = {}) {
  return {
    id,
    title: id,
    channel: 'mobile',
    destination: `dest-${id}`,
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

function workspaceOf(id, sessions) {
  return { id, name: id, path: `/srv/${id}`, active: false, removable: true, sessions };
}

test('filterMobileWorkspaces 排除草稿与非当前选中空会话并按归档条件筛选', () => {
  const workspaces = [
    workspaceOf('ws-1', [
      sessionOf('draft-1', { draft: true }),
      sessionOf('pending-other', { pending: true }),
      sessionOf('pending-selected', { pending: true }),
      sessionOf('normal-1', { running: true }),
      sessionOf('archived-1', { archived: true }),
    ]),
  ];

  assert.deepEqual(
    filterMobileWorkspaces(workspaces, 'hide', 'pending-selected')[0].sessions.map((s) => s.id),
    ['pending-selected', 'normal-1'],
  );
  assert.deepEqual(
    filterMobileWorkspaces(workspaces, 'show', null)[0].sessions.map((s) => s.id),
    ['normal-1', 'archived-1'],
  );
  assert.deepEqual(
    filterMobileWorkspaces(workspaces, 'only', null)[0].sessions.map((s) => s.id),
    ['archived-1'],
  );
});

test('移动端过滤与按状态分组联动：活跃/待回复/已结束归类准确', () => {
  const workspaces = [
    workspaceOf('ws-a', [
      sessionOf('draft-ignored', { draft: true, running: true }),
      sessionOf('run-1', { running: true, updated_at: 30 }),
      sessionOf('wait-1', { running: true, pending_question_count: 1, updated_at: 20 }),
      sessionOf('arch-1', { archived: true, updated_at: 40 }),
    ]),
    workspaceOf('ws-b', [
      sessionOf('live-1', { updated_at: 50 }),
      sessionOf('idle-1', { updated_at: 10 }),
    ]),
  ];

  const hiddenArchived = filterMobileWorkspaces(workspaces, 'hide', null);
  const groupsHide = groupSessionsByStatus(hiddenArchived, {
    liveRunningSessionId: 'live-1',
    orderBy: 'updated',
  });
  assert.deepEqual(
    groupsHide.map((g) => [g.id, g.entries.map((e) => e.session.id)]),
    [
      ['active', ['live-1', 'run-1']],
      ['waiting', ['wait-1']],
      ['ended', ['idle-1']],
    ],
  );

  const onlyArchived = filterMobileWorkspaces(workspaces, 'only', null);
  const groupsOnly = groupSessionsByStatus(onlyArchived, { orderBy: 'updated' });
  assert.deepEqual(
    groupsOnly.map((g) => [g.id, g.entries.map((e) => e.session.id)]),
    [
      ['active', []],
      ['waiting', []],
      ['ended', ['arch-1']],
    ],
  );
});
