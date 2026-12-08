import React, { useEffect, useRef, useState } from 'react';
import { ChevronDownIcon, PlusIcon, TrashIcon } from '../../icons';
import type { VoiceModelInput } from '../../types';
import { Button, Input, NumberInput } from '../ui/controls';
import { Select } from '../ui/overlays';
import { Chip, EmptyState, FormField, Panel, SectionHeading, Text } from '../ui/surfaces';
import {
  EMPTY_VOICE_MODEL,
  hasProtocolAsrTables,
  voiceModelIdPlaceholder,
  voiceRoleBadge,
  voiceRoleOptions,
  voiceSpeakerPlaceholder,
} from './voiceOptions';

/*
 * 单个语音供应商名下的语音产品清单编辑器。
 *
 * 视觉骨架与 `ModelListEditor` 保持一致（SectionHeading + Panel clip + 发丝分隔行 +
 * 底部添加按钮）；不做产品预置，聚焦 ASR（语音识别）与 TTS（语音合成）核心参数，
 * 调度优先级与权重收入行内折叠高级区，降低配置成本。
 */

interface VoiceModelListEditorProps {
  /** 所在供应商协议，用于生成针对性的占位提示。 */
  protocol: string;
  /** 该供应商名下的语音产品草稿。 */
  models: VoiceModelInput[];
  /** 支持的语音能力角色权威列表。 */
  roles?: readonly string[];
  /** 是否禁用编辑。 */
  disabled?: boolean;
  /** 草稿变化回调。 */
  onChange: (models: VoiceModelInput[]) => void;
}

export const VoiceModelListEditor: React.FC<VoiceModelListEditorProps> = ({
  protocol,
  models,
  roles,
  disabled = false,
  onChange,
}) => {
  const nextIdRef = useRef(models.length);
  const [rowIds, setRowIds] = useState<string[]>(() =>
    models.map((_entry, at) => `voice-row-${at}`),
  );
  const [expandedAdvanced, setExpandedAdvanced] = useState<Record<string, boolean>>({});

  useEffect(() => {
    setRowIds((prev) => {
      if (prev.length === models.length) return prev;
      if (prev.length > models.length) return prev.slice(0, models.length);
      const next = [...prev];
      while (next.length < models.length) {
        next.push(`voice-row-${nextIdRef.current}`);
        nextIdRef.current += 1;
      }
      return next;
    });
    if (models.length === 0) {
      setExpandedAdvanced({});
    }
  }, [models.length]);

  const patch = (index: number, next: Partial<VoiceModelInput>) => {
    onChange(models.map((model, at) => (at === index ? { ...model, ...next } : model)));
  };

  const toggleAdvanced = (rowId: string) => {
    setExpandedAdvanced((prev) => ({ ...prev, [rowId]: !prev[rowId] }));
  };

  const removeAt = (index: number, rowId: string) => {
    setRowIds((prev) => prev.filter((_id, at) => at !== index));
    setExpandedAdvanced((prev) => {
      if (!(rowId in prev)) return prev;
      const next = { ...prev };
      delete next[rowId];
      return next;
    });
    onChange(models.filter((_entry, at) => at !== index));
  };

  const appendRow = () => {
    const newId = `voice-row-${nextIdRef.current}`;
    nextIdRef.current += 1;
    setRowIds((prev) => [...prev, newId]);
    onChange([...models, { ...EMPTY_VOICE_MODEL }]);
  };

  return (
    <section className="space-y-2" aria-label="语音产品清单">
      <SectionHeading title="语音产品" description={`已配置 ${models.length} 项（ASR / TTS）`} />

      <Panel clip>
        {models.length === 0 ? (
          <EmptyState title="暂无语音产品" description="点击下方按钮添加 ASR 或 TTS 产品" />
        ) : (
          <div className="divide-hairline divide-border-hairline">
            {models.map((model, index) => {
              const rowId = rowIds[index] ?? `voice-row-fallback-${index}`;
              const hasTables = hasProtocolAsrTables(model, protocol);
              const showAdvanced =
                expandedAdvanced[rowId] === true ||
                model.priority !== 0 ||
                model.weight !== 1 ||
                hasTables;
              return (
                <div key={rowId} className="px-3 py-3 space-y-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 min-w-0">
                      <Text tone="secondary" size="xs" truncate className="min-w-0">
                        {model.name.length > 0
                          ? `产品 ${index + 1} · ${model.name}`
                          : `产品 ${index + 1}`}
                      </Text>
                      <Chip>{voiceRoleBadge(model.role)}</Chip>
                    </div>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={disabled}
                      onClick={() => removeAt(index, rowId)}
                    >
                      <TrashIcon size={13} className="text-danger" />
                      <span className="text-danger">移除</span>
                    </Button>
                  </div>

                  <div className="grid grid-cols-2 gap-2">
                    <FormField label="类型">
                      <Select
                        label={`产品 ${index + 1} 类型`}
                        value={model.role}
                        disabled={disabled}
                        options={voiceRoleOptions(roles, model.role)}
                        onChange={(value) => patch(index, { role: value })}
                      />
                    </FormField>
                    <FormField label="名称">
                      <Input
                        value={model.name}
                        disabled={disabled}
                        placeholder="如 doubao-tts"
                        onChange={(event) => patch(index, { name: event.target.value })}
                      />
                    </FormField>
                    <FormField label="产品 ID" className="col-span-2">
                      <Input
                        value={model.id}
                        disabled={disabled}
                        placeholder={voiceModelIdPlaceholder(protocol, model.role)}
                        onChange={(event) => patch(index, { id: event.target.value })}
                      />
                    </FormField>

                    {model.role === 'tts' && (
                      <>
                        <FormField label="音色">
                          <Input
                            value={model.voice}
                            disabled={disabled}
                            placeholder={voiceSpeakerPlaceholder(protocol)}
                            onChange={(event) => patch(index, { voice: event.target.value })}
                          />
                        </FormField>
                        <FormField label="语速">
                          <NumberInput
                            label={`产品 ${index + 1} 语速`}
                            value={model.speechRate}
                            min={-50}
                            max={100}
                            step={5}
                            integer
                            disabled={disabled}
                            onChange={(next) => patch(index, { speechRate: next })}
                          />
                        </FormField>
                      </>
                    )}
                  </div>

                  <div>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={disabled}
                      onClick={() => toggleAdvanced(rowId)}
                    >
                      <ChevronDownIcon
                        size={12}
                        className={`transition-transform ${showAdvanced ? 'rotate-0' : '-rotate-90'}`}
                      />
                      高级设置
                    </Button>
                    {showAdvanced && (
                      <div className="mt-2 grid grid-cols-2 gap-2">
                        <FormField label="优先级">
                          <NumberInput
                            label={`产品 ${index + 1} 优先级`}
                            value={model.priority}
                            step={1}
                            integer
                            disabled={disabled}
                            onChange={(next) => patch(index, { priority: next })}
                          />
                        </FormField>
                        <FormField label="权重">
                          <NumberInput
                            label={`产品 ${index + 1} 权重`}
                            value={model.weight}
                            min={1}
                            step={1}
                            integer
                            disabled={disabled}
                            onChange={(next) => patch(index, { weight: next })}
                          />
                        </FormField>
                        {model.role === 'asr' && protocol === 'volcengine-ark-multimodal' && (
                          <>
                            <FormField label="热词表 ID">
                              <Input
                                value={model.boostingTableId ?? ''}
                                disabled={disabled}
                                placeholder="可选，自学习平台热词表 ID"
                                onChange={(event) =>
                                  patch(index, { boostingTableId: event.target.value })
                                }
                              />
                            </FormField>
                            <FormField label="替换词表 ID">
                              <Input
                                value={model.correctTableId ?? ''}
                                disabled={disabled}
                                placeholder="可选，云端替换纠错表 ID"
                                onChange={(event) =>
                                  patch(index, { correctTableId: event.target.value })
                                }
                              />
                            </FormField>
                          </>
                        )}
                        {model.role === 'asr' && protocol === 'dashscope' && (
                          <FormField label="定制热词 ID" className="col-span-2">
                            <Input
                              value={model.vocabularyId ?? ''}
                              disabled={disabled}
                              placeholder="可选，百炼定制热词 vocabulary_id"
                              onChange={(event) =>
                                patch(index, { vocabularyId: event.target.value })
                              }
                            />
                          </FormField>
                        )}
                      </div>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </Panel>

      <Button
        variant="outline"
        size="sm"
        disabled={disabled}
        onClick={appendRow}
      >
        <PlusIcon size={13} />
        添加产品
      </Button>
    </section>
  );
};
