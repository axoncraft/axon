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
import { latestSpeechCell } from '../src/components/useVoiceCallBridge.ts';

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

/* 通话字幕取数：没有 `[text]` 播报行时必须回退整条回复，否则页面永远只有「回复中」。 */

const cell = (id, role, text, streaming = false) => ({ id, role, text, streaming });
/** 语音前脑轮的 assistant part_id（与后端 `gateway_bridge_voice` 同格式）。 */
const voiceId = (id) => `assistant:voice:${id}`;
const turn = (id, cells) => ({ id, interactionId: id, cells });

test('latestSpeechCell: 有 [text] 播报行时只取播报行，并剥掉语气头', () => {
  const turns = [
    turn('t1', [
      cell('u1', 'user', '现在几点'),
      cell(voiceId('a1'), 'assistant', '[tone:warm] [text] 我这边十点整。\n[voice] 详细正文'),
    ]),
  ];
  const picked = latestSpeechCell(turns);
  assert.equal(picked.id, voiceId('a1'));
  assert.equal(picked.text, '我这边十点整。');
});

test('latestSpeechCell: 没有 [text] 行时回退整条回复，正文不带控制头', () => {
  const turns = [
    turn('t1', [
      cell('u1', 'user', '现在几点'),
      cell(voiceId('a1'), 'assistant', '[tone:neutral] 我这边拿不到系统时钟，要我去查吗？'),
    ]),
  ];
  const picked = latestSpeechCell(turns);
  assert.equal(picked.id, voiceId('a1'));
  assert.equal(picked.text, '我这边拿不到系统时钟，要我去查吗？');
  assert.ok(!picked.text.includes('[tone:'));
});

test('latestSpeechCell: 只取最后一条非空 assistant，忽略用户与空单元', () => {
  const turns = [
    turn('t1', [cell(voiceId('a1'), 'assistant', '第一句回复')]),
    turn('t2', [cell('u2', 'user', '再说一句'), cell(voiceId('a2'), 'assistant', '   ')]),
  ];
  assert.equal(latestSpeechCell(turns).text, '第一句回复');
  assert.equal(latestSpeechCell([turn('t1', [cell('u1', 'user', '你好')])]), null);
  assert.equal(latestSpeechCell([]), null);
});

test('latestSpeechCell: 最新轮是口语回复时不回扫历史里的 [text]', () => {
  // 第一轮有播报行，第二轮（最新）是前脑口语回复：字幕必须跟最新这一轮走。
  const turns = [
    turn('t1', [
      cell('u1', 'user', '第一问'),
      cell(voiceId('a1'), 'assistant', '[text] 第一轮播报句'),
    ]),
    turn('t2', [
      cell('u2', 'user', '第二问'),
      cell(voiceId('a2'), 'assistant', '[tone:neutral] 第二轮口语回复'),
    ]),
  ];
  const picked = latestSpeechCell(turns);
  assert.equal(picked.id, voiceId('a2'));
  assert.equal(picked.text, '第二轮口语回复');
});

test('latestSpeechCell: 只认最近两轮，更早的历史不参与', () => {
  const turns = [
    turn('t1', [
      cell('u1', 'user', '很久以前'),
      cell(voiceId('a1'), 'assistant', '[text] 一段旧播报'),
    ]),
    turn('t2', [cell('u2', 'user', '上一问'), cell(voiceId('a2'), 'assistant', '上一轮正文')]),
    turn('t3', [cell('u3', 'user', '这一问'), cell(voiceId('a3'), 'assistant', '这一轮正文')]),
  ];
  const picked = latestSpeechCell(turns);
  assert.equal(picked.id, voiceId('a3'));
  assert.equal(picked.text, '这一轮正文');
});

test('latestSpeechCell: 后脑普通 assistant 正文不串进通话字幕', () => {
  // 通话里同一 session 的后脑（主会话）会在语音轮之后产出普通 assistant 单元；
  // 它的 part_id 不是 `assistant:voice:`，内容又是完整答复，绝不能当字幕。
  const turns = [
    turn('t1', [
      cell('u1', 'user', '帮我查日志'),
      cell(voiceId('a1'), 'assistant', '[text] 好，我让后台去看。'),
    ]),
    turn('t2', [
      cell('u2', 'user', '帮我查日志'),
      cell('assistant:main:turn2', 'assistant', '## 排查结论\n1. 已定位到问题…'),
    ]),
  ];
  const picked = latestSpeechCell(turns);
  assert.equal(picked.id, voiceId('a1'));
  assert.equal(picked.text, '好，我让后台去看。');
  // 窗口里只有后脑的普通 assistant 时，字幕宁可为空也不显示它的正文。
  const brainOnly = [
    turn('t1', [cell('u1', 'user', '帮我查日志')]),
    turn('t2', [
      cell('u2', 'user', '帮我查日志'),
      cell('assistant:main:turn2', 'assistant', '## 排查结论\n1. 已定位到问题…'),
    ]),
  ];
  assert.equal(latestSpeechCell(brainOnly), null);
});
