import React from 'react';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import type { VoiceDockControls } from '@axon/ui-core/components/conversation/useVoiceDockBridge';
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
import { dispatchInsertComposerDraft } from '@axon/ui-core/hostBridge';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Chip, Panel, Text } from '@axon/ui-core/components/ui/surfaces';
import { CloseIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';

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
  incomingShareSource?: 'share' | 'clipboard';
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
  onVoiceMutedSink?: (muted: boolean) => void;
  onVoiceStartingSink?: (starting: boolean) => void;
  onVoiceControlsSink?: (controls: VoiceDockControls | null) => void;
  onHoldHaptic?: (kind: 'selection' | 'long_press' | 'confirm') => void;
}

interface ShareIntentAction {
  readonly key: string;
  readonly label: string;
  readonly buildPrompt: (raw: string) => string;
}

const SHARE_INTENT_ACTIONS: readonly ShareIntentAction[] = [
  {
    key: 'summarize',
    label: '提炼要点',
    buildPrompt: (raw) => `请提炼以下内容的核心要点与待办结论：\n\n${raw}`,
  },
  {
    key: 'debug',
    label: '排查报错',
    buildPrompt: (raw) => `请分析以下报错或异常上下文，定位可能根因并给出修复建议：\n\n${raw}`,
  },
  {
    key: 'remember',
    label: '记入记忆',
    buildPrompt: (raw) => `请将以下信息整理后记入长期记忆，并简述已沉淀的要点：\n\n${raw}`,
  },
];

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
  incomingShareSource = 'share',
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
  onVoiceMutedSink,
  onVoiceStartingSink,
  onVoiceControlsSink,
  onHoldHaptic,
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
            {incomingShareSource === 'clipboard' ? '已读取剪贴板内容' : '已收到系统分享内容'}
          </Text>
          <Text tone="secondary" size="micro" className="block line-clamp-3">
            {incomingShareText}
          </Text>
          <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
            {SHARE_INTENT_ACTIONS.map((intent) => (
              <Button
                key={intent.key}
                variant="outline"
                size="sm"
                className="min-h-[38px] axon-touch-target mobile-pressable"
                disabled={!gate.ready || gate.readOnly || busy}
                onClick={() => {
                  triggerHaptic('confirm');
                  const text = incomingShareText;
                  onClearIncomingShareText?.();
                  onSubmit(intent.buildPrompt(text), [], '');
                }}
              >
                {intent.label}
              </Button>
            ))}
          </div>
          <div className="flex flex-wrap items-center justify-end gap-2">
            <Button
              variant="ghost"
              size="sm"
              className="min-h-[40px] axon-touch-target"
              onClick={() => {
                triggerHaptic('selection');
                onClearIncomingShareText?.();
              }}
            >
              忽略
            </Button>
            <Button
              variant="outline"
              size="sm"
              className="min-h-[40px] axon-touch-target mobile-pressable"
              disabled={!gate.ready || gate.readOnly || busy}
              onClick={() => {
                triggerHaptic('selection');
                const text = incomingShareText;
                onClearIncomingShareText?.();
                dispatchInsertComposerDraft(text);
              }}
            >
              填入输入框
            </Button>
            <Button
              variant="primary"
              size="sm"
              className="min-h-[40px] axon-touch-target mobile-pressable"
              disabled={!gate.ready || gate.readOnly || busy}
              onClick={() => {
                triggerHaptic('confirm');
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
      voiceMutedSink={onVoiceMutedSink}
      voiceStartingSink={onVoiceStartingSink}
      voiceControlsSink={onVoiceControlsSink}
      onHoldHaptic={onHoldHaptic}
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
