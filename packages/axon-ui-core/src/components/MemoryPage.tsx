import React, { useCallback, useEffect, useRef, useState } from 'react';
import { AlertCircleIcon, CheckIcon, DatabaseIcon, PlusIcon, RefreshIcon } from '../icons';
import * as ipc from '../ipc';
import type {
  MemoryCursor, MemoryDetail, MemoryRecord, MemoryScopeOption, MemoryStatsResult, MemoryWriteReceipt,
} from '../memoryTypes';
import { MemoryEditor } from './MemoryEditor';
import { MemoryCardList } from './memory/MemoryCardList';
import { MemoryToolbar, type MemoryScopeRenderProps } from './memory/MemoryToolbar';
import type { MemoryDetailRenderProps } from './memory/MemoryDetailContent';
import { MemoryConfirmation, MemoryDetailDialog, type Confirmation } from './memory/MemoryDetailDialog';
import {
  actionNotices, consolidateNotice, countKinds, memoryError, writeNotice,
  type KindFilter, type MemoryAction, type RegisterBack, type StatusFilter,
} from './memory/memoryModel';
import { Button, IconButton } from './ui/controls';
import { PageShell } from './ui/shell';
import { Banner, EmptyState } from './ui/surfaces';

export type { MemoryDetailRenderProps, MemoryScopeRenderProps };

export interface MemoryPageProps {
  connected?: boolean;
  layout?: 'auto' | 'desktop' | 'mobile';
  mobile?: boolean;
  embedded?: boolean;
  defaultWorkspacePath?: string;
  onRegisterRefresh?: (refresh: (() => void) | null) => void;
  renderDetail?: (props: MemoryDetailRenderProps) => React.ReactNode;
  renderScopes?: (props: MemoryScopeRenderProps) => React.ReactNode;
  initialMemoryId?: string | null;
  onConsumeInitialMemoryId?: () => void;
  registerBack?: RegisterBack;
}

const actions = {
  archive: ipc.memoryArchive, unarchive: ipc.memoryUnarchive,
  forget: ipc.memoryForget, remove: ipc.memoryRemove,
};

export const MemoryPage: React.FC<MemoryPageProps> = ({
  connected = true, mobile = false, layout = 'auto', embedded = false, defaultWorkspacePath,
  onRegisterRefresh, renderDetail, renderScopes, initialMemoryId, onConsumeInitialMemoryId, registerBack,
}) => {
  const compact = layout === 'auto' ? mobile : layout === 'mobile';
  const [kind, setKind] = useState<KindFilter>('all');
  const [status, setStatus] = useState<StatusFilter>('active');
  const [scope, setScope] = useState('all');
  const [text, setText] = useState('');
  const [query, setQuery] = useState('');
  const [scopes, setScopes] = useState<MemoryScopeOption[]>([]);
  const [stats, setStats] = useState<MemoryStatsResult | null>(null);
  const [statsError, setStatsError] = useState('');
  const [scopeError, setScopeError] = useState('');
  const [rows, setRows] = useState<MemoryRecord[]>([]);
  const [cursor, setCursor] = useState<MemoryCursor | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [notice, setNotice] = useState('');
  const [version, setVersion] = useState(0);
  const reload = useCallback(() => setVersion((n) => n + 1), []);
  const listRequest = useRef(0);
  const [trail, setTrail] = useState<string[]>([]);
  const [detail, setDetail] = useState<MemoryDetail | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [detailVersion, setDetailVersion] = useState(0);
  const [editing, setEditing] = useState<MemoryRecord | null | undefined>();
  const [editId, setEditId] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<Confirmation | null>(null);
  const [busy, setBusy] = useState(false);
  const [consolidating, setConsolidating] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const memoryId = trail.at(-1);

  useEffect(() => {
    onRegisterRefresh?.(reload);
    return () => onRegisterRefresh?.(null);
  }, [reload, onRegisterRefresh]);

  useEffect(() => {
    if (!text.trim()) {
      setQuery('');
      return;
    }
    const timer = window.setTimeout(() => setQuery(text.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [text]);

  useEffect(() => {
    if (!connected) return;
    let current = true;
    setScopeError('');
    void ipc.memoryScopes().then(
      (result) => { if (current) setScopes(result.scopes); },
      (error) => { if (current) setScopeError(`读取位置失败：${memoryError(error)}`); },
    );
    return () => { current = false; };
  }, [connected, version]);

  useEffect(() => {
    if (!connected) return;
    let current = true;
    setStats(null);
    setStatsError('');
    void ipc.memoryStats(scope, status).then(
      (result) => { if (current) setStats(result); },
      (error) => { if (current) setStatsError(`读取统计失败：${memoryError(error)}`); },
    );
    return () => { current = false; };
  }, [connected, scope, status, version]);

  const load = useCallback(async (after?: MemoryCursor) => {
    const token = ++listRequest.current;
    setListError(null);
    setLoading(!after);
    setLoadingMore(Boolean(after));
    if (!after) {
      setRows([]);
      setCursor(null);
    }
    try {
      const page = await ipc.memoryList(kind, scope, status, query ? 100 : 50, after, query);
      if (token !== listRequest.current) return;
      setRows((previous) => {
        if (!after) return page.records;
        const byId = new Map(previous.map((r) => [r.memoryId, r]));
        for (const r of page.records) byId.set(r.memoryId, r);
        return Array.from(byId.values());
      });
      const next = page.nextCursor;
      const stuck = next && after && after.updatedAtMs === next.updatedAtMs && after.memoryId === next.memoryId;
      setCursor(query || stuck ? null : next ?? null);
    } catch (error) {
      if (token === listRequest.current) setListError(memoryError(error));
    } finally {
      if (token === listRequest.current) {
        setLoading(false);
        setLoadingMore(false);
      }
    }
  }, [kind, scope, status, query]);

  useEffect(() => {
    if (connected) void load();
    return () => { listRequest.current += 1; };
  }, [connected, load, version]);

  useEffect(() => {
    if (!initialMemoryId || !connected) return;
    setTrail([initialMemoryId]);
    onConsumeInitialMemoryId?.();
  }, [connected, initialMemoryId, onConsumeInitialMemoryId]);

  useEffect(() => {
    if (!connected || !memoryId) return;
    let current = true;
    setDetail(null);
    setDetailError(null);
    void ipc.memoryGet(memoryId).then((value) => {
      if (!current) return;
      if (value.record.memoryId !== memoryId) throw new Error('返回的记忆编号与请求不匹配');
      const full = { ...value, record: { ...value.record, body: value.body ?? value.record.body } };
      setDetail(full);
      if (editId === memoryId) setEditing(full.record);
    }).catch((error) => { if (current) setDetailError(memoryError(error)); });
    return () => { current = false; };
  }, [connected, memoryId, editId, detailVersion]);

  const closeDetail = () => {
    setTrail([]);
    setEditId(null);
    setDetail(null);
    setActionError(null);
  };
  const open = (record: MemoryRecord, edit = false) => {
    setActionError(null);
    setDetailError(null);
    setEditId(edit ? record.memoryId : null);
    setTrail([record.memoryId]);
  };
  const execute = async (record: MemoryRecord, action: MemoryAction) => {
    if (busy) return;
    setBusy(true);
    setActionError(null);
    try {
      await actions[action](record.memoryId);
      setConfirm(null);
      closeDetail();
      setNotice(actionNotices[action]);
      reload();
    } catch (error) {
      setActionError(memoryError(error));
    } finally {
      setBusy(false);
    }
  };
  const requestAction = (record: MemoryRecord, action: MemoryAction) => {
    setActionError(null);
    if (action === 'forget' || action === 'remove') setConfirm({ record, action });
    else void execute(record, action);
  };
  const saved = (receipt: MemoryWriteReceipt) => {
    setEditing(undefined);
    closeDetail();
    setNotice(writeNotice(receipt));
    reload();
  };
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(''), 4500);
    return () => window.clearTimeout(timer);
  }, [notice]);

  // 搜索只返回当前类型的前 100 条，不能据此反推其他类型的总量。
  const counts = stats ? countKinds(stats.memoryKindCounts) : {};
  const matched = query && !loading && !listError ? rows.length : undefined;
  const current = detail?.record.memoryId === memoryId ? detail : null;
  const detailProps: MemoryDetailRenderProps | null = memoryId ? {
    memoryId, detail: current, scopes, busy, error: detailError || actionError,
    onRetry: () => { setActionError(null); setDetailVersion((n) => n + 1); },
    onNavigate: (id) => {
      if (busy) return;
      setActionError(null);
      setTrail((ids) => [...ids, id]);
    },
    onBack: trail.length > 1 ? () => {
      if (busy) return;
      setActionError(null);
      setTrail((ids) => ids.slice(0, -1));
    } : undefined,
    onClose: () => { if (!busy) closeDetail(); },
    onEdit: setEditing, onAction: requestAction,
  } : null;
  const handleConsolidate = async () => {
    if (!connected || consolidating || busy) return;
    setConsolidating(true);
    setActionError(null);
    try {
      const result = await ipc.memoryConsolidate();
      setNotice(consolidateNotice(result));
      reload();
    } catch (error) {
      setActionError(`整理索引失败：${memoryError(error)}`);
    } finally {
      setConsolidating(false);
    }
  };
  const create = () => setEditing(null);
  const content = connected ? (
    <>
      <MemoryToolbar mobile={compact} kind={kind} onKind={setKind} status={status} onStatus={setStatus}
        query={text} onQuery={setText} counts={counts} matched={matched} scope={scope} scopes={scopes}
        onScope={setScope} renderScopes={renderScopes} onCreate={embedded ? create : undefined} />
      {notice && <div role="status" className="mb-2">
        <Banner tone="success" icon={<CheckIcon size={16} />} title={notice} />
      </div>}
      <MemoryCardList key={JSON.stringify([kind, status, scope, query])} records={rows} mobile={compact}
        error={listError || statsError || scopeError || (!memoryId && !confirm ? actionError : null)}
        loading={loading} loadingMore={loadingMore} searching={Boolean(query)} scopes={scopes} busy={busy}
        onDetail={(record) => open(record)} onEdit={(record) => open(record, true)} onAction={requestAction}
        onRetry={() => { setActionError(null); reload(); }}
        onMore={cursor ? () => void load(cursor) : undefined} />
      {editing !== undefined ? (
        <MemoryEditor record={editing} defaultKind={kind === 'all' ? (scope.startsWith('workspace') ? 'knowledge' : 'profile') : kind}
          defaultWorkspacePath={defaultWorkspacePath} mobile={compact || embedded} registerBack={registerBack}
          onClose={() => { setEditing(undefined); if (editId) closeDetail(); }} onSaved={saved} />
      ) : confirm ? (
        <MemoryConfirmation {...confirm} busy={busy} error={actionError} registerBack={registerBack}
          onClose={() => { setConfirm(null); setActionError(null); }}
          onConfirm={() => void execute(confirm.record, confirm.action)} />
      ) : detailProps && (renderDetail ? renderDetail(detailProps) : <MemoryDetailDialog {...detailProps} />)}
    </>
  ) : <EmptyState icon={<AlertCircleIcon size={24} />} title="尚未连接，暂时无法读取记忆" />;
  if (embedded) return <div className="flex flex-1 min-w-0 min-h-0 flex-col overflow-clip px-3 pt-2">{content}</div>;
  return (
    <PageShell title="记忆管理" fill wide actions={<>
      <Button variant="outline" size="sm" onClick={() => void handleConsolidate()} disabled={!connected || consolidating || busy}>
        <DatabaseIcon size={14} />{consolidating ? '整理中…' : '立即整理索引'}
      </Button>
      <IconButton label="刷新" onClick={reload} disabled={!connected || loading}><RefreshIcon size={14} /></IconButton>
      <Button variant="primary" size="sm" onClick={create} disabled={!connected}><PlusIcon size={14} />新增记忆</Button>
    </>}>{content}</PageShell>
  );
};
