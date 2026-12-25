import React, { useEffect, useState } from 'react';
import { AlertCircleIcon } from '../icons';
import * as ipc from '../ipc';
import type { MemoryKind, MemoryRecord, MemoryWriteReceipt } from '../memoryTypes';
import {
  MEMORY_KINDS, MEMORY_ENTRY_FIELDS, draftEntriesFromJson, isMemoryKind, isWorkspaceKind,
  memoryKindLabel, normalizeDraft, parseMemoryTags,
} from './memoryDraft';
import { memoryError, type RegisterBack } from './memory/memoryModel';
import { Button, Input, SegmentedControl, Textarea } from './ui/controls';
import { Dialog, Select } from './ui/overlays';
import { Banner, FormField } from './ui/surfaces';

interface MemoryEditorProps {
  record: MemoryRecord | null;
  defaultKind: MemoryKind;
  defaultWorkspacePath?: string;
  mobile: boolean;
  registerBack?: RegisterBack;
  onClose: () => void;
  onSaved: (receipt: MemoryWriteReceipt) => void;
}

const modes = [
  { value: 'revise', label: '直接修改' },
  { value: 'replace', label: '新建替代' },
] as const;

export const MemoryEditor: React.FC<MemoryEditorProps> = ({
  record, defaultKind, defaultWorkspacePath, mobile, registerBack, onClose, onSaved,
}) => {
  const [kind, setKind] = useState(record?.memoryKind ?? defaultKind);
  const [title, setTitle] = useState(record?.title ?? '');
  const [summary, setSummary] = useState(record?.memorySummary ?? '');
  const [triggerCue, setTriggerCue] = useState(record?.triggerCue ?? '');
  const [tagsText, setTagsText] = useState(record?.tags?.join('，') ?? '');
  const [evidence, setEvidence] = useState(record?.evidence ?? '');
  const [body, setBody] = useState(record?.body ?? '');
  const [workspacePath, setWorkspacePath] = useState('');
  const [mode, setMode] = useState<'revise' | 'replace'>('revise');
  const [entry, setEntry] = useState<'form' | 'json'>('form');
  const [jsonText, setJsonText] = useState('');
  const [saving, setSaving] = useState(false);
  const [errors, setErrors] = useState<string[]>([]);
  const json = !record && !mobile && entry === 'json';
  const needsPath = !record && isWorkspaceKind(kind);
  const errorRef = React.useRef<HTMLDivElement>(null);

  useEffect(() => registerBack?.(() => {
    if (!saving) onClose();
    return true;
  }), [registerBack, saving, onClose]);
  useEffect(() => {
    if (errors.length) errorRef.current?.scrollIntoView({ block: 'nearest' });
  }, [errors]);

  const submit = async () => {
    if (saving) return;
    setErrors([]);
    setSaving(true);
    try {
      if (json) {
        const result = draftEntriesFromJson(jsonText);
        if (result.errors.length) {
          setErrors(result.errors);
          return;
        }
        onSaved(await ipc.memoryWriteBatch(result.entries));
      } else {
        const input = normalizeDraft({
          memoryKind: kind, summary, evidence, title, triggerCue, body,
          tags: parseMemoryTags(tagsText),
          workspacePath: needsPath ? workspacePath : undefined,
        }, Boolean(record));
        const receipt = record
          ? await ipc.memoryUpdate(record.memoryId, { ...input, reviseInPlace: mode === 'revise' })
          : await ipc.memoryWrite(input);
        onSaved(receipt);
      }
    } catch (error) {
      setErrors([memoryError(error)]);
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog open title={record ? `编辑记忆 · ${memoryKindLabel(kind)}` : '新增记忆'}
      size={mobile ? 'md' : 'lg'} placement={mobile ? 'upper' : 'center'}
      onClose={() => { if (!saving) onClose(); }}
      primary={{ label: '保存', busyLabel: '保存中', busy: saving, onClick: () => void submit() }}
      secondary={{ label: '取消', disabled: saving, onClick: onClose }}>
      {errors.length > 0 && <div role="alert" ref={errorRef} className="[overflow-wrap:anywhere]">
        <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title="未能保存记忆" details={errors} />
      </div>}
      <fieldset disabled={saving} className={`space-y-3 min-w-0 ${mobile ? '[&_button]:min-h-11 [&_input]:min-h-11 [&_.hairline:has(input)]:min-h-11' : ''}`}>
        {record ? (
          <div className="space-y-1.5">
            <SegmentedControl label="修改方式" value={mode} onChange={setMode} options={modes} />
            <p className="text-meta text-text-secondary">{mode === 'revise'
              ? '保留原编号修改'
              : '旧卡退出召回，可追溯'}</p>
          </div>
        ) : !mobile && (
          <SegmentedControl label="录入方式" value={entry} onChange={setEntry}
            options={[{ value: 'form', label: '表单录入' }, { value: 'json', label: 'JSON 录入' }]} />
        )}
        {json ? (
          <>
            <FormField label="批量录入">
              <Textarea rows={12} value={jsonText} onChange={(e) => setJsonText(e.target.value)}
                placeholder={'[{"memoryKind":"preference","summary":"偏好简短回复","evidence":"用户明确要求"}]'} />
            </FormField>
            <p className="text-meta text-text-secondary [overflow-wrap:anywhere]">
              支持单条或数组。字段：{MEMORY_ENTRY_FIELDS.join('、')}。
            </p>
          </>
        ) : (
          <>
            {!record && <div className="flex items-center gap-3">
              <span className="text-meta text-text-secondary">记忆类型</span>
              <Select label="记忆类型" options={MEMORY_KINDS} value={kind}
                onChange={(value) => { if (isMemoryKind(value)) setKind(value); }} />
            </div>}
            {needsPath && <div className="space-y-1">
              <FormField label="文件夹目录（必填）">
                <Input value={workspacePath} onChange={(e) => setWorkspacePath(e.target.value)} required />
              </FormField>
              {defaultWorkspacePath && <Button size="sm" onClick={() => setWorkspacePath(defaultWorkspacePath)}>使用当前工作区</Button>}
            </div>}
            <FormField label="标题（选填）">
              <Input value={title} onChange={(e) => setTitle(e.target.value)} />
            </FormField>
            <FormField label="摘要（必填）">
              <Textarea rows={2} required value={summary} onChange={(e) => setSummary(e.target.value)} />
            </FormField>
            <FormField label="触发线索（选填）">
              <Textarea rows={2} value={triggerCue} onChange={(e) => setTriggerCue(e.target.value)}
                placeholder="何时想起它，如：推送失败" />
            </FormField>
            <FormField label="标签（选填）">
              <Input value={tagsText} onChange={(e) => setTagsText(e.target.value)} placeholder="用逗号或空格分隔" />
            </FormField>
            <FormField label="证据（必填）">
              <Textarea rows={3} required value={evidence} onChange={(e) => setEvidence(e.target.value)} />
            </FormField>
            <FormField label="补充正文（选填）">
              <Textarea rows={4} value={body} onChange={(e) => setBody(e.target.value)} />
            </FormField>
          </>
        )}
      </fieldset>
    </Dialog>
  );
};
