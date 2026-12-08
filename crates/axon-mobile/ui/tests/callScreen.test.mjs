import test from 'node:test';
import assert from 'node:assert/strict';
import {
  CALL_STREAM_MAX_LINES,
  commitCallLine,
  formatCallClock,
  getCallStream,
  resetCallStream,
  setCallDraft,
  setCallPhase,
} from '../src/components/callStream.ts';
import { initialOf, resolveCallNames } from '../src/components/useCallPortraits.ts';

test('callStream: 草稿分配稳定 id 并在同角色定稿时无缝复用', () => {
  resetCallStream();

  setCallDraft('user', '你好');
  const firstDraft = getCallStream().draft;
  assert.ok(firstDraft !== null);
  assert.equal(firstDraft.role, 'user');
  assert.equal(firstDraft.text, '你好');
  const draftId = firstDraft.id;

  setCallDraft('user', '你好，今天天气怎么样');
  const updatedDraft = getCallStream().draft;
  assert.ok(updatedDraft !== null);
  assert.equal(updatedDraft.id, draftId);
  assert.equal(updatedDraft.text, '你好，今天天气怎么样');

  commitCallLine('user', '你好，今天天气怎么样');
  const afterCommit = getCallStream();
  assert.equal(afterCommit.draft, null);
  assert.equal(afterCommit.lines.length, 1);
  assert.equal(afterCommit.lines[0].id, draftId);
  assert.equal(afterCommit.lines[0].role, 'user');
  assert.equal(afterCommit.lines[0].text, '你好，今天天气怎么样');
});

test('callStream: 一种角色的空串不会误清另一种角色正在流式生成的草稿', () => {
  resetCallStream();

  setCallDraft('assistant', '我先帮你看下');
  const aiDraftId = getCallStream().draft?.id;
  assert.ok(typeof aiDraftId === 'number');

  // 语音输入侧在空闲时频繁发送空串，不应清空 AI 正在生成的流式草稿。
  setCallDraft('user', '');
  assert.equal(getCallStream().draft?.id, aiDraftId);
  assert.equal(getCallStream().draft?.role, 'assistant');
  assert.equal(getCallStream().draft?.text, '我先帮你看下');

  // 跨角色定稿也不会误清另一角色的草稿。
  commitCallLine('user', '补充一句');
  assert.equal(getCallStream().lines.length, 1);
  assert.equal(getCallStream().draft?.id, aiDraftId);

  // 同角色空串才会清除同角色自己的草稿。
  setCallDraft('assistant', '   ');
  assert.equal(getCallStream().draft, null);
});

test('callStream: 超过容量上限只保留最新条目，setCallPhase 与 resetCallStream 正常工作', () => {
  resetCallStream();

  for (let i = 1; i <= CALL_STREAM_MAX_LINES + 5; i += 1) {
    commitCallLine(i % 2 === 0 ? 'assistant' : 'user', `第 ${i} 条消息`);
  }
  const snapshot = getCallStream();
  assert.equal(snapshot.lines.length, CALL_STREAM_MAX_LINES);
  assert.equal(snapshot.lines[0].text, '第 6 条消息');
  assert.equal(snapshot.lines[CALL_STREAM_MAX_LINES - 1].text, `第 ${CALL_STREAM_MAX_LINES + 5} 条消息`);

  setCallPhase('listening');
  assert.equal(getCallStream().phase, 'listening');

  resetCallStream();
  assert.deepEqual(getCallStream(), { lines: [], draft: null, phase: 'idle' });
});

test('formatCallClock: 格式化分钟、小时与边界负数', () => {
  assert.equal(formatCallClock(0), '00:00');
  assert.equal(formatCallClock(65), '01:05');
  assert.equal(formatCallClock(3599), '59:59');
  assert.equal(formatCallClock(3661), '1:01:01');
  assert.equal(formatCallClock(-12), '00:00');
  assert.equal(formatCallClock(Number.NaN), '00:00');
});

test('resolveCallNames 与 initialOf: 正确解析人格称呼并安全兜底', () => {
  assert.deepEqual(resolveCallNames(null), { personaName: 'Axon', userName: '我' });
  assert.deepEqual(
    resolveCallNames({
      soul: {
        file: 'SOUL.md',
        ready: true,
        identity: { name: '知微', address: '泽旭', role: '助理' },
      },
      owner: { present: true },
      state: null,
      transitions: [],
      style: { revision: 1, entries: [] },
      database: { ready: true, schema: 'v1', bytes: 0 },
    }),
    { personaName: '知微', userName: '泽旭' },
  );
  assert.deepEqual(
    resolveCallNames({
      soul: {
        file: 'SOUL.md',
        ready: true,
        identity: { name: '   ', address: '', role: '' },
      },
      owner: { present: false },
      state: null,
      transitions: [],
      style: { revision: 1, entries: [] },
      database: { ready: false, schema: 'v1', bytes: 0 },
    }),
    { personaName: 'Axon', userName: '我' },
  );

  assert.equal(initialOf('泽旭', '我'), '泽');
  assert.equal(initialOf('  Axon', 'A'), 'A');
  assert.equal(initialOf('   ', '我'), '我');
});
