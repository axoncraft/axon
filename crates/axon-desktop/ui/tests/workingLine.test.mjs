/*
 * 工作状态行的挂载与文案口径。
 *
 * 这一行有两种在场理由：真的有一轮在跑（阶段、耗时与 ESC 中断），或者正文还在装载
 * （只写「正在加载会话…」）。装载期间一个请求都还没发出，因此不能承诺 ESC，也不给
 * 轮次前缀：写出来只会让人去停一件没在跑的事，序号也没有可信来源。
 *
 * 阶段读的是本轮自己的过程事实（见 `transcript/derive` 的 `turnPhase`），因此这里用
 * 最小快照钉住三条判据：工具在跑、中性句、轮次前缀。
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import { lastRunningTurnIndex, workingLineOf } from '../src/conversation/transcript/derive.ts';

/** 造一轮在跑的快照；状态行只读这几个字段。 */
function turn(activity, elapsedMs, cells = [], providerRoute = null) {
  return { activity, elapsedMs, cells, providerRoute };
}

test('正文装载中只写加载句，且不承诺 ESC', () => {
  const line = workingLineOf(null, 0, true);
  assert.equal(line.primary, '正在加载会话…');
  assert.equal(line.interruptible, false, '装载期间 Esc 不接管中断');
});

test('装载中也照常给排队条数，不伪造耗时', () => {
  const line = workingLineOf(turn('sensenova/x 生成中', 3_000), 2, true, 3);
  assert.equal(line.primary, '正在加载会话…');
  assert.equal(line.queued, 2);
});

test('装载完成后按真实阶段写明第几轮', () => {
  const line = workingLineOf(turn('sensenova/x 生成中', 3_000), 0, false, 3);
  assert.equal(line.primary, '第 3 轮 · sensenova/x 生成中');
  assert.equal(line.elapsedMs, 3_000);
  assert.equal(line.interruptible, true);
});

test('工具在跑时写工具执行中（第 M 个），渠道与阶段同时在场', () => {
  const cells = [
    { id: 'tool-1', role: 'tool', status: 'completed' },
    { id: 'tool-2', role: 'tool', status: 'running' },
  ];
  const line = workingLineOf(turn(null, 3_000, cells, 'amd/Qwen3.8-27B'), 0, false, 2);
  assert.equal(line.primary, '第 2 轮 · amd/Qwen3.8-27B 工具执行中（第 2 个）');
});

test('没有渠道事实时只写阶段，不伪造供应商', () => {
  const cells = [{ id: 'tool-1', role: 'tool', status: 'running' }];
  const line = workingLineOf(turn(null, 3_000, cells), 0, false, 2);
  assert.equal(line.primary, '第 2 轮 · 工具执行中（第 1 个）');
});

test('没有阶段事实时写中性句', () => {
  assert.equal(workingLineOf(null, 0, false).primary, '正在准备本轮…');
  assert.equal(workingLineOf(turn(null, 3_000, []), 0, false).primary, '正在准备本轮…');
});

test('轮次序号取最后一条真正在跑的轮次，不取数组末尾', () => {
  assert.equal(
    lastRunningTurnIndex([{ status: 'completed' }, { status: 'streaming' }, { status: 'failed' }]),
    1,
    '末尾那条已经失败，序号不能写在它身上',
  );
  assert.equal(lastRunningTurnIndex([]), -1);
  assert.equal(lastRunningTurnIndex([{ status: 'completed' }]), -1);
});

/** 造一轮停在连接阶段、且阶段帧已经陈旧的快照。 */
function stalledTurn(silentMs, cells = []) {
  const startedAtMs = 1_000_000;
  return {
    activity: 'deng/gpt-6.2-sol 已连接',
    activityPhase: '已连接',
    providerRoute: 'deng/gpt-6.2-sol',
    cells,
    startedAtMs,
    elapsedMs: silentMs,
    providerFrameAtMs: startedAtMs,
  };
}

test('连接阶段沉默过久时改写等待读数，不假装还连着', () => {
  // 阶段帧停在起点、已经过了 55 秒：这一行必须说出现在真实的样子。
  const line = workingLineOf(stalledTurn(55_000), 0, false, 9);
  assert.equal(line.primary, '第 9 轮 · deng/gpt-6.2-sol 已等待 55 秒，供应商未回应');
});

test('连接阶段沉默未到阈值时保留真实阶段', () => {
  const line = workingLineOf(stalledTurn(10_000), 0, false, 9);
  assert.equal(line.primary, '第 9 轮 · deng/gpt-6.2-sol 已连接');
});

test('正文已经在流式增长时不做停滞降级', () => {
  const cells = [{ id: 'assistant-1', role: 'assistant', streaming: true }];
  const line = workingLineOf(stalledTurn(55_000, cells), 0, false, 9);
  assert.equal(line.primary, '第 9 轮 · deng/gpt-6.2-sol 已连接');
});
