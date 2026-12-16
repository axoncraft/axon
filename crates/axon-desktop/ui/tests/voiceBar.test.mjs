/*
 * 坞内声学舞台：四态一眼可辨、单一焦点、聆听与播报两态均驱动实测声波、
 * 播报态提供一键打断、任意活跃态提供结束与 Esc 键帽提示。
 */

import React from 'react';
import test from 'node:test';
import assert from 'node:assert/strict';
import { renderToStaticMarkup } from 'react-dom/server';
import { ComposerVoiceBar } from '../src/components/conversation/ComposerVoiceLayer.tsx';

function voice(overrides = {}) {
  return {
    available: true,
    phase: 'listening',
    partial: '',
    error: null,
    active: true,
    starting: false,
    muted: false,
    elapsedMs: 0,
    holdProgress: 0,
    permission: null,
    toggle: () => undefined,
    toggleMute: () => undefined,
    finish: () => undefined,
    commitUtterance: () => undefined,
    interrupt: () => undefined,
    cancel: () => undefined,
    confirmPermission: () => undefined,
    dismissPermission: () => undefined,
    openSettings: () => undefined,
    retryPermission: () => undefined,
    ...overrides,
  };
}

function render(overrides) {
  return renderToStaticMarkup(React.createElement(ComposerVoiceBar, { voice: voice(overrides) }));
}

test('待机且未蓄力时不渲染，坞形不变', () => {
  assert.equal(render({ phase: 'idle', active: false, holdProgress: 0 }), '');
});

test('待机长按 Space 蓄力时展示唤醒提示与倒计时', () => {
  const html = render({ phase: 'idle', active: false, holdProgress: 0.5 });
  assert.match(html, /data-voice-hold-prompt="waking"/);
  assert.ok(html.includes('继续按住空格唤醒连续语音'));
  assert.ok(html.includes('1.5s'));
});

test('五种活跃相位各有专属状态标记与清晰行动句', () => {
  const cases = {
    arming: ['准备', '正在准备语音会话'],
    listening: ['聆听', '正在聆听，请直接说'],
    thinking: ['思考', '正在思考回复'],
    speaking: ['播报', '正在语音回复'],
    interrupted: ['已打断', '请继续说'],
  };
  for (const [phase, [chip, headline]] of Object.entries(cases)) {
    const html = render({ phase });
    assert.match(html, new RegExp(`data-voice-status="${phase}"`), `${phase} 必须带状态标记`);
    assert.ok(html.includes(chip), `${phase} 必须带语义胶囊 ${chip}`);
    assert.ok(html.includes(headline), `${phase} 必须带焦点文案 ${headline}`);
    assert.ok(html.includes('结束'), `${phase} 必须提供结束入口`);
    assert.ok(html.includes('Esc'), `${phase} 必须展示 Esc 键帽提示`);
  }
});

test('聆听与播报两态声波均处于激活态，准备与思考使用统一转圈', () => {
  const listeningHtml = render({ phase: 'listening' });
  const speakingHtml = render({ phase: 'speaking' });
  const thinkingHtml = render({ phase: 'thinking' });
  assert.match(listeningHtml, /<canvas[^>]*data-voice-wave="active"/);
  assert.match(speakingHtml, /<canvas[^>]*data-voice-wave="active"/);
  assert.doesNotMatch(thinkingHtml, /<canvas/);
  assert.match(thinkingHtml, /state-spinner/);
});

test('播报态提供内联打断入口，其它态不出现打断按钮', () => {
  assert.ok(render({ phase: 'speaking' }).includes('>打断<'));
  assert.ok(!render({ phase: 'listening' }).includes('>打断<'));
  assert.ok(!render({ phase: 'thinking' }).includes('>打断<'));
});

test('实时转写出现时立刻占据聆听态主焦点，并展示立即发送入口', () => {
  const emptyHtml = render({ phase: 'listening', partial: '' });
  assert.doesNotMatch(emptyHtml, />发送</);
  assert.doesNotMatch(emptyHtml, /立即发送当前语音/);

  const html = render({ phase: 'listening', partial: '帮我查一下订单' });
  assert.ok(html.includes('帮我查一下订单'));
  assert.doesNotMatch(html, /正在聆听，请直接说/);
  assert.ok(html.includes('>发送<'));
  assert.ok(html.includes('aria-label="立即发送当前语音"'));

  assert.doesNotMatch(render({ phase: 'thinking', partial: '帮我查一下订单' }), />发送</);
  assert.doesNotMatch(render({ phase: 'speaking', partial: '帮我查一下订单' }), />发送</);
});

test('冷启动超时把焦点让给连接预期', () => {
  const html = render({ phase: 'arming', elapsedMs: 4000 });
  assert.ok(html.includes('正在连接语音提供方'));
  assert.doesNotMatch(html, /正在准备语音会话/);
});

test('声学舞台不堆叠录音计时读数', () => {
  const html = render({ phase: 'listening', elapsedMs: 65000 });
  assert.doesNotMatch(html, /01:05/);
});

test('活跃态长按 Space 蓄力时展示结束倒计时提示', () => {
  const html = render({ phase: 'listening', holdProgress: 0.4 });
  assert.match(html, /data-voice-hold-prompt="closing"/);
  assert.ok(html.includes('继续按住空格结束语音'));
});
