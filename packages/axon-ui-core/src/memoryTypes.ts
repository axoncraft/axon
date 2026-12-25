export type MemoryKind = 'profile' | 'preference' | 'experience' | 'knowledge' | 'procedure';
export type MemoryArchiveStatus = 'active' | 'archived' | 'all';
export type MemoryEmbeddingStatus = 'queued' | 'ready' | 'generated' | 'disabled' | 'failed' | 'unavailable';
export type MemoryMatchSource = 'lexical' | 'vector' | 'both' | 'trigger';

export interface MemoryCursor {
  /** u64 标识全程按十进制字符串传递。 */
  memoryId: string;
  updatedAtMs: number;
}

export interface MemoryRecord extends MemoryCursor {
  memoryKind: MemoryKind;
  state: 'active' | 'superseded' | 'archived';
  memorySummary?: string | null;
  title?: string | null;
  contentRef?: string | null;
  uri?: string | null;
  relativePath?: string | null;
  triggerCue?: string | null;
  tags?: string[];
  evidence?: string | null;
  body?: string | null;
  supersededBy?: string | null;
  supersededByUri?: string | null;
  createdAtMs: number;
  lastActiveAtMs?: number | null;
  archivedAtMs?: number | null;
  confidenceBasisPoints?: number | null;
  importanceBasisPoints?: number | null;
  decayedScoreBasisPoints?: number | null;
  halfLifeDays?: number | null;
  scope: 'personal' | 'workspace';
  namespaceRef?: string | null;
  matchSource?: MemoryMatchSource;
  scoreBasisPoints?: number;
  embeddingStatus?: MemoryEmbeddingStatus;
}

export interface MemoryLineageItem extends MemoryCursor {
  memoryKind: MemoryKind;
  uri: string;
  title?: string | null;
  summary: string;
  archived: boolean;
}

export interface MemoryDetail {
  status?: string;
  record: MemoryRecord;
  body?: string;
  lineage?: {
    supersedes: MemoryLineageItem[];
    supersededBy: MemoryLineageItem | null;
    edges?: { type: string; target: string }[];
  };
}

interface MemoryResult {
  status: string;
}

interface MemorySelectionResult extends MemoryResult {
  archiveStatus?: MemoryArchiveStatus;
  scope: string;
  namespaceRef?: string | null;
}

export interface MemoryTimelineResult extends MemorySelectionResult {
  memoryKind: MemoryKind | 'all';
  limit: number;
  records: MemoryRecord[];
  nextCursor?: MemoryCursor | null;
  embeddingStatus?: MemoryEmbeddingStatus;
  embeddingReason?: string | null;
}

export interface MemoryKindCount {
  memoryKind: MemoryKind;
  count: number;
}

export interface MemoryStatsResult extends MemorySelectionResult {
  totalRecords: number;
  activeRecords: number;
  archivedRecords: number;
  supersededRecords: number;
  memoryKindCounts: MemoryKindCount[];
}

export interface MemoryScopeOption {
  scope: string;
  scopeKind: 'personal' | 'workspace';
  namespaceRef: string;
  label: string;
  recordCount: number;
}

export interface MemoryScopesResult extends MemoryResult {
  scopes: MemoryScopeOption[];
}

export interface MemoryWriteInput {
  memoryKind: MemoryKind;
  summary: string;
  evidence: string;
  workspacePath?: string;
  supersedesMemoryIds?: (string | number)[];
  title?: string;
  triggerCue?: string;
  tags?: string[];
  body?: string;
  reviseInPlace?: boolean;
}

export interface MemoryWriteReceipt extends MemoryResult {
  records: Array<{
    memoryKind: MemoryKind;
    memoryId?: string | null;
    uri?: string | null;
    cardPath?: string | null;
    mergedExisting?: boolean;
    reviseInPlace?: boolean;
    embeddingStatus?: MemoryEmbeddingStatus;
    embeddingReason?: string | null;
  }>;
}

export interface MemoryConsolidateResult extends MemoryResult {
  trashCleaned: number;
  autoArchived: number;
  sidecarsCompacted: number;
  embeddingsQueued: number;
  indexGeneration?: string | null;
}

export interface MemoryActionResult extends MemoryResult {
  memoryId: string;
}
