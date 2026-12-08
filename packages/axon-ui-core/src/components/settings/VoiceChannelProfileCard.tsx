import React, { useEffect, useState } from 'react';
import {
  AlertCircleIcon,
  CheckIcon,
  ChevronDownIcon,
  CloseIcon,
  EditIcon,
  KeyIcon,
  PulseIcon,
  TrashIcon,
} from '../../icons';
import type {
  VoiceChannelDto,
  VoiceChannelInput,
  VoiceModelDto,
  VoiceModelInput,
} from '../../types';
import * as ipc from '../../ipc';
import { Button, Input, NumberInput, Switch } from '../ui/controls';
import { Dialog, Select } from '../ui/overlays';
import {
  Banner,
  Chip,
  FormField,
  ListRow,
  Panel,
  Text,
  ToggleField,
} from '../ui/surfaces';
import { SecretDialog } from './SecretDialog';
import { VoiceModelListEditor } from './VoiceModelListEditor';
import {
  apiKeyEnvPlaceholder,
  applyVoiceProtocolDefaults,
  baseUrlPlaceholder,
  EMPTY_VOICE_CHANNEL,
  normalizeVoiceSubmission,
  stripForeignVoiceModelTables,
  toVoiceChannelInput,
  toVoiceModelInput,
  validateVoiceChannelDraft,
  voiceBaseUrlHint,
  voiceProtocolLabel,
  voiceProtocolOptions,
} from './voiceOptions';

/*
 * 一张语音供应商卡片等于一个渠道档案：供应商连接参数加上它名下的 ASR / TTS 语音产品。
 *
 * 视觉与交互完全对齐 `ProviderProfileCard`：卡片头部常态展示身份、供应商标签、密钥状态
 * 与地址，点击「编辑」在同一张卡片内就地展开编辑区，保存时整卡一次原子落盘；
 * 传输链路、WebSocket 覆盖地址与调度优先级/权重收入默认折叠的「高级设置」，
 * 降低日常配置成本。
 */

export interface VoiceChannelProfileCardProps {
  /** 已登记的语音供应商；为空表示新建档案。 */
  channel: VoiceChannelDto | null;
  /** 该供应商名下的语音产品。 */
  models: VoiceModelDto[];
  /** 其他供应商的名称集合，用于本地重名即时提示。 */
  otherChannelNames: string[];
  /** 其他供应商名下产品的名称集合，用于段内重名即时提示。 */
  otherModelNames: string[];
  /** 是否处于展开编辑态。 */
  open: boolean;
  /** 协议权威候选。 */
  protocols?: readonly string[];
  /** 能力角色权威候选。 */
  roles?: readonly string[];
  /** 切换展开状态。 */
  onToggle: () => void;
  /** 任一写入（含密钥写入）成功后的刷新回调。 */
  onChanged: () => void;
  /** 关闭新建卡片。 */
  onCancelCreate: () => void;
}

export const VoiceChannelProfileCard: React.FC<VoiceChannelProfileCardProps> = ({
  channel,
  models,
  otherChannelNames,
  otherModelNames,
  open,
  protocols,
  roles,
  onToggle,
  onChanged,
  onCancelCreate,
}) => {
  const [draft, setDraft] = useState<VoiceChannelInput>(EMPTY_VOICE_CHANNEL);
  const [draftModels, setDraftModels] = useState<VoiceModelInput[]>([]);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [secretOpen, setSecretOpen] = useState(false);

  /*
   * 只在「展开的是哪条供应商」变化时重载草稿，不依赖父组件每次渲染新建的引用：
   * 这样配置密钥后触发父组件刷新状态时，不会把正在编辑的草稿覆盖掉。
   */
  const identity = channel?.name ?? null;
  const latest = React.useRef({ channel, models });
  latest.current = { channel, models };

  useEffect(() => {
    if (!open) return;
    setError(null);
    setBusy(false);
    const { channel: current, models: currentModels } = latest.current;
    if (current === null) {
      setDraft(EMPTY_VOICE_CHANNEL);
      setDraftModels([]);
      setAdvancedOpen(false);
    } else {
      const nextDraft = toVoiceChannelInput(current);
      setDraft(nextDraft);
      setDraftModels(currentModels.map(toVoiceModelInput));
      setAdvancedOpen(nextDraft.priority !== 0 || nextDraft.weight !== 1);
    }
  }, [open, identity]);

  const save = async () => {
    const validationError = validateVoiceChannelDraft(
      draft,
      draftModels,
      otherChannelNames,
      otherModelNames,
    );
    if (validationError !== null) {
      setError(validationError);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const normalized = normalizeVoiceSubmission(draft, draftModels);
      await ipc.saveVoiceChannelProfile(normalized.channel, normalized.models, channel?.name);
      onChanged();
      if (channel === null) onCancelCreate();
      else onToggle();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '保存语音供应商失败');
    } finally {
      setBusy(false);
    }
  };

  const remove = async () => {
    if (channel === null) return;
    setBusy(true);
    setError(null);
    try {
      await ipc.removeVoiceChannelProfile(channel.name);
      setConfirmRemove(false);
      onChanged();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '移除语音供应商失败');
      setConfirmRemove(false);
    } finally {
      setBusy(false);
    }
  };

  const isCreate = channel === null;
  const displayName = isCreate ? '新建供应商' : channel.name;
  const keyEnv = (draft.apiKeyEnv ?? '').trim();

  return (
    <Panel clip>
      <ListRow className="py-2.5">
        <PulseIcon size={15} className="shrink-0 text-text-secondary" />
        <div className="flex-1 min-w-0">
          <div className="flex items-center gap-2 min-w-0">
            <Text strong truncate className="min-w-0">
              {displayName}
            </Text>
            {!isCreate && <Chip>{voiceProtocolLabel(channel.protocol)}</Chip>}
            {!isCreate && !channel.enabled && <Chip tone="warning">已停用</Chip>}
            {!isCreate && (
              <Chip tone={channel.apiKeyConfigured ? 'ok' : 'neutral'}>
                {channel.apiKeyConfigured ? '已配密钥' : '未配密钥'}
              </Chip>
            )}
          </div>
          <Text tone="secondary" size="xs" mono truncate className="block mt-0.5 tabular-nums">
            {isCreate
              ? '填写连接信息与 ASR / TTS 产品后保存'
              : `${channel.baseUrl.length > 0 ? channel.baseUrl : '未填地址'} · ${models.length} 个产品`}
          </Text>
        </div>

        <div className="shrink-0 flex items-center">
          {isCreate ? (
            <Button variant="ghost" size="sm" onClick={onCancelCreate}>
              <CloseIcon size={13} />
              取消
            </Button>
          ) : (
            <Button variant="ghost" size="sm" onClick={onToggle}>
              <EditIcon size={13} />
              {open ? '收起' : '编辑'}
            </Button>
          )}
        </div>
      </ListRow>

      {open && (
        <div className="@container px-3 py-3 space-y-4 hairline-t border-border-hairline bg-surface">
          {error !== null && (
            <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={error} />
          )}

          <div className="grid grid-cols-1 @[480px]:grid-cols-2 gap-3">
            <FormField label="供应商">
              <Select
                label="语音供应商"
                value={draft.protocol}
                options={voiceProtocolOptions(protocols, draft.protocol)}
                onChange={(value) => {
                  setDraft((current) => applyVoiceProtocolDefaults(current, value));
                  setDraftModels((current) => stripForeignVoiceModelTables(current, value));
                  setError(null);
                }}
              />
            </FormField>
            <FormField label="名称">
              <Input
                value={draft.name}
                placeholder={draft.protocol === 'dashscope' ? '如 bailian' : '如 volcengine'}
                onChange={(event) => {
                  setDraft({ ...draft, name: event.target.value });
                  setError(null);
                }}
              />
            </FormField>
            <FormField label="接口地址" className="col-span-1 @[480px]:col-span-2">
              <Input
                value={draft.baseUrl}
                placeholder={baseUrlPlaceholder(draft.protocol)}
                onChange={(event) => {
                  setDraft({ ...draft, baseUrl: event.target.value });
                  setError(null);
                }}
              />
              {voiceBaseUrlHint(draft.protocol) !== undefined && (
                <Text tone="secondary" size="xs" className="block mt-1">
                  {voiceBaseUrlHint(draft.protocol)}
                </Text>
              )}
            </FormField>
            <FormField label="密钥变量" className="col-span-1 @[480px]:col-span-2">
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  value={draft.apiKeyEnv ?? ''}
                  placeholder={apiKeyEnvPlaceholder(draft.protocol)}
                  onChange={(event) => {
                    setDraft({ ...draft, apiKeyEnv: event.target.value });
                    setError(null);
                  }}
                  className="flex-1 min-w-[160px]"
                />
                <Button
                  variant="outline"
                  size="sm"
                  disabled={keyEnv.length === 0}
                  onClick={() => setSecretOpen(true)}
                >
                  <KeyIcon size={13} />
                  配置密钥
                </Button>
              </div>
            </FormField>
            <div className="col-span-1 @[480px]:col-span-2">
              <ToggleField
                label="启用"
                description="关闭后保留配置，但不参与调度"
                control={
                  <Switch
                    label="启用语音供应商"
                    checked={draft.enabled}
                    onChange={(next) => setDraft({ ...draft, enabled: next })}
                  />
                }
              />
            </div>
          </div>

          <div>
            <Button
              variant="ghost"
              size="sm"
              disabled={busy}
              onClick={() => setAdvancedOpen((current) => !current)}
            >
              <ChevronDownIcon
                size={12}
                className={`transition-transform ${advancedOpen ? 'rotate-0' : '-rotate-90'}`}
              />
              高级设置
            </Button>
            {advancedOpen && (
              <div className="mt-2 grid grid-cols-1 @[480px]:grid-cols-2 gap-3">
                <FormField label="优先级">
                  <NumberInput
                    label="供应商优先级"
                    value={draft.priority}
                    step={1}
                    integer
                    onChange={(next) => setDraft({ ...draft, priority: next })}
                  />
                </FormField>
                <FormField label="权重">
                  <NumberInput
                    label="供应商权重"
                    value={draft.weight}
                    min={1}
                    step={1}
                    integer
                    onChange={(next) => setDraft({ ...draft, weight: next })}
                  />
                </FormField>
              </div>
            )}
          </div>

          <VoiceModelListEditor
            protocol={draft.protocol}
            models={draftModels}
            roles={roles}
            disabled={busy}
            onChange={(next) => {
              setDraftModels(next);
              setError(null);
            }}
          />

          <div className="flex items-center gap-2">
            {!isCreate && (
              <Button
                variant="ghost"
                size="sm"
                disabled={busy}
                onClick={() => setConfirmRemove(true)}
              >
                <TrashIcon size={13} className="text-danger" />
                <span className="text-danger">移除供应商</span>
              </Button>
            )}
            <div className="ml-auto flex items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                disabled={busy}
                onClick={() => (isCreate ? onCancelCreate() : onToggle())}
              >
                <CloseIcon size={13} />
                取消
              </Button>
              <Button
                variant="primary"
                size="sm"
                disabled={busy}
                onClick={() => void save()}
              >
                <CheckIcon size={13} />
                {busy ? '保存中' : '保存'}
              </Button>
            </div>
          </div>
        </div>
      )}

      <Dialog
        open={confirmRemove}
        onClose={() => setConfirmRemove(false)}
        title={`移除供应商 ${displayName}`}
        size="sm"
        primary={{
          label: '确认移除',
          icon: <TrashIcon size={13} />,
          busy,
          onClick: () => void remove(),
        }}
        secondary={{
          label: '取消',
          icon: <CloseIcon size={13} />,
          disabled: busy,
          onClick: () => setConfirmRemove(false),
        }}
      >
        <Text size="row" className="block leading-relaxed">
          移除后将同步删除名下 {models.length} 个产品，不可撤销。
        </Text>
      </Dialog>

      <SecretDialog
        open={secretOpen}
        envKey={keyEnv}
        onClose={() => setSecretOpen(false)}
        onChanged={onChanged}
      />
    </Panel>
  );
};
