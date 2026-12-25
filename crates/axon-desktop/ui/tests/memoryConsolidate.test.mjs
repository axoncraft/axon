import assert from 'node:assert/strict';
import test from 'node:test';

import { consolidateNotice } from '../../../../packages/axon-ui-core/src/components/memory/memoryModel.ts';

test('consolidateNotice formats full result', () => {
  const msg = consolidateNotice({
    status: 'memory_consolidated',
    trashCleaned: 2,
    autoArchived: 3,
    sidecarsCompacted: 1,
    embeddingsQueued: 4,
    indexGeneration: 'gen-42',
  });
  assert.equal(
    msg,
    '索引整理完成：压实 1 个索引库，自然归档 3 条，清理过期回收 2 条，回补向量 4 条',
  );
});

test('consolidateNotice handles zero counts', () => {
  const msg = consolidateNotice({
    status: 'memory_consolidated',
    trashCleaned: 0,
    autoArchived: 0,
    sidecarsCompacted: 0,
    embeddingsQueued: 0,
    indexGeneration: null,
  });
  assert.equal(msg, '索引已是最新状态');
});
