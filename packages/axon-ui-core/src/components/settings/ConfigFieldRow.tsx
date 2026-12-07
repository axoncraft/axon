import React, { useState } from 'react';
import type { ConfigKeySpec } from '../../types';
import { Button, Input, NumberInput, Switch, Textarea } from '../ui/controls';
import { Select } from '../ui/overlays';
import { Text } from '../ui/surfaces';
import { KeyIcon } from '../../icons';
import { SecretDialog } from './SecretDialog';
import {
  configDetail,
  configLabel,
  configMultilineSpec,
  configOptionLabel,
  configSecretAction,
} from '../../configCopy';

/*
 * 单条配置项：左侧只留一行中文友好名称与一行说明，改动即时生效。
 * 真实配置键与只读标记放进悬浮提示，避免每行堆三行文字干扰阅读。
 *
 * 几何：标签与控件首行对齐（items-start），控件列固定 224px。
 * 「配置密钥」放在标签行右端，不进入控件列，因此所有行的输入框
 * 保持同一宽度与同一右轴，不会因为多一个按钮而整体左移。
 */

/** 这些键的取值必须来自已登记的模型目录，而不是自由文本。 */
/// 向量模型键：候选项必须限定为支持向量检索的模型。
const EMBEDDING_MODEL_KEY = 'memory.embedding.model';

const MODEL_REFERENCE_KEYS = new Set([
  'agent.default_model',
  'agent.fast_model',
  'memory.embedding.model',
]);

/** 默认控件列宽度常量：已在下方响应式中按 @[480px]:w-56 挂载，避免静态提取遗漏。 */
const CONTROL_WIDTH = 'w-56';

/** 悬浮提示：真实配置键加上中文说明，便于对回配置文件。 */
function buildTooltip(spec: ConfigKeySpec): string {
  const detail = configDetail(spec);
  const parts = [configLabel(spec), spec.key];
  if (detail.length > 0) parts.splice(1, 0, detail);
  if (!spec.editable) parts.push('该配置项只读');
  return parts.join('\n');
}

interface ConfigFieldRowProps {
  /** 权威键规格。 */
  spec: ConfigKeySpec;
  /** 界面上当前显示的值。 */
  value: string;
  /** 已登记模型名称，供模型引用类键使用。 */
  modelNames: string[];
  /** 支持向量检索的模型名称，仅向量模型键使用。 */
  embeddingModelNames?: string[];
  /** 取值变化，立即生效。 */
  onChange: (next: string) => void;
  /** 该行是否正在写入。 */
  busy?: boolean;
  /** 是否隐藏说明：移动端只留标签与控件，说明仍保留在整行悬浮提示里。 */
  hideDetail?: boolean;
}

export const ConfigFieldRow: React.FC<ConfigFieldRowProps> = ({
  spec,
  value,
  modelNames,
  embeddingModelNames = [],
  onChange,
  busy = false,
  hideDetail = false,
}) => {
  // 向量模型只能从支持向量检索的模型里选，其余模型引用键列出全部已登记模型。
  const candidateModels = spec.key === EMBEDDING_MODEL_KEY ? embeddingModelNames : modelNames;
  const referenceOptions = Array.from(new Set(candidateModels));
  /*
   * 模型引用键的当前取值可能已经不在候选里：供应商被停用、模型被删除之后，
   * 配置里还留着这条引用。触发器照旧显示真值（见 `Select` 的 `current?.label ?? value`），
   * 这里补一句说明，免得它被读成下拉框坏了。
   */
  const staleModelReference =
    MODEL_REFERENCE_KEYS.has(spec.key) &&
    value.trim() !== '' &&
    !referenceOptions.includes(value.trim());

  const label = configLabel(spec);
  const detail = configDetail(spec);
  const [secretOpen, setSecretOpen] = useState(false);
  const fixedSecret = configSecretAction(spec.key);
  const multiline = configMultilineSpec(spec.key);
  const secretButton =
    fixedSecret !== null ? (
      <Button variant="ghost" size="sm" disabled={busy} onClick={() => setSecretOpen(true)}>
        <KeyIcon size={13} />
        {fixedSecret.buttonLabel}
      </Button>
    ) : null;

  const control = (() => {
    // 布尔项优先判定：启用禁用一类配置即使带 true/false 候选，也必须用开关而不是下拉。
    if (spec.kind === 'bool') {
      return (
        <div className="flex justify-end">
          <Switch
            label={label}
            checked={value === 'true'}
            disabled={!spec.editable || busy}
            onChange={(next) => onChange(next ? 'true' : 'false')}
          />
        </div>
      );
    }
    if (MODEL_REFERENCE_KEYS.has(spec.key)) {
      return (
        <Select
          label={label}
          value={value}
          disabled={!spec.editable || busy}
          options={referenceOptions.map((name) => ({ value: name, label: name }))}
          onChange={onChange}
        />
      );
    }
    if (spec.options.length > 0) {
      return (
        <Select
          label={label}
          value={value}
          disabled={!spec.editable || busy}
          options={spec.options.map((option) => ({
            value: option,
            label: configOptionLabel(spec.key, option),
          }))}
          onChange={onChange}
        />
      );
    }
    if (spec.kind === 'unsigned') {
      return (
        <NumberInput
          key={`${value}:${busy}`}
          label={label}
          value={Number(value) || 0}
          min={0}
          disabled={!spec.editable || busy}
          onChange={(next) => onChange(String(next))}
        />
      );
    }
    if (multiline !== null) {
      return (
        <Textarea
          resizable
          rows={multiline.rows}
          aria-label={label}
          placeholder={multiline.placeholder}
          disabled={!spec.editable || busy}
          defaultValue={value}
          key={`${value}:${busy}`}
          spellCheck={false}
          className={multiline.mono ? 'font-mono' : ''}
          onBlur={(event) => {
            if (event.target.value !== value) onChange(event.target.value);
          }}
          onKeyDown={(event) => {
            if ((event.metaKey || event.ctrlKey) && event.key === 'Enter') {
              event.currentTarget.blur();
            }
          }}
        />
      );
    }
    return (
      <Input
        aria-label={label}
        disabled={!spec.editable || busy}
        defaultValue={value}
        key={`${value}:${busy}`}
        onBlur={(event) => {
          if (event.target.value !== value) onChange(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') {
            event.currentTarget.blur();
          }
        }}
      />
    );
  })();

  const headerBlock = (
    <div className="min-w-0 flex-1">
      <div className="flex items-center justify-between gap-3">
        <Text truncate className="min-w-0">
          {label}
        </Text>
        {secretButton}
      </div>
      {!hideDetail && detail.length > 0 && (
        <Text tone="secondary" size="xs" className="mt-0.5 block">
          {detail}
        </Text>
      )}
      {staleModelReference && (
        <Text tone="secondary" size="xs" className="mt-0.5 block">
          当前值不在可用清单里（供应商已停用或模型已删除）
        </Text>
      )}
    </div>
  );

  const isBoolean = spec.kind === 'bool';

  return (
    <div className="@container">
      {multiline !== null ? (
        <div className="space-y-2 py-3.5" title={buildTooltip(spec)}>
          {headerBlock}
          <div>{control}</div>
        </div>
      ) : isBoolean ? (
        <div className="flex items-start justify-between gap-4 py-3.5" title={buildTooltip(spec)}>
          {headerBlock}
          <div className="shrink-0">{control}</div>
        </div>
      ) : (
        <div
          className="flex flex-col gap-2 py-3.5 @[480px]:flex-row @[480px]:items-start @[480px]:justify-between @[480px]:gap-6"
          title={buildTooltip(spec)}
        >
          {headerBlock}
          <div className={`w-full shrink-0 @[480px]:w-56 ${CONTROL_WIDTH === 'w-56' ? '' : CONTROL_WIDTH}`}>
            {control}
          </div>
        </div>
      )}

      {fixedSecret !== null && (
        <SecretDialog
          open={secretOpen}
          envKey={fixedSecret.envVar}
          onClose={() => setSecretOpen(false)}
          onChanged={() => undefined}
        />
      )}
    </div>
  );
};
