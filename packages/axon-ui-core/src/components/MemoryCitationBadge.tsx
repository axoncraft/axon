import React, { useContext, useEffect, useState } from 'react';
import { AlertCircleIcon } from '../icons';
import * as ipc from '../ipc';
import type { MemoryDetail } from '../memoryTypes';
import { memoryKindLabel } from './memoryDraft';
import { MemoryDetailContent } from './memory/MemoryDetailContent';
import { memoryError, memoryTitle } from './memory/memoryModel';
import { Button } from './ui/controls';
import { Dialog } from './ui/overlays';
import { Banner, Chip, LoadingState } from './ui/surfaces';

export const MemoryNavigation = React.createContext<((id: string) => void) | null>(null);

async function loadCitation(id: string) {
  const result = await ipc.memoryGet(id);
  if (result?.record?.memoryId !== id) throw new Error('未找到对应的记忆');
  return result;
}

const CitationRow: React.FC<{ id: string; onDetail: (id: string) => void }> = ({ id, onDetail }) => {
  const [detail, setDetail] = useState<MemoryDetail | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    let current = true;
    void loadCitation(id).then((result) => {
      if (current) setDetail(result);
    }, (failure) => { if (current) setError(memoryError(failure)); });
    return () => { current = false; };
  }, [id]);
  if (error) return <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={`无法读取记忆 ${id}：${error}`} />;
  if (!detail) return <LoadingState label="正在读取引用" />;
  const { record } = detail;
  return (
    <section className="space-y-2 text-row [overflow-wrap:anywhere]">
      <h3 className="text-body font-semibold"><Chip>{memoryKindLabel(record.memoryKind)}</Chip> {memoryTitle(record)}</h3>
      <p>{record.memorySummary}</p>
      {record.evidence && <p className="whitespace-pre-wrap text-text-secondary">证据：{record.evidence}</p>}
      <Button className="axon-touch-target" variant="outline" onClick={() => onDetail(id)}>打开记忆详情</Button>
    </section>
  );
};

const ReadOnlyDetail: React.FC<{ id: string; onBack: () => void; go: (id: string) => void }> = ({ id, onBack, go }) => {
  const [detail, setDetail] = useState<MemoryDetail | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    let current = true;
    void loadCitation(id).then(
      (value) => { if (current) setDetail(value); },
      (failure) => { if (current) setError(memoryError(failure)); },
    );
    return () => { current = false; };
  }, [id, retry]);
  return <MemoryDetailContent detail={detail} scopes={[]} error={error} onNavigate={go} onBack={onBack}
    onRetry={() => { setError(null); setRetry(retry + 1); }} />;
};

export const MemoryCitationBadge: React.FC<{ ids: string[] }> = ({ ids }) => {
  const [open, setOpen] = useState(false);
  const [trail, setTrail] = useState<string[]>([]);
  const navigate = useContext(MemoryNavigation);
  const id = trail.at(-1);
  if (!ids.length) return null;
  return (
    <>
      <button type="button" className="axon-touch-target ml-1 text-xs text-text-secondary hover:text-text-link focus-visible:outline-focus tabular-nums"
        onClick={() => setOpen(true)}>引用了 {ids.length} 条记忆</button>
      <Dialog open={open} title={id ? '记忆详情' : '引用的记忆'} size="lg"
        onClose={() => { setOpen(false); setTrail([]); }}>
        {open && (id
          ? <ReadOnlyDetail key={id} id={id} onBack={() => setTrail(trail.slice(0, -1))} go={(next) => setTrail([...trail, next])} />
          : ids.map((key) => <CitationRow key={key} id={key} onDetail={navigate ?? ((next) => setTrail([next]))} />))}
      </Dialog>
    </>
  );
};
