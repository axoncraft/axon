import type { MemoryKind, MemoryWriteInput } from '../memoryTypes';

export const MEMORY_KINDS: Array<{ value: MemoryKind; label: string; scope: 'personal' | 'workspace' }> = [
  { value: 'profile', label: '画像', scope: 'personal' },
  { value: 'preference', label: '偏好', scope: 'personal' },
  { value: 'experience', label: '经验', scope: 'workspace' },
  { value: 'knowledge', label: '知识', scope: 'workspace' },
  { value: 'procedure', label: '流程', scope: 'workspace' },
];

export const MEMORY_ENTRY_FIELDS = [
  'memoryKind', 'summary', 'evidence', 'workspacePath', 'supersedesMemoryIds',
  'title', 'triggerCue', 'tags', 'body',
];
export const scopeOfKind = (kind: MemoryKind): 'personal' | 'workspace' =>
  MEMORY_KINDS.find((item) => item.value === kind)?.scope ?? 'workspace';
export const memoryKindLabel = (kind: MemoryKind): string =>
  MEMORY_KINDS.find((item) => item.value === kind)?.label ?? '记忆';
export const isPersonalKind = (kind: MemoryKind): boolean => scopeOfKind(kind) === 'personal';
export const isWorkspaceKind = (kind: MemoryKind): boolean => scopeOfKind(kind) === 'workspace';
export const isMemoryKind = (value: unknown): value is MemoryKind =>
  typeof value === 'string' && MEMORY_KINDS.some((item) => item.value === value);

export const parseMemoryTags = (text: string): string[] =>
  [...new Set(text.split(/[\s,，]+/u).filter(Boolean))];

export interface MemoryDraftResult {
  entries: MemoryWriteInput[];
  errors: string[];
}

/** 编辑从目标记忆继承位置。新建与批量录入共用同一套字段校验。 */
export function normalizeDraft(source: Record<string, unknown>, editing = false): MemoryWriteInput {
  const unknown = Object.keys(source).filter((key) => !MEMORY_ENTRY_FIELDS.includes(key));
  if (unknown.length) throw new Error(`不支持字段 ${unknown.join('、')}`);
  const { memoryKind, summary, evidence, workspacePath, supersedesMemoryIds, tags } = source;
  if (!isMemoryKind(memoryKind)) throw new Error(`memoryKind 必须是 ${MEMORY_KINDS.map((k) => k.value).join('、')}`);
  if (typeof summary !== 'string' || !summary.trim()) throw new Error('摘要（summary）不能为空');
  if (typeof evidence !== 'string' || !evidence.trim()) throw new Error('证据（evidence）不能为空');
  if (!editing && isWorkspaceKind(memoryKind) && (typeof workspacePath !== 'string' || !workspacePath.trim())) {
    throw new Error('工作区记忆必须提供 workspacePath 文件夹目录');
  }
  if (isPersonalKind(memoryKind) && workspacePath !== undefined) {
    throw new Error('画像与偏好属于个人（Personal）记忆，不能提供 workspacePath');
  }
  if (supersedesMemoryIds !== undefined && !Array.isArray(supersedesMemoryIds)) {
    throw new Error('supersedesMemoryIds 必须是数组');
  }
  const entry: MemoryWriteInput = {
    memoryKind,
    summary: summary.trim(),
    evidence: evidence.trim(),
    workspacePath: typeof workspacePath === 'string' ? workspacePath.trim() : undefined,
    supersedesMemoryIds: supersedesMemoryIds?.map((id: unknown) => {
      if (typeof id === 'string' && /^[1-9]\d*$/.test(id)) return id;
      if (typeof id === 'number' && Number.isSafeInteger(id) && id > 0) return String(id);
      throw new Error('替代目标必须是正整数，大编号请用十进制字符串');
    }),
  };
  for (const [key, label, limit] of [
    ['title', '标题', 80], ['triggerCue', '触发线索', 300], ['body', '补充正文', 16000],
  ] as const) {
    const value = source[key];
    if (value === undefined) continue;
    if (typeof value !== 'string' || Array.from(value).length > limit) {
      throw new Error(`${label}必须是 ${limit} 字以内的文本`);
    }
    entry[key] = key === 'body' ? value : value.trim();
  }
  if (tags !== undefined) {
    if (!Array.isArray(tags) || tags.length > 10 || tags.some((tag) => typeof tag !== 'string' || !tag.trim())) {
      throw new Error('标签必须是最多 10 个非空文本组成的数组');
    }
    entry.tags = [...new Set(tags.map((tag: string) => tag.trim()))];
  }
  return entry;
}

export function draftEntriesFromJson(text: string): MemoryDraftResult {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (failure) {
    return { entries: [], errors: [`JSON 解析失败：${failure instanceof Error ? failure.message : '未知错误'}`] };
  }
  if (parsed && typeof parsed === 'object' && 'records' in parsed) {
    if (Object.keys(parsed).length !== 1 || !Array.isArray(parsed.records)) {
      return { entries: [], errors: ['包装对象只允许包含 records 数组'] };
    }
    parsed = parsed.records;
  }
  const items: unknown[] = Array.isArray(parsed) ? parsed : [parsed];
  if (!items.length) return { entries: [], errors: ['JSON 中没有可写入的记忆条目'] };
  const entries: MemoryWriteInput[] = [];
  const errors: string[] = [];
  items.forEach((item, index) => {
    try {
      if (!item || typeof item !== 'object' || Array.isArray(item)) throw new Error('必须是对象');
      entries.push(normalizeDraft(item as Record<string, unknown>));
    } catch (error) {
      errors.push(`第 ${index + 1} 条：${error instanceof Error ? error.message : String(error)}`);
    }
  });
  return { entries: errors.length ? [] : entries, errors };
}
