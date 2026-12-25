import test from 'node:test';
import assert from 'node:assert/strict';
import { extractMemoryCitationIds, projectMemoryCitationText } from '../src/conversation/memoryCitation.ts';
import { draftEntriesFromJson, normalizeDraft, parseMemoryTags } from '../src/components/memoryDraft.ts';
import { countKinds, memoryTitle, scopeOptions, writeNotice } from '../src/components/memory/memoryModel.ts';

const block = (entries) => `<oai-mem-citation><citation_entries>${entries}</citation_entries></oai-mem-citation>`;

test('完整块保留大编号和首次引用顺序，忽略块外文本与半截尾巴', () => {
  const text = `memory:11${block('memory:9007199254740993|note=[入口]\nmemory:9')}${block('memory:9 memory:13')}<oai-mem-citation>memory:1`;
  assert.deepEqual(extractMemoryCitationIds(text), ['9007199254740993', '9', '13']);
  assert.equal(projectMemoryCitationText(text), 'memory:11');
});

test('未闭合的所有流式前缀、非引用文本与非法编号均无引用', () => {
  const full = block('memory:81');
  for (let n = 0; n < full.length; n++) assert.deepEqual(extractMemoryCitationIds(full.slice(0, n)), []);
  assert.deepEqual(extractMemoryCitationIds(full), ['81']);
  for (const text of ['memory:8', '', block('memory:-8 memory:12abc memory:1.5 memory:0')]) {
    assert.deepEqual(extractMemoryCitationIds(text), []);
  }
});

const base = { memoryKind: 'profile', summary: '摘要', evidence: '原始证据' };
test('表单与 JSON 共用长度上限，补充正文保留缩进，标签去重', () => {
  const tags = parseMemoryTags('一，二, 三\n一');
  assert.deepEqual(tags, ['一', '二', '三']);
  const input = { ...base, tags, body: '  缩进\n', title: '𠮷'.repeat(80), triggerCue: '线'.repeat(300) };
  assert.equal(draftEntriesFromJson(JSON.stringify([input])).entries[0].body, input.body);
  assert.equal(normalizeDraft({ ...base, memoryKind: 'procedure' }, true).workspacePath, undefined);
  for (const bad of [{ title: '长'.repeat(81) }, { body: '长'.repeat(16001) }, { triggerCue: '长'.repeat(301) },
    { tags: Array(11).fill('标签') }, { tags: [1] }, { supersedesMemoryIds: [Number.MAX_SAFE_INTEGER + 1] }]) {
    const result = draftEntriesFromJson(JSON.stringify([base, { ...base, ...bad }]));
    assert.equal(result.entries.length, 0);
    assert.equal(result.errors.length, 1);
  }
});

test('筛选合计、命名空间、标题与写入回执', () => {
  assert.equal(countKinds([{ memoryKind: 'profile', count: 3 }, { memoryKind: 'knowledge', count: 7 }]).all, 10);
  assert.equal(scopeOptions([{ scope: 'workspace:repo', scopeKind: 'workspace', label: '仓库' }]).at(-1).value, 'workspace:repo');
  assert.equal(memoryTitle({ memorySummary: '记'.repeat(45) }), '记'.repeat(40));
  assert.match(writeNotice({ records: [{ embeddingStatus: 'queued' }] }), /后台生成/);
  assert.match(writeNotice({ records: [{ embeddingStatus: 'failed', embeddingReason: '超时' }] }), /超时/);
});
