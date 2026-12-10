import React from 'react';
import { KeyIcon } from '../../icons';
import { Button, Input } from '../ui/controls';
import { Chip, Text } from '../ui/surfaces';

/*
 * 位置分区的密钥变量行：左侧标签与已配置状态，右侧动作，下方是环境变量名输入。
 * API Key 与腾讯签名密钥（SK）共用这一份实现，实际密钥只经 SecretDialog 写入 .env。
 */

interface LocationSecretRowProps {
  /** 行标签，例如「密钥变量」。 */
  label: string;
  /** 密钥是否已写入 .env 或进程环境。 */
  configured: boolean;
  /** 覆盖默认状态标签色调。 */
  chipTone?: 'ok' | 'warning' | 'neutral';
  /** 覆盖默认状态标签文案。 */
  chipLabel?: string;
  /** 环境变量名草稿。 */
  envDraft: string;
  onEnvDraftChange: (next: string) => void;
  /** 失焦或回车时提交变量名。 */
  onCommit: () => void;
  /** 保存中或测试中时禁用。 */
  busy: boolean;
  /** 仅禁用管理密钥按钮（例如未启用签名时）。 */
  manageDisabled?: boolean;
  /** 窄屏紧凑排布。 */
  compact: boolean;
  /** 输入框占位文案。 */
  placeholder?: string;
  /** 打开密钥管理弹窗。 */
  onManage: () => void;
  /** 管理按钮文案。 */
  manageLabel: string;
  /** 管理按钮之前的附加动作（例如「测试」）。 */
  actions?: React.ReactNode;
}

export const LocationSecretRow: React.FC<LocationSecretRowProps> = ({
  label,
  configured,
  chipTone,
  chipLabel,
  envDraft,
  onEnvDraftChange,
  onCommit,
  busy,
  manageDisabled = false,
  compact,
  placeholder,
  onManage,
  manageLabel,
  actions,
}) => (
  <div className="space-y-2.5">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <div className="flex items-center gap-2 min-w-0">
        <Text size="xs" tone="secondary">
          {label}
        </Text>
        <Chip tone={chipTone ?? (configured ? 'ok' : 'warning')}>
          {chipLabel ?? (configured ? '已配置' : '未配置')}
        </Chip>
      </div>
      <div className="flex items-center gap-2">
        {actions}
        <Button variant="outline" size="sm" disabled={busy || manageDisabled} onClick={onManage}>
          <KeyIcon size={13} />
          {manageLabel}
        </Button>
      </div>
    </div>
    <div className={compact ? 'w-full' : 'w-64'}>
      <Input
        aria-label={label}
        value={envDraft}
        placeholder={placeholder}
        disabled={busy}
        onChange={(event) => onEnvDraftChange(event.target.value)}
        onBlur={onCommit}
        onKeyDown={(event) => {
          if (event.key === 'Enter') event.currentTarget.blur();
        }}
      />
    </div>
  </div>
);
