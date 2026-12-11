import React, { useCallback, useEffect, useState } from 'react';
import type { MobileDeviceFacts } from '@axon/ui-core/ipcTunnel';
import { mobileDeviceFacts, mobileSetDeviceFacts } from '@axon/ui-core/ipcTunnel';
import { Button, Input } from '@axon/ui-core/components/ui/controls';
import {
  Banner,
  FormField,
  LoadingState,
  Panel,
  Text,
} from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon, CheckIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import {
  buildDeviceFactsPatch,
  countFactChars,
  describeSaveOutcome,
  isFactDirty,
  MAX_DEVICE_FACT_CHARS,
  validateFactDraft,
} from './deviceFactsForm';

/** 「这台设备」卡片：编辑本机设备名与标签，供下次配对时上报主机。 */
export interface MobileDeviceFactsPanelProps {
  /** 主机是否可达：设备事实是纯本地数据，不可达只提示、不阻断编辑。 */
  hostOnline: boolean;
}

export const MobileDeviceFactsPanel: React.FC<MobileDeviceFactsPanelProps> = ({ hostOnline }) => {
  const [facts, setFacts] = useState<MobileDeviceFacts | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [nameDraft, setNameDraft] = useState('');
  const [tagDraft, setTagDraft] = useState('');
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saveDetails, setSaveDetails] = useState<string[] | null>(null);

  const load = useCallback(async (): Promise<void> => {
    setLoading(true);
    setLoadError(null);
    try {
      const next = await mobileDeviceFacts();
      setFacts(next);
      setNameDraft(next.name ?? '');
      setTagDraft(next.tag ?? '');
    } catch (error) {
      setLoadError(error instanceof Error ? error.message : '读取设备信息失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  if (loading && facts === null) {
    return (
      <Panel clip className="p-4">
        <LoadingState label="正在读取设备信息" />
      </Panel>
    );
  }

  const nameField = { draft: nameDraft, baseline: facts?.name ?? '', label: '设备名称' as const };
  const tagField = { draft: tagDraft, baseline: facts?.tag ?? '', label: '设备标签' as const };
  const nameError = validateFactDraft(nameField);
  const tagError = validateFactDraft(tagField);
  const dirty = isFactDirty(nameField) || isFactDirty(tagField);

  const reset = (): void => {
    setNameDraft(facts?.name ?? '');
    setTagDraft(facts?.tag ?? '');
    setSaveError(null);
    setSaveDetails(null);
    triggerHaptic('selection');
  };

  const save = async (): Promise<void> => {
    if (saving || !dirty || nameError !== null || tagError !== null) return;
    const patch = buildDeviceFactsPatch(nameField, tagField);
    if ('error' in patch) {
      setSaveError(patch.error);
      return;
    }
    setSaving(true);
    setSaveError(null);
    setSaveDetails(null);
    try {
      const after = await mobileSetDeviceFacts(patch.name, patch.tag);
      setFacts(after);
      setNameDraft(after.name ?? '');
      setTagDraft(after.tag ?? '');
      setSaveDetails(describeSaveOutcome(patch, after));
      triggerHaptic('confirm');
    } catch (error) {
      setSaveError(error instanceof Error ? error.message : '保存设备信息失败');
      triggerHaptic('selection');
    } finally {
      setSaving(false);
    }
  };

  return (
    <Panel clip className="p-4 space-y-3">
      <div className="flex items-center justify-between gap-2">
        <Text size="sm" strong>
          这台设备
        </Text>
        <Text tone="tertiary" size="micro">
          下次配对时上报
        </Text>
      </div>
      <Text tone="secondary" size="xs" className="block">
        主机端用它认出这台机器；设备型号由硬件决定，不可编辑。
      </Text>
      {!hostOnline && (
        <Text tone="tertiary" size="xs" className="block">
          主机当前不可达，设备信息仍会保存在本机，下次配对时上报。
        </Text>
      )}
      {loadError !== null && (
        <Banner
          tone="danger"
          icon={<AlertCircleIcon size={14} />}
          title="无法读取设备信息"
          details={[loadError]}
          action={
            <Button variant="outline" size="sm" onClick={() => void load()}>
              重试
            </Button>
          }
        />
      )}
      {saveDetails !== null && (
        <Banner
          tone="success"
          icon={<CheckIcon size={14} />}
          title="设备信息已保存"
          details={saveDetails}
          action={
            <Button variant="ghost" size="sm" onClick={() => setSaveDetails(null)}>
              知道了
            </Button>
          }
        />
      )}
      {saveError !== null && (
        <Banner
          tone="danger"
          icon={<AlertCircleIcon size={14} />}
          title="设备信息未能写入本机"
          details={[saveError]}
        />
      )}
      <FormField label="设备名称">
        <Input
          value={nameDraft}
          onChange={(event) => setNameDraft(event.target.value)}
          onClear={() => setNameDraft('')}
          placeholder={facts?.name ?? '未采集到系统设备名'}
          disabled={saving || loadError !== null}
          aria-invalid={nameError !== null}
          aria-label="设备名称"
        />
        <div className="flex items-center justify-between gap-2">
          <Text tone="tertiary" size="micro" className="flex-1 min-w-0">
            决定主机端 Key 的标签；留空保存会清除本机覆盖。
          </Text>
          <Text tone={nameError !== null ? 'danger' : 'tertiary'} size="micro">
            {countFactChars(nameDraft.trim())}/{MAX_DEVICE_FACT_CHARS}
          </Text>
        </div>
        {nameError !== null && (
          <Text tone="danger" size="micro" className="block">
            {nameError}
          </Text>
        )}
      </FormField>
      <FormField label="设备标签">
        <Input
          value={tagDraft}
          onChange={(event) => setTagDraft(event.target.value)}
          onClear={() => setTagDraft('')}
          placeholder={facts?.tag ?? '未设置，按型号派生'}
          disabled={saving || loadError !== null}
          aria-invalid={tagError !== null}
          aria-label="设备标签"
        />
        <div className="flex items-center justify-between gap-2">
          <Text tone="tertiary" size="micro" className="flex-1 min-w-0">
            只用于主机密钥列表区分设备；留空则跟随型号派生。
          </Text>
          <Text tone={tagError !== null ? 'danger' : 'tertiary'} size="micro">
            {countFactChars(tagDraft.trim())}/{MAX_DEVICE_FACT_CHARS}
          </Text>
        </div>
        {tagError !== null && (
          <Text tone="danger" size="micro" className="block">
            {tagError}
          </Text>
        )}
      </FormField>
      <div className="flex items-center justify-between gap-2">
        <Text tone="tertiary" size="micro" className="flex-1 min-w-0">
          型号：{facts?.model ?? '未采集'}
        </Text>
        <div className="flex shrink-0 gap-2">
          <Button
            variant="ghost"
            size="md"
            className="min-h-[44px]"
            disabled={!dirty || saving}
            onClick={reset}
          >
            还原
          </Button>
          <Button
            variant="primary"
            size="md"
            className="min-h-[44px]"
            disabled={!dirty || saving || nameError !== null || tagError !== null}
            aria-busy={saving}
            onClick={() => void save()}
          >
            {saving ? '正在保存…' : '保存设备信息'}
          </Button>
        </div>
      </div>
    </Panel>
  );
};
