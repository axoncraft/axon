import test from 'node:test';
import assert from 'node:assert/strict';
import {
  entryAriaLabel,
  formatEntryBadgeCount,
  moreAriaLabel,
  resolveTopBarSessionEntries,
  sameMobileConversationMeta,
} from '../src/components/mobileTopBarEntries.ts';

const baseCounts = (overrides = {}) => ({
  goalCount: 0,
  goalRunningCount: 0,
  subagentCount: 0,
  subagentRunningCount: 0,
  jobCount: 0,
  jobRunningCount: 0,
  ...overrides,
});

test('无数据或未启用时不渲染入口', () => {
  const empty = resolveTopBarSessionEntries(true, baseCounts());
  assert.equal(empty.mode, 'none');
  assert.equal(empty.singleEntry, null);
  assert.deepEqual(empty.entries, []);
  assert.equal(empty.totalRunningCount, 0);

  const disabled = resolveTopBarSessionEntries(
    false,
    baseCounts({ jobCount: 2, jobRunningCount: 1, subagentCount: 1, subagentRunningCount: 1 }),
  );
  assert.equal(disabled.mode, 'none');
  assert.deepEqual(disabled.entries, []);
  assert.equal(disabled.totalRunningCount, 0);
});

test('只有单类有数据时直接展示单个入口，全部已结束也常驻且角标归零', () => {
  const runningOnly = resolveTopBarSessionEntries(
    true,
    baseCounts({ subagentCount: 3, subagentRunningCount: 2 }),
  );
  assert.equal(runningOnly.mode, 'single');
  assert.equal(runningOnly.singleEntry?.key, 'subagents');
  assert.equal(runningOnly.singleEntry?.totalCount, 3);
  assert.equal(runningOnly.singleEntry?.runningCount, 2);
  assert.equal(runningOnly.totalRunningCount, 2);

  const finishedOnly = resolveTopBarSessionEntries(
    true,
    baseCounts({ goalCount: 4, goalRunningCount: 0 }),
  );
  assert.equal(finishedOnly.mode, 'single');
  assert.equal(finishedOnly.singleEntry?.key, 'goals');
  assert.equal(finishedOnly.singleEntry?.totalCount, 4);
  assert.equal(finishedOnly.singleEntry?.runningCount, 0);
  assert.equal(finishedOnly.totalRunningCount, 0);
  assert.equal(formatEntryBadgeCount(finishedOnly.totalRunningCount), null);
});

test('两类及以上有数据时收敛为三个点，且只列有数据的类别与运行中合计', () => {
  const twoKinds = resolveTopBarSessionEntries(
    true,
    baseCounts({
      jobCount: 2,
      jobRunningCount: 1,
      goalCount: 3,
      goalRunningCount: 0,
    }),
  );
  assert.equal(twoKinds.mode, 'more');
  assert.equal(twoKinds.singleEntry, null);
  assert.deepEqual(
    twoKinds.entries.map((entry) => ({
      key: entry.key,
      totalCount: entry.totalCount,
      runningCount: entry.runningCount,
    })),
    [
      { key: 'jobs', totalCount: 2, runningCount: 1 },
      { key: 'goals', totalCount: 3, runningCount: 0 },
    ],
  );
  assert.equal(twoKinds.totalRunningCount, 1);

  const allFinished = resolveTopBarSessionEntries(
    true,
    baseCounts({
      jobCount: 1,
      jobRunningCount: 0,
      subagentCount: 2,
      subagentRunningCount: 0,
      goalCount: 1,
      goalRunningCount: 0,
    }),
  );
  assert.equal(allFinished.mode, 'more');
  assert.equal(allFinished.entries.length, 3);
  assert.equal(allFinished.totalRunningCount, 0);
  assert.equal(formatEntryBadgeCount(allFinished.totalRunningCount), null);
});

test('负数与非法计数会被钳制为 0', () => {
  const plan = resolveTopBarSessionEntries(
    true,
    baseCounts({
      jobCount: -2,
      jobRunningCount: 5,
      subagentCount: 2,
      subagentRunningCount: -1,
    }),
  );
  assert.equal(plan.mode, 'single');
  assert.equal(plan.singleEntry?.key, 'subagents');
  assert.equal(plan.singleEntry?.runningCount, 0);
  assert.equal(plan.totalRunningCount, 0);
});

test('数字角标只显示运行中数量且上限为 99+', () => {
  assert.equal(formatEntryBadgeCount(0), null);
  assert.equal(formatEntryBadgeCount(-3), null);
  assert.equal(formatEntryBadgeCount(Number.NaN), null);
  assert.equal(formatEntryBadgeCount(1), '1');
  assert.equal(formatEntryBadgeCount(99), '99');
  assert.equal(formatEntryBadgeCount(100), '99+');
});

test('无障碍标签和元数据浅比较正确区分运行中与全部已结束', () => {
  assert.equal(entryAriaLabel('子代理', 2, 5), '子代理（2 个运行中，共 5 个）');
  assert.equal(entryAriaLabel('子代理', 0, 5), '子代理（共 5 个，全部已结束）');
  assert.equal(moreAriaLabel(3, 2), '更多会话入口（2 类，3 个运行中）');
  assert.equal(moreAriaLabel(0, 2), '更多会话入口（2 类，全部已结束）');

  const base = {
    modelLabel: 'model-a',
    working: false,
    inSessionDetail: true,
    goalCount: 1,
    goalRunningCount: 0,
    subagentCount: 2,
    subagentRunningCount: 1,
    jobCount: 3,
    jobRunningCount: 0,
  };
  assert.equal(sameMobileConversationMeta(base, { ...base }), true);
  assert.equal(sameMobileConversationMeta(base, { ...base, subagentRunningCount: 0 }), false);
  assert.equal(sameMobileConversationMeta(base, { ...base, goalRunningCount: 1 }), false);
  assert.equal(sameMobileConversationMeta(base, { ...base, jobRunningCount: 1 }), false);
});
