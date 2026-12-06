import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  targetOfSession,
  useConversation,
} from '@axon/ui-core/conversation/useConversation';
import { useConversationObservations } from '@axon/ui-core/conversation/useConversationObservations';
import { reflectionNoticeText } from '@axon/ui-core/conversation/reflectionNotice';
import { lastRunningTurnIndex, workingLineOf, type AttachmentRef } from '@axon/ui-core/conversation/transcript';
import { coverFace, showsHero, type StageFrame } from '@axon/ui-core/conversation/stage';
import { useConversationMcp } from '@axon/ui-core/conversation/useConversationMcp';
import { effectiveSessionModelHint, resolveConfig, resolveEffectiveModel, type ResolvedConfig } from '@axon/ui-core/conversation/viewConfig';
import {
  CAPABILITY_PENDING_PLACEHOLDER,
  goalSessionSelection,
  READ_ONLY_PLACEHOLDER,
  UNREGISTERED_SESSION_PLACEHOLDER,
  sessionWriteGate,
  voiceCapabilityPending,
} from '@axon/ui-core/sessionOpening';
import * as ipc from '@axon/ui-core/ipc';
import type { CronJob } from '@axon/ui-core/types';
import { ConversationActionsProvider, UnfoldingProvider } from '@axon/ui-core/components/conversation/actions';
import { ConversationCover } from '@axon/ui-core/components/conversation/ConversationCover';
import { ConversationStream } from '@axon/ui-core/components/conversation/ConversationStream';
import { InputDock } from '@axon/ui-core/components/conversation/InputDock';
import { PlanDock } from '@axon/ui-core/components/conversation/PlanDock';
import { NotificationDock } from '@axon/ui-core/components/conversation/NotificationDock';
import { sessionReferenceIndex } from '@axon/ui-core/components/conversation/referenceAnchors';
import { useComposerPick } from '@axon/ui-core/components/conversation/useComposerPick';
import { commitCallLine, setCallDraft } from './callStream';
import { useVoiceCallBridge } from './useVoiceCallBridge';
import { useConversationActionsValue } from '@axon/ui-core/components/conversation/useConversationActionsValue';
import { useExplicitTurnSettings } from '@axon/ui-core/components/conversation/useExplicitTurnSettings';
import { useOpeningStage } from '@axon/ui-core/components/conversation/useOpeningStage';
import { useReflectionNotice } from '@axon/ui-core/components/conversation/useReflectionNotice';
import { useRuntimeFactsReport } from '@axon/ui-core/components/conversation/useRuntimeFactsReport';
import { sessionGenerationMetrics } from '@axon/ui-core/conversation/sessionGeneration';
import { useSessionBootstrap } from '@axon/ui-core/components/conversation/useSessionBootstrap';
import { useSessionGoals } from '@axon/ui-core/components/conversation/useSessionGoals';
import { useSettledValue } from '@axon/ui-core/components/conversation/conversationViewUtils';
import { useExpiringNotice } from '@axon/ui-core/components/conversation/composerNotice';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Banner, Chip, Panel, Text } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon, CloseIcon } from '@axon/ui-core/icons';
import { MobileAttachSheet } from './MobileAttachSheet';
import { useScreenWakeLock } from './useScreenWakeLock';
import { fileToBase64, MAX_MOBILE_UPLOAD_BYTES } from './mobileUpload';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileFilePreviewSheet } from './MobileFilePreviewSheet';
import { MobileGoalsSheet } from './MobileGoalsSheet';
import { MobileMetricsBar } from './MobileMetricsBar';
import { MobileSubagentsSheet } from './MobileSubagentsSheet';
import { MobileJobsSheet } from './MobileJobsSheet';

const CRON_DESTINATION_PREFIX = 'cron-';
const NO_COMPOSER_MODELS: string[] = [];

import type { MobileConversationViewProps } from './mobileConversationViewTypes';
export type {
  MobileConversationMeta,
  MobileConversationViewProps,
} from './mobileConversationViewTypes';

export const MobileConversationView: React.FC<MobileConversationViewProps> = ({
  selection,
  workspace,
  connectionKey,
  configRevision,
  onSelectSession,
  onRuntimeFacts,
  goalsOpen,
  onCloseGoals,
  subagentsOpen,
  onCloseSubagents,
  jobsOpen,
  onCloseJobs,
  onMetaChange,
  incomingShareText = null,
  incomingShareAttachment = null,
  onClearIncomingShareText,
  onClearIncomingShareAttachment,
  voiceStartHook,
  voiceStopHook,
  reloadSessionHook,
  onStartCall,
}) => {
  const target = useMemo(() => (selection === null ? null : targetOfSession(selection)), [selection]);
  const snapshotSessionId = selection?.sessionId ?? null;
  const sessionFacts = useMemo(() => {
    if (snapshotSessionId === null) return null;
    const found = workspace?.sessions.find((item) => item.id === snapshotSessionId);
    return found === undefined
      ? null
      : { sessionId: found.id, interactionCount: found.interaction_count };
  }, [snapshotSessionId, workspace]);

  const conversation = useConversation(target, sessionFacts);
  const mcp = useConversationMcp(workspace?.path ?? null);
  const sessionKey = selection === null ? null : `${selection.workspaceId}:${selection.sessionId}`;

  const [config, setConfig] = useState<ResolvedConfig | null>(null);
  const [cronConfig, setCronConfig] = useState<CronJob | null>(null);
  const cronJobId = selection?.destination.startsWith(CRON_DESTINATION_PREFIX)
    ? selection.destination.slice(CRON_DESTINATION_PREFIX.length)
    : null;
  const fixedModel = (cronConfig?.jobId === cronJobId ? cronConfig?.model : null) ?? selection?.fixedModel;
  const fixedReasoningEffort =
    (cronConfig?.jobId === cronJobId ? cronConfig?.reasoningEffort : null) ?? selection?.fixedReasoningEffort;

  const heroSession =
    selection === null || (selection.pending === true && conversation.state.turns.length === 0);
  const composerPick = useComposerPick(config?.models ?? NO_COMPOSER_MODELS);
  const { explicitModel, explicitReasoningEffort, onModelChange, onReasoningEffortChange } =
    useExplicitTurnSettings(sessionKey, {
      inherited: heroSession ? composerPick.inherited : null,
      selectableModels: config?.models ?? null,
      onRememberModel: composerPick.rememberModel,
      onRememberReasoningEffort: composerPick.rememberReasoningEffort,
    });

  const effectiveModel = resolveEffectiveModel(
    config,
    fixedModel ?? null,
    explicitModel,
    effectiveSessionModelHint(conversation.working, conversation.sessionModel),
  );

  const { contextSnapshot, evidence } = useConversationObservations(
    selection?.sessionId ?? null,
    conversation.working,
    conversation.state.turns.length,
    effectiveModel.contextWindow,
    conversation.state.turns,
    (interactionId, verdict) => conversation.settleSilentTurn(interactionId, verdict),
    !conversation.loadingHistory,
  );

  const memoryReflection = reflectionNoticeText(conversation.sessionReflectionNotice);
  const gate = sessionWriteGate(selection, conversation.sessionFacts, conversation.sessionFactsLoaded);
  const [followToken, setFollowToken] = useState(0);
  const [questionReopenToken, setQuestionReopenToken] = useState(0);
  const [stagedAttachments, setStagedAttachments] = useState<AttachmentRef[]>([]);
  const [uploadNotice, setUploadNotice] = useState<string | null>(null);
  const [previewAddress, setPreviewAddress] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const cameraInputRef = useRef<HTMLInputElement | null>(null);
  const docInputRef = useRef<HTMLInputElement | null>(null);
  const [attachSheetOpen, setAttachSheetOpen] = useState(false);
  const { voiceStartToken, voiceStopToken, startVoice } = useVoiceCallBridge({
    turns: conversation.state.turns,
    voiceStartHook,
    voiceStopHook,
  });

  useExpiringNotice(uploadNotice, () => setUploadNotice(null));

  useEffect(() => {
    setStagedAttachments([]);
  }, [sessionKey]);

  useEffect(() => {
    if (incomingShareAttachment !== null) {
      setStagedAttachments((prev) =>
        prev.some((item) => item.path === incomingShareAttachment.path)
          ? prev
          : [...prev, incomingShareAttachment],
      );
      onClearIncomingShareAttachment?.();
    }
  }, [incomingShareAttachment, onClearIncomingShareAttachment]);

  useEffect(() => {
    let cancelled = false;
    void ipc
      .readConfig()
      .then((value) => {
        if (!cancelled) setConfig(resolveConfig(value, fixedModel));
      })
      .catch(() => {
        // 模型列表读取失败不阻断对话收发。
      });
    return () => {
      cancelled = true;
    };
  }, [connectionKey, configRevision, fixedModel]);

  useEffect(() => {
    let cancelled = false;
    setCronConfig(null);
    if (cronJobId !== null) {
      void ipc
        .cronGet(cronJobId)
        .then((job) => {
          if (!cancelled) setCronConfig(job);
        })
        .catch(() => {
          // 定时任务已删除时仍允许浏览历史。
        });
    }
    return () => {
      cancelled = true;
    };
  }, [cronJobId]);

  const { creating, createError, clearCreateError, submitFromHero, ensureVoiceSession } =
    useSessionBootstrap({ selection, workspace, conversation, onSelectSession });

  const runningTurnAt = lastRunningTurnIndex(conversation.state.turns);
  const runningTurn = runningTurnAt < 0 ? null : conversation.state.turns[runningTurnAt];
  const workingLine =
    selection !== null && (conversation.working || conversation.loadingHistory)
      ? workingLineOf(runningTurn, conversation.queued, conversation.loadingHistory, runningTurnAt + 1, false)
      : null;

  const { settling, slowOpening } = useOpeningStage(conversation.opening, sessionKey);
  const settledReflection = useSettledValue(memoryReflection, settling);
  const visibleReflection = useReflectionNotice(settledReflection, sessionKey);

  const conversationRef = useRef(conversation);
  conversationRef.current = conversation;
  /* 整页重开交给宿主：顶栏刷新键与「回到前台」共用，回调始终读最新控制器。 */
  useEffect(() => {
    reloadSessionHook?.(() => conversationRef.current.reloadSession());
  }, [reloadSessionHook]);
  const actions = useConversationActionsValue(
    {
      submit: (text, attachments, structuredInput) => {
        void conversationRef.current.submit(
          text,
          [...attachments],
          structuredInput,
          explicitModel,
          explicitReasoningEffort,
        );
      },
      unfoldTurn: (interactionId) => conversationRef.current.unfoldTurn(interactionId),
      collapseTurn: (interactionId) => conversationRef.current.collapseTurn(interactionId),
      openResource: (address) => {
        setPreviewAddress(address);
      },
      openQuestion: () => {
        setQuestionReopenToken((value) => value + 1);
        conversationRef.current.reconcileQuestions();
      },
      referenceIndex: () => sessionReferenceIndex(conversationRef.current.state.turns),
    },
    workspace?.path ?? null,
    selection?.sessionId ?? null,
  );

  const settledWorkingLine = useSettledValue(workingLine, settling);
  const dockWorking = evidence.showRunning
    ? conversation.loadingHistory
      ? workingLine
      : settledWorkingLine
    : null;
  const dockPlan = useSettledValue(conversation.state.plan, settling);
  const dockError = conversation.submitError ?? createError;
  useExpiringNotice(conversation.submitError, conversation.clearSubmitError);
  useExpiringNotice(createError, clearCreateError);

  const { openSubagentSession } = useRuntimeFactsReport({
    conversation,
    selection,
    onSelectSession,
    onRuntimeFacts,
  });

  const shown = useSettledValue<StageFrame>({ key: sessionKey, turns: conversation.state.turns }, settling);
  const heroVisible = showsHero({
    noSelection: selection === null,
    pending: selection?.pending === true,
    turns: conversation.state.turns.length,
    opening: conversation.opening,
    loadingHistory: conversation.loadingHistory,
    ready: conversation.sessionReadyId !== null,
  });
  const cover = coverFace(settling, slowOpening, heroVisible);
  const [coverContent, setCoverContent] = useState<'hero' | 'skeleton'>('hero');
  if (cover !== 'none' && cover !== coverContent) setCoverContent(cover);

  const handleFilesSelected = useCallback(async (event: React.ChangeEvent<HTMLInputElement>) => {
    const picked = Array.from(event.target.files ?? []);
    event.target.value = '';
    if (picked.length === 0) return;

    const uploaded: AttachmentRef[] = [];
    for (const file of picked) {
      if (file.size > MAX_MOBILE_UPLOAD_BYTES) {
        setUploadNotice(`图片 ${file.name} 超过 10MB 限制`);
        continue;
      }
      try {
        const b64 = await fileToBase64(file);
        const staged = await ipc.attachmentStage(file.name, b64);
        uploaded.push(staged);
      } catch (caught: unknown) {
        setUploadNotice(caught instanceof Error ? caught.message : `暂存 ${file.name} 失败`);
      }
    }
    if (uploaded.length > 0) {
      setStagedAttachments((prev) => [...prev, ...uploaded]);
    }
  }, []);

  const handleSubmit = useCallback(
    (text: string, attachments: AttachmentRef[], structuredInput: string) => {
      triggerHaptic('confirm');
      const mergedAttachments = [...stagedAttachments, ...attachments];
      setStagedAttachments([]);
      setFollowToken((value) => value + 1);
      if (selection === null || selection.draft === true) {
        submitFromHero(
          text,
          mergedAttachments,
          structuredInput,
          explicitModel,
          explicitReasoningEffort,
        );
      } else {
        void conversation.submit(
          text,
          mergedAttachments,
          structuredInput,
          explicitModel,
          explicitReasoningEffort,
        );
      }
    },
    [
      stagedAttachments,
      selection,
      submitFromHero,
      explicitModel,
      explicitReasoningEffort,
      conversation,
    ],
  );

  const inSessionDetail = selection !== null && !heroVisible;
  useScreenWakeLock(inSessionDetail);
  const sessionGoals = useSessionGoals(inSessionDetail ? selection.sessionId : null);
  const subagentCount = conversation.state.subagents.length;
  const sessionGeneration = useMemo(
    () => sessionGenerationMetrics(conversation.state.turns),
    [conversation.state.turns],
  );
  const headerMetrics = useMemo(
    () => ({
      working: conversation.working,
      animationTick: conversation.state.turns.length,
      model: effectiveModel.label,
      reasoningEffort: fixedReasoningEffort ?? config?.reasoningEffort ?? null,
      inSession: inSessionDetail,
      contextSnapshot,
      sessionCumulative: conversation.sessionCumulative,
      firstTokenAvgMs: sessionGeneration.firstTokenAvgMs,
      generationTpsX10: sessionGeneration.generationTpsX10,
      plan: conversation.state.plan,
      lspActiveCount: conversation.state.lspActiveCount,
    }),
    [
      conversation.working,
      conversation.state.turns.length,
      conversation.sessionCumulative,
      conversation.state.plan,
      conversation.state.lspActiveCount,
      effectiveModel.label,
      fixedReasoningEffort,
      config?.reasoningEffort,
      inSessionDetail,
      contextSnapshot,
      sessionGeneration,
    ],
  );

  useEffect(() => {
    onMetaChange?.({
      modelLabel: effectiveModel.label || config?.models[0] || '',
      working: conversation.working,
      inSessionDetail,
      goalCount: sessionGoals.length,
      subagentCount,
      jobCount: conversation.jobs.length,
    });
  }, [
    onMetaChange,
    effectiveModel.label,
    config,
    conversation.working,
    inSessionDetail,
    sessionGoals.length,
    subagentCount,
    conversation.jobs.length,
  ]);

  const dismissKeyboardOnBlankTap = useCallback((event: React.MouseEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement | null;
    if (target?.closest('button, a, input, textarea, select, pre, code') !== null) {
      return;
    }
    const sel = window.getSelection();
    if (sel !== null && !sel.isCollapsed) {
      return;
    }
    const active = document.activeElement;
    if (active instanceof HTMLInputElement || active instanceof HTMLTextAreaElement) {
      active.blur();
    }
  }, []);

  return (
    <ConversationActionsProvider value={actions}>
      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-clip bg-canvas">
        <input
          ref={cameraInputRef}
          type="file"
          accept="image/*"
          capture="environment"
          className="hidden"
          onChange={(event) => void handleFilesSelected(event)}
        />
        <input
          ref={fileInputRef}
          type="file"
          accept="image/*"
          multiple
          className="hidden"
          onChange={(event) => void handleFilesSelected(event)}
        />
        <input
          ref={docInputRef}
          type="file"
          className="hidden"
          onChange={(event) => void handleFilesSelected(event)}
        />

        <MobileMetricsBar metrics={headerMetrics} />

        {uploadNotice !== null && (
          <div className="px-3 pt-2 shrink-0">
            <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={uploadNotice} />
          </div>
        )}

        <div className="relative flex-1 min-h-0 flex flex-col">
          <div className="relative flex-1 min-h-0 flex flex-col">
            <div
              data-conversation-stage="content"
              className="mobile-stage flex-1 min-h-0 flex flex-col"
              inert={cover !== 'none'}
              aria-hidden={cover !== 'none'}
              onClick={dismissKeyboardOnBlankTap}
            >
              <UnfoldingProvider value={conversation.unfoldingId}>
                <ConversationStream
                  mobile
                  sessionKey={shown.key}
                  turns={shown.turns}
                  followToken={followToken}
                  hasOlder={conversation.hasOlder}
                  loadingOlder={conversation.loadingOlder}
                  onLoadOlder={() => void conversation.loadOlder()}
                  prependToken={conversation.prependToken}
                  reflectionNotice={visibleReflection}
                  readOnly={gate.readOnly}
                />
              </UnfoldingProvider>
            </div>
            <ConversationCover cover={cover} content={coverContent} />
          </div>

          <div
            className="relative z-40 shrink-0 bg-canvas"
            style={{ paddingBottom: 'var(--keyboard-inset, 0px)' }}
          >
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
                      onClick={() =>
                        setStagedAttachments((prev) => prev.filter((x) => x.path !== item.path))
                      }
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
                        handleSubmit(text, [], '');
                      }}
                    >
                      直接发送
                    </Button>
                  </div>
                </Panel>
              </div>
            )}
            <PlanDock key={shown.key} plan={dockPlan} />
            <NotificationDock
              notifications={conversation.state.notifications}
              variant="mobile"
            />
            <InputDock
              workspaceRoot={workspace?.path ?? null}
              workspaceId={selection?.workspaceId ?? workspace?.id ?? null}
              replyDestination={selection?.draft === true ? '' : (selection?.destination ?? '')}
              sessionId={selection?.draft === true ? '' : (selection?.sessionId ?? '')}
              voiceTarget={{
                ensureSession: ensureVoiceSession,
                onTurn: (interactionId, utterance, targetSessionId) => {
                  commitCallLine('user', utterance);
                  setCallDraft('user', '');
                  setFollowToken((value) => value + 1);
                  void conversation.attachVoiceTurn(interactionId, utterance, targetSessionId);
                },
                capabilityPending: voiceCapabilityPending(
                  gate,
                  selection?.pending === true,
                  workspace !== null || selection !== null,
                ),
              }}
              voiceCaptionSink={(text) => setCallDraft('user', text)}
              mobile
              voiceStartToken={voiceStartToken}
              voiceStopToken={voiceStopToken}
              compact={false}
              onPickAttachment={() => setAttachSheetOpen(true)}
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
              busy={conversation.submitting || creating}
              hintVisible={false}
              model={effectiveModel.label || config?.models[0] || ''}
              models={config?.models ?? []}
              configLocked={
                selection?.channel === 'cron' ||
                cronJobId !== null ||
                (conversation.sessionFacts?.kind ?? 'primary') !== 'primary'
              }
              reasoningEffort={
                fixedReasoningEffort ?? explicitReasoningEffort ?? config?.reasoningEffort ?? null
              }
              onModelChange={onModelChange}
              onReasoningEffortChange={onReasoningEffortChange}
              onSubmit={handleSubmit}
              onRunCommand={mcp.run}
              error={dockError}
              working={
                dockWorking === null
                  ? null
                  : { ...dockWorking, interruptible: dockWorking.interruptible && gate.canInterrupt }
              }
              onInterrupt={() => void conversation.interrupt()}
              sessionKey={sessionKey}
              activeQuestion={gate.answerable ? conversation.activeQuestion : null}
              onAnswerQuestion={conversation.answerQuestion}
              reopenToken={questionReopenToken}
              questionError={conversation.questionError}
              onDismissQuestionError={conversation.dismissQuestionError}
            />
          </div>
        </div>
      </div>

      <MobileAttachSheet
        open={attachSheetOpen}
        onClose={() => setAttachSheetOpen(false)}
        onCamera={() => cameraInputRef.current?.click()}
        onAlbum={() => fileInputRef.current?.click()}
        onFile={() => docInputRef.current?.click()}
        onStartVoice={() => {
          onStartCall?.();
          startVoice();
        }}
      />

      <MobileFilePreviewSheet
        address={previewAddress}
        workspaceRoot={selection?.workspacePath ?? workspace?.path ?? null}
        turns={conversation.state.turns}
        onSelectAddress={(nextAddress) => setPreviewAddress(nextAddress)}
        onClose={() => setPreviewAddress(null)}
      />

      <MobileGoalsSheet
        open={goalsOpen}
        goals={sessionGoals}
        onClose={onCloseGoals}
        onOpenGoal={(goal) => {
          onCloseGoals();
          const goalSessionId = goal.latestExecution?.sessionId ?? null;
          if (goalSessionId === null || goalSessionId.length === 0) return;
          onSelectSession(
            goalSessionSelection(
              {
                workspaceId: goal.workspaceId ?? selection?.workspaceId ?? workspace?.id ?? '',
                workspacePath: goal.workspacePath ?? selection?.workspacePath ?? workspace?.path ?? '',
                sessionId: goalSessionId,
                title: goal.title,
              },
              selection,
            ),
          );
        }}
      />

      <MobileSubagentsSheet
        open={subagentsOpen}
        sessionId={selection?.sessionId ?? null}
        subagents={conversation.state.subagents}
        onClose={onCloseSubagents}
        onOpenSubagent={(item) => {
          onCloseSubagents();
          if (item.sessionId === null) return;
          const matched = conversation.state.subagents.find(
            (row) => row.sessionId === item.sessionId || row.agentId === item.agentId,
          );
          if (matched !== undefined) {
            openSubagentSession(matched);
            return;
          }
          onSelectSession({
            workspaceId: selection?.workspaceId ?? workspace?.id ?? '',
            workspacePath: selection?.workspacePath ?? workspace?.path ?? '',
            sessionId: item.sessionId,
            destination: '',
            title: item.title?.trim() || item.agentId || '子代理会话',
            channel: 'subagent',
            backTo: selection === null ? null : { ...selection, backTo: null },
          });
        }}
      />

      <MobileJobsSheet
        open={jobsOpen}
        jobs={conversation.jobs}
        sessionId={selection?.sessionId ?? null}
        onClose={onCloseJobs}
      />
    </ConversationActionsProvider>
  );
};
