/*
 * Memory citation 展示投影。
 *
 * 模型输出末尾会附 <oai-mem-citation>…</oai-mem-citation> 内部引用块，属内部协议，
 * 面向用户的界面不展示。与 Rust 侧 crates/axon-memory/src/citation/citation.rs 的
 * project_memory_citation_text 保持同一语义：完整块隐藏，流式半截起始标签与未闭合块暂缓展示。
 */

/** Memory citation 起始标签。 */
export const MEMORY_CITATION_START_TAG = '<oai-mem-citation>';
/** Memory citation 结束标签。 */
export const MEMORY_CITATION_END_TAG = '</oai-mem-citation>';

/** 只读取已经闭合的引用块，不把大编号转成浮点数。 */
export function extractMemoryCitationIds(text: string): string[] {
  const ids = new Set<string>();
  let offset = 0;
  while (offset < text.length) {
    const start = text.indexOf(MEMORY_CITATION_START_TAG, offset);
    if (start < 0) break;
    const from = start + MEMORY_CITATION_START_TAG.length;
    const end = text.indexOf(MEMORY_CITATION_END_TAG, from);
    if (end < 0) break;
    for (const match of text.slice(from, end).matchAll(/\bmemory:([1-9]\d*)(?=[|<,;\s]|$)/g)) {
      ids.add(match[1]);
    }
    offset = end + MEMORY_CITATION_END_TAG.length;
  }
  return [...ids];
}

/**
 * 生成面向用户的文本投影，隐藏内部 Memory citation 标记。
 *
 * 输入可以是持续增长的流式累计文本：若 citation 块或起始标签尚未接收完整，
 * 对应尾部会暂缓展示，避免把半截内部协议泄漏给用户。
 */
export function projectMemoryCitationText(text: string): string {
  let visible = '';
  let remaining = text;
  for (;;) {
    const startIndex = remaining.indexOf(MEMORY_CITATION_START_TAG);
    if (startIndex === -1) {
      const holdback = trailingStartTagPrefixLen(remaining);
      visible += remaining.slice(0, remaining.length - holdback);
      return visible;
    }
    visible += remaining.slice(0, startIndex);
    const citation = remaining.slice(startIndex + MEMORY_CITATION_START_TAG.length);
    const endIndex = citation.indexOf(MEMORY_CITATION_END_TAG);
    if (endIndex === -1) return visible;
    remaining = citation.slice(endIndex + MEMORY_CITATION_END_TAG.length);
  }
}

function trailingStartTagPrefixLen(text: string): number {
  for (let length = MEMORY_CITATION_START_TAG.length - 1; length >= 1; length -= 1) {
    if (text.endsWith(MEMORY_CITATION_START_TAG.slice(0, length))) return length;
  }
  return 0;
}
