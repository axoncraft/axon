import type {
  MemoryArchiveStatus, MemoryConsolidateResult, MemoryKind, MemoryKindCount, MemoryMatchSource,
  MemoryRecord, MemoryScopeOption, MemoryWriteReceipt,
} from '../../memoryTypes';
import { MEMORY_KINDS } from '../memoryDraft';

export type KindFilter = MemoryKind | 'all';
export type StatusFilter = Exclude<MemoryArchiveStatus, 'all'>;
export type MemoryAction = 'archive' | 'unarchive' | 'forget' | 'remove';
export type RegisterBack = (handler: () => boolean) => () => void;

export const kindOptions = [{ value: 'all' as const, label: '全部' }, ...MEMORY_KINDS];
export const statusOptions = [
  { value: 'active', label: '活跃' },
  { value: 'archived', label: '已归档' },
] as const;

export const matchLabels: Record<MemoryMatchSource, string> = {
  both: '语义 + 关键词', lexical: '关键词', vector: '语义', trigger: '触发线索',
};

export const memoryTitle = (record: MemoryRecord): string =>
  record.title?.trim() || Array.from(record.memorySummary?.trim() ?? '').slice(0, 40).join('') || '未命名记忆';

export const isReplaced = (record: MemoryRecord): boolean =>
  record.state === 'superseded' || Boolean(record.supersededBy || record.supersededByUri);

export const isArchived = (record: MemoryRecord): boolean =>
  record.archivedAtMs != null || record.state === 'archived';

export const archiveAction = (record: MemoryRecord): 'archive' | 'unarchive' =>
  isArchived(record) ? 'unarchive' : 'archive';

export const actionLabels = {
  archive: '归档', unarchive: '取消归档', forget: '遗忘', remove: '永久删除',
};

export const actionNotices = {
  archive: '已归档，不再参与召回', unarchive: '已取消归档',
  forget: '已移入回收站', remove: '已永久删除',
};

export const writeNotice = ({ records }: MemoryWriteReceipt): string => {
  const prefix = records.length > 1 ? `已写入 ${records.length} 条记忆` : '已写入记忆';
  const failed = records.find((r) => r.embeddingStatus === 'failed' || r.embeddingStatus === 'unavailable');
  if (failed) {
    return `${prefix}，关键词检索正常；语义向量暂未生成${failed.embeddingReason ? `（${failed.embeddingReason}）` : ''}`;
  }
  if (records.some((r) => r.embeddingStatus === 'queued')) {
    return `${prefix}，关键词立即可搜，语义向量正在后台生成`;
  }
  return records[0]?.reviseInPlace ? '已修订本条记忆，编号不变' : prefix;
};

export const consolidateNotice = (result: MemoryConsolidateResult): string => {
  const parts: string[] = [];
  if (result.sidecarsCompacted > 0) parts.push(`压实 ${result.sidecarsCompacted} 个索引库`);
  if (result.autoArchived > 0) parts.push(`自然归档 ${result.autoArchived} 条`);
  if (result.trashCleaned > 0) parts.push(`清理过期回收 ${result.trashCleaned} 条`);
  if (result.embeddingsQueued > 0) parts.push(`回补向量 ${result.embeddingsQueued} 条`);
  return parts.length > 0 ? `索引整理完成：${parts.join('，')}` : '索引已是最新状态';
};

export const memoryError = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

export function memoryTime(ms: number): string {
  const date = new Date(ms);
  const clock = date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
  const month = date.getMonth() + 1;
  const day = date.getDate();
  const year = date.getFullYear();
  const prefix = year === new Date().getFullYear() ? `${month}/${day}` : `${year}年${month}月${day}日`;
  return `${prefix} ${clock}`;
}

export function scopeOptions(scopes: MemoryScopeOption[]) {
  const options = [
    { value: 'all', label: '全部位置' },
    { value: 'personal', label: '个人记忆' },
    { value: 'workspace', label: '工作区记忆' },
  ];
  for (const item of scopes) {
    if (item.scopeKind !== 'workspace') continue;
    const value = item.scope.startsWith('workspace:') ? item.scope : `workspace:${item.namespaceRef}`;
    options.push({ value, label: item.label });
  }
  return options;
}

export function scopeLabel(record: MemoryRecord, scopes: MemoryScopeOption[]): string {
  if (record.scope === 'personal') return '个人记忆';
  const entry = scopes.find((s) => record.namespaceRef && s.namespaceRef === record.namespaceRef);
  return entry?.label.split('（')[0] || '工作区记忆';
}

export function countKinds(counts: MemoryKindCount[]): Record<KindFilter, number> {
  const totals = { all: 0, profile: 0, preference: 0, experience: 0, knowledge: 0, procedure: 0 };
  for (const { memoryKind, count } of counts) {
    totals[memoryKind] += count;
    totals.all += count;
  }
  return totals;
}
