/*
 * 右侧停靠栏 tab 条的关闭入口。
 *
 * 用户反馈栏宽拉窄后文档 tab 的关闭图标消失，只有把右侧栏拉宽才重新出现。
 * 这里钉住两条约束：胶囊在窄栏里先收缩而不能把关闭按钮挤出滚动视口；
 * 文档 tab 的右键菜单复用输入坞同款 ContextMenu，点击「关闭」关闭对应文档。
 */

import React from 'react';
import test from 'node:test';
import assert from 'node:assert/strict';
import { renderToStaticMarkup } from 'react-dom/server';
import { RailTabStrip, tabCloseMenuItems } from '../src/sidebarRight/RailTabStrip.tsx';

const PREVIEW = {
  id: 'tab-1',
  kind: 'preview',
  address: 'axon-resource://file/config.example.toml',
  title: 'config.example.toml',
  params: {},
  revision: 0,
};

const GUIDE = {
  id: 'tab-guide',
  kind: 'guide',
  address: null,
  title: '开始',
  params: {},
  revision: 0,
};

const noop = () => undefined;

function renderStrip({ pane, ...overrides } = {}) {
  return renderToStaticMarkup(
    React.createElement(RailTabStrip, {
      pane: pane ?? { id: 'pane-1', tabs: [PREVIEW], activeId: PREVIEW.id },
      last: true,
      paneCount: 1,
      dragging: false,
      canSplit: true,
      splitHint: '分栏',
      canClose: () => true,
      onFocus: noop,
      onClose: noop,
      onAdd: noop,
      onSplit: noop,
      onDock: noop,
      onToggleFullscreen: noop,
      onToggleExpanded: noop,
      ...overrides,
    }),
  );
}

test('文档 tab 始终渲染关闭按钮，默认页独占停靠面时不渲染关闭入口', () => {
  const documentHtml = renderStrip();
  assert.match(documentHtml, /aria-label="关闭 config\.example\.toml"/);
  assert.match(documentHtml, /opacity-100/);

  const guideHtml = renderStrip({
    pane: { id: 'pane-1', tabs: [GUIDE], activeId: GUIDE.id },
    canClose: () => false,
  });
  assert.doesNotMatch(guideHtml, /aria-label="关闭 /);
});

test('tab 胶囊在窄栏里先收缩到 80px 下限，不把关闭按钮挤出可视区', () => {
  const html = renderStrip();
  const chipClass = html.match(/class="(tab-chip[^"]*)"/)?.[1] ?? '';
  assert.notEqual(chipClass, '', '必须渲染 tab 胶囊');
  assert.match(chipClass, /(?:^|\s)shrink(?:\s|$)/, '胶囊必须允许随可用宽度收缩');
  assert.doesNotMatch(chipClass, /(?:^|\s)shrink-0(?:\s|$)/, '禁止把胶囊锁死为不收缩');
  assert.match(chipClass, /min-w-\[80px\]/, '收缩下限取设计规范允许的 80px');
  assert.match(chipClass, /max-w-\[170px\]/, '宽栏里仍保持 170px 上限');
});

test('文档 tab 的右键菜单为单条关闭动作，点击后关闭对应文档', () => {
  let closed = 0;
  const items = tabCloseMenuItems(() => {
    closed += 1;
  });
  assert.equal(items.length, 1);
  assert.equal(items[0].label, '关闭');
  assert.equal(items[0].shortcut, undefined);
  items[0].action();
  assert.equal(closed, 1);
});
