import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MEMORY_CITATION_END_TAG,
  MEMORY_CITATION_START_TAG,
  projectMemoryCitationText,
} from '../../../../packages/axon-ui-core/src/conversation/memoryCitation.ts';

const block = (entries) =>
  `${MEMORY_CITATION_START_TAG}<citation_entries>${entries}</citation_entries>${MEMORY_CITATION_END_TAG}`;

test('隐藏完整的 Memory citation 块与多块拼接', () => {
  const text = `结论一${block('memory:7|note=[used]')}\n结论二${block('memory:8300482301806168228|note=发版约 92 分钟')}`;
  assert.equal(projectMemoryCitationText(text), '结论一\n结论二');
});

test('未闭合的 citation 块整段暂缓展示，闭合后恢复后续正文', () => {
  const head = '可见结论';
  const partial = `${head}${MEMORY_CITATION_START_TAG}<citation_entries>memory:7|note=[缺少右括号`;
  assert.equal(projectMemoryCitationText(partial), head);
  assert.equal(
    projectMemoryCitationText(`${partial}</citation_entries>${MEMORY_CITATION_END_TAG}后续正文`),
    `${head}后续正文`,
  );
});

test('流式半截起始标签暂缓展示，普通尖括号原样保留', () => {
  assert.equal(projectMemoryCitationText('可见结论<oai-mem-cit'), '可见结论');
  assert.equal(projectMemoryCitationText('可见结论<'), '可见结论');
  assert.equal(projectMemoryCitationText('普通 < 标签'), '普通 < 标签');
  assert.equal(projectMemoryCitationText('a < b，结论'), 'a < b，结论');
});

test('纯文本与空串投影不变', () => {
  assert.equal(projectMemoryCitationText(''), '');
  assert.equal(projectMemoryCitationText('没有引用块的正文'), '没有引用块的正文');
});

test('流式逐字累计时可见文本始终是最终结果的稳定前缀', () => {
  const full = `结论A${block('memory:7|note=[x]')}结论B${block('memory:8')}尾巴`;
  const expected = '结论A结论B尾巴';
  let streamed = '';
  for (const char of full) {
    streamed += char;
    const visible = projectMemoryCitationText(streamed);
    assert.ok(
      expected.startsWith(visible),
      `中间态 ${JSON.stringify(visible)} 不是终态前缀`,
    );
  }
  assert.equal(projectMemoryCitationText(streamed), expected);
});
