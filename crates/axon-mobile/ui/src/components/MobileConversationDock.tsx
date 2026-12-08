import React from 'react';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import type { WorkspaceItem } from '@axon/ui-core/types';
import {
  CAPABILITY_PENDING_PLACEHOLDER,
  READ_ONLY_PLACEHOLDER,
  UNREGISTERED_SESSION_PLACEHOLDER,
  sessionWriteGate,
  voiceCapabilityPending,
} from '@axon/ui-core/sessionOpening';
import { InputDock, type InputDockProps } from '@axon/ui-core/components/conversation/InputDock';
import { NotificationDock } from '@axon/ui-core/components/conversation/NotificationDock';
import { PlanDock } from '@axon/ui-core/components/conversation/PlanDock';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Chip, Panel, Text } from '@axon/ui-core/components/ui/surfaces';
import { CloseIcon } from '@axon/ui-core/icons';

type VoiceTargetProps = NonNullable<InputDockProps['voiceTarget']>;

export interface MobileConversationDockProps {
  shownKey: string | null;
  sessionKey: string | null;
  workspace: WorkspaceItem | null;
  selection: SessionSelection | null;
  gate: ReturnType<typeof sessionWriteGate>;
  enterSubmits: boolean;
  stagedAttachments: AttachmentRef[];
  onRemoveStagedAttachment: (path: string) => void;
  incomingShareText: string | null;
  onClearIncomingShareText?: () => void;
  dockPlan: React.ComponentProps<typeof PlanDock>['plan'];
  notifications: React.ComponentProps<typeof NotificationDock>['notifications'];
  voiceStartToken: number;
  voiceStopToken: number;
  busy: boolean;
  model: string;
  models: string[];
  configLocked: boolean;
  reasoningEffort: string | null;
  onModelChange: (model: string) => void;
  onReasoningEffortChange: (effort: string) => void;
  onSubmit: (text: string, attachments: AttachmentRef[], structuredInput: string) => void;
  onRunCommand: NonNullable<InputDockProps['onRunCommand']>;
  error: string | null;
  working: InputDockProps['working'];
  onInterrupt: () => void;
  activeQuestion: InputDockProps['activeQuestion'];
  onAnswerQuestion: InputDockProps['onAnswerQuestion'];
  reopenToken: number;
  questionError: string | null;
  onDismissQuestionError: () => void;
  onPickAttachment: () => void;
  ensureVoiceSession: NonNullable<VoiceTargetProps['ensureSession']>;
  onVoiceTurn: NonNullable<VoiceTargetProps['onTurn']>;
  onVoiceCaptionSink: (text: string) => void;
  onVoicePhaseSink?: (phase: VoicePhase) => void;
}

/** 对话页底部停靠区：暂存附件标签、分享确认条、计划卡、通知卡与贴底输入坞。 */
export const MobileConversationDock: React.FC<MobileConversationDockProps> = ({
  shownKey,
  sessionKey,
  workspace,
  selection,
  gate,
  enterSubmits,
  stagedAttachments,
  onRemoveStagedAttachment,
  incomingShareText,
  onClearIncomingShareText,
  dockPlan,
  notifications,
  voiceStartToken,
  voiceStopToken,
  busy,
  model,
  models,
  configLocked,
  reasoningEffort,
  onModelChange,
  onReasoningEffortChange,
  onSubmit,
  onRunCommand,
  error,
  working,
  onInterrupt,
  activeQuestion,
  onAnswerQuestion,
  reopenToken,
  questionError,
  onDismissQuestionError,
  onPickAttachment,
  ensureVoiceSession,
  onVoiceTurn,
  onVoiceCaptionSink,
  onVoicePhaseSink,
}) => (
  <div className="relative z-40 shrink-0 bg-canvas">
    <div
      aria-hidden="true"
      className="pointer-events-none absolute inset-x-0 -top-6 h-6"
      style={{
        backgroundImage: 'linear-gradient(to top, var(--color-canvas), transparent)',
      }}
    />
    {stagedAttachments.length > 0 && (
      <div className="px-3 pb-1.5 flex flex-wrap gap-1.5">
        {stagedAttachments.map((item) => (
          <Chip key={item.path} className="gap-1">
            <span className="max-w-[140px] truncate">{item.name}</span>
            <button
              type="button"
              aria-label={`移除附件 ${item.name}`}
              className="inline-flex items-center justify-center min-w-[20px] min-h-[20px]"
              onClick={() => onRemoveStagedAttachment(item.path)}
            >
              <CloseIcon size={12} />
            </button>
          </Chip>
        ))}
      </div>
    )}
    {incomingShareText !== null && incomingShareText.length > 0 && (
      <div className="px-3 pb-2">
        <Panel clip className="p-2.5 space-y-2">
          <Text size="xs" strong className="block">
            已收到系统分享内容
          </Text>
          <Text tone="secondary" size="micro" className="block line-clamp-3">
            {incomingShareText}
          </Text>
          <div className="flex items-center justify-end gap-2">
            <Button
              variant="ghost"
              size="sm"
              className="min-h-[36px]"
              onClick={() => onClearIncomingShareText?.()}
            >
              忽略
            </Button>
            <Button
              variant="primary"
              size="sm"
              className="min-h-[36px] mobile-pressable"
              disabled={!gate.ready || gate.readOnly}
              onClick={() => {
                const text = incomingShareText;
                onClearIncomingShareText?.();
                onSubmit(text, [], '');
              }}
            >
              直接发送
            </Button>
          </div>
        </Panel>
      </div>
    )}
    <PlanDock key={shownKey} plan={dockPlan} />
    <NotificationDock notifications={notifications} variant="mobile" />
    <InputDock
      workspaceRoot={workspace?.path ?? null}
      workspaceId={selection?.workspaceId ?? workspace?.id ?? null}
      replyDestination={selection?.draft === true ? '' : (selection?.destination ?? '')}
      sessionId={selection?.draft === true ? '' : (selection?.sessionId ?? '')}
      voiceTarget={{
        ensureSession: ensureVoiceSession,
        onTurn: onVoiceTurn,
        capabilityPending: voiceCapabilityPending(
          gate,
          selection?.pending === true,
          workspace !== null || selection !== null,
        ),
      }}
      voiceCaptionSink={onVoiceCaptionSink}
      voicePhaseSink={onVoicePhaseSink}
      mobile
      enterSubmits={enterSubmits}
      voiceStartToken={voiceStartToken}
      voiceStopToken={voiceStopToken}
      compact={false}
      onPickAttachment={onPickAttachment}
      enabled={gate.ready && !gate.readOnly && (workspace !== null || selection !== null)}
      readOnly={gate.readOnly}
      disabledPlaceholder={
        gate.unregistered
          ? UNREGISTERED_SESSION_PLACEHOLDER
          : !gate.ready
            ? CAPABILITY_PENDING_PLACEHOLDER
            : gate.readOnly
              ? READ_ONLY_PLACEHOLDER
              : undefined
      }
      busy={busy}
      hintVisible={false}
      model={model}
      models={models}
      configLocked={configLocked}
      reasoningEffort={reasoningEffort}
      onModelChange={onModelChange}
      onReasoningEffortChange={onReasoningEffortChange}
      onSubmit={onSubmit}
      onRunCommand={onRunCommand}
      error={error}
      working={working}
      onInterrupt={onInterrupt}
      sessionKey={sessionKey}
      activeQuestion={activeQuestion}
      onAnswerQuestion={onAnswerQuestion}
      reopenToken={reopenToken}
      questionError={questionError}
      onDismissQuestionError={onDismissQuestionError}
    />
  </div>
);
