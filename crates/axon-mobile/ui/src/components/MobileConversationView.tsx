import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  targetOfSession,
  useConversation,
} from '@axon/ui-core/conversation/useConversation';
import { useConversationObservations } from '@axon/ui-core/conversation/useConversationObservations';
import { reflectionNoticeText } from '@axon/ui-core/conversation/reflectionNotice';
import { lastRunningTurnIndex, workingLineOf, type AttachmentRef, type JobRow, type SubagentRow } from '@axon/ui-core/conversation/transcript';
import { activeGoalCount } from '@axon/ui-core/conversation/runtimeFacts';
import { coverFace, showsHero, type StageFrame } from '@axon/ui-core/conversation/stage';
import { deriveTurnProgress, publishTurnProgress } from '@axon/ui-core/conversation/turnProgress';
import { useConversationMcp } from '@axon/ui-core/conversation/useConversationMcp';
import { effectiveSessionModelHint, resolveEffectiveModel } from '@axon/ui-core/conversation/viewConfig';
import { sessionWriteGate } from '@axon/ui-core/sessionOpening';
import { ConversationActionsProvider, UnfoldingProvider } from '@axon/ui-core/components/conversation/actions';
import { ConversationCover } from '@axon/ui-core/components/conversation/ConversationCover';
import { ConversationStream } from '@axon/ui-core/components/conversation/ConversationStream';
import { sessionReferenceIndex } from '@axon/ui-core/components/conversation/referenceAnchors';
import { useComposerPick } from '@axon/ui-core/components/conversation/useComposerPick';
import type { VoicePhase } from '@axon/ui-core/speech/voiceProtocol';
import { commitCallLine, setCallDraft, setCallPhase } from './callStream';
import { setCallControls, setCallMuted, setCallStarting } from './callControlStore';
import { useVoiceCallBridge } from './useVoiceCallBridge';
import { useConversationActionsValue } from '@axon/ui-core/components/conversation/useConversationActionsValue';
import { useExplicitTurnSettings } from '@axon/ui-core/components/conversation/useExplicitTurnSettings';
import { useOpeningStage } from '@axon/ui-core/components/conversation/useOpeningStage';
import { useReflectionNotice } from '@axon/ui-core/components/conversation/useReflectionNotice';
import { useRuntimeFactsReport } from '@axon/ui-core/components/conversation/useRuntimeFactsReport';
import { useSessionBootstrap } from '@axon/ui-core/components/conversation/useSessionBootstrap';
import { useSubagentRoster } from '@axon/ui-core/components/conversation/useSubagentRoster';
import { useSettledValue } from '@axon/ui-core/components/conversation/conversationViewUtils';
import { useExpiringNotice } from '@axon/ui-core/components/conversation/composerNotice';
import { Banner } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon } from '@axon/ui-core/icons';
import { useScreenWakeLock } from './useScreenWakeLock';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileMetricsBar } from './MobileMetricsBar';
import { MobileConversationDock } from './MobileConversationDock';
import { MobileConversationSheets } from './MobileConversationSheets';
import { useMobileAttachments } from './useMobileAttachments';
import { useMobileConversationConfigs } from './useMobileConversationConfigs';
import {
  dismissKeyboardOnBlankTap,
  useMobileConversationMetrics,
} from './useMobileConversationMetrics';
import type { MobileConversationViewProps } from './mobileConversationViewTypes';

export type {
  MobileConversationMeta,
  MobileConversationViewProps,
} from './mobileConversationViewTypes';

const CRON_DESTINATION_PREFIX = 'cron-';
const NO_COMPOSER_MODELS: string[] = [];
const EMPTY_SUBAGENTS: SubagentRow[] = [];
const EMPTY_JOBS: JobRow[] = [];

/** 移动端对话舞台主体：协同对话控制器、运行指标与底部停靠区，并装配右侧/底部检视面板。 */
export const MobileConversationView: React.FC<MobileConversationViewProps> = ({
  selection,
  windowClass = 'compact',
  enterSubmits = false,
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
  incomingShareSource = 'share',
  incomingShareAttachment = null,
  onClearIncomingShareText,
  onClearIncomingShareAttachment,
  onClipboardShareText,
  heroPendingCount = 0,
  onOpenHeroPendingQuestion,
  textSubmitHook,
  stageVisible = true,
  voiceStartHook,
  voiceStopHook,
  reloadSessionHook,
  shortViewport = false,
  metricsOpenHook,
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

  const cronJobId = selection?.destination.startsWith(CRON_DESTINATION_PREFIX)
    ? selection.destination.slice(CRON_DESTINATION_PREFIX.length)
    : null;
  const { config, cronConfig, fixedModel } = useMobileConversationConfigs(
    connectionKey,
    configRevision,
    cronJobId,
    selection?.fixedModel,
  );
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
    selection?.draft === true ? null : (selection?.sessionId ?? null),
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
  const [previewAddress, setPreviewAddress] = useState<string | null>(null);
  const [runtimeReloadNonce, setRuntimeReloadNonce] = useState(0);

  useEffect(() => {
    if (goalsOpen || subagentsOpen || jobsOpen) {
      setPreviewAddress(null);
    }
  }, [goalsOpen, subagentsOpen, jobsOpen]);

  const attachmentsState = useMobileAttachments({
    sessionKey,
    incomingShareAttachment,
    onClearIncomingShareAttachment,
  });

  const { voiceStartToken, voiceStopToken, startVoice } = useVoiceCallBridge({
    turns: conversation.state.turns,
    voiceStartHook,
    voiceStopHook,
  });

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
    reloadSessionHook?.(() => {
      conversationRef.current.reloadSession();
      setRuntimeReloadNonce((value) => value + 1);
    });
    return () => reloadSessionHook?.(() => {});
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
        onCloseGoals();
        onCloseSubagents();
        onCloseJobs();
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

  const { consumeMergedAttachments } = attachmentsState;
  const handleVoiceCaptionSink = useCallback((text: string) => setCallDraft('user', text), []);
  const handleVoicePhaseSink = useCallback((phase: VoicePhase) => setCallPhase(phase), []);
  const handleSubmit = useCallback(
    (text: string, attachments: AttachmentRef[], structuredInput: string) => {
      triggerHaptic('confirm');
      const mergedAttachments = consumeMergedAttachments(attachments);
      setFollowToken((value) => value + 1);
      if (selection === null || selection.draft === true) {
        submitFromHero(text, mergedAttachments, structuredInput, explicitModel, explicitReasoningEffort);
      } else {
        void conversation.submit(text, mergedAttachments, structuredInput, explicitModel, explicitReasoningEffort);
      }
    },
    [consumeMergedAttachments, selection, submitFromHero, explicitModel, explicitReasoningEffort, conversation],
  );

  const handleSubmitRef = useRef(handleSubmit);
  handleSubmitRef.current = handleSubmit;
  const gateRef = useRef(gate);
  gateRef.current = gate;
  useEffect(() => {
    textSubmitHook?.((text) => {
      const trimmed = text.trim();
      if (trimmed.length === 0) return;
      if (!gateRef.current.ready || gateRef.current.readOnly) return;
      commitCallLine('user', trimmed);
      handleSubmitRef.current(trimmed, [], '');
    });
    return () => textSubmitHook?.(() => {});
  }, [textSubmitHook]);

  const progressSessionId = selection?.draft === true ? null : (selection?.sessionId ?? null);
  const progressThrottleRef = useRef<{
    lastPublishedAt: number;
    lastKey: string;
    timer: number | null;
  }>({ lastPublishedAt: 0, lastKey: '', timer: null });

  useEffect(() => {
    const state = progressThrottleRef.current;
    const key = `${progressSessionId ?? ''}:${conversation.working ? '1' : '0'}:${
      conversation.loadingHistory ? '1' : '0'
    }:${gate.canInterrupt ? '1' : '0'}`;
    const publishNow = (): void => {
      state.lastPublishedAt = Date.now();
      state.lastKey = key;
      publishTurnProgress(
        deriveTurnProgress({
          sessionId: progressSessionId,
          turns: conversationRef.current.state.turns,
          working: conversationRef.current.working,
          loadingHistory: conversationRef.current.loadingHistory,
          canInterrupt: gateRef.current.canInterrupt,
        }),
      );
    };

    if (state.timer !== null) {
      window.clearTimeout(state.timer);
      state.timer = null;
    }

    const phaseChanged = state.lastKey !== key;
    const elapsed = Date.now() - state.lastPublishedAt;
    if (phaseChanged || !conversation.working || elapsed >= 250) {
      publishNow();
      return undefined;
    }

    state.timer = window.setTimeout(() => {
      state.timer = null;
      publishNow();
    }, 250 - elapsed);
    return undefined;
  }, [
    progressSessionId,
    conversation.state.turns,
    conversation.working,
    conversation.loadingHistory,
    gate.canInterrupt,
  ]);

  useEffect(
    () => () => {
      const state = progressThrottleRef.current;
      if (state.timer !== null) {
        window.clearTimeout(state.timer);
        state.timer = null;
      }
      publishTurnProgress({
        sessionId: null,
        working: false,
        stage: null,
        detail: null,
        planProgress: null,
        startedAtMs: null,
        canInterrupt: false,
        lastReplyPreview: null,
      });
    },
    [],
  );

  const handleHeroQuickPrompt = useCallback(
    (prompt: string) => {
      if (creating || conversation.submitting) return;
      handleSubmit(prompt, [], '');
    },
    [creating, conversation.submitting, handleSubmit],
  );

  const handleHeroStartCall = useCallback(() => {
    onStartCall?.();
    startVoice();
  }, [onStartCall, startVoice]);

  const handleReopenCurrentQuestion = useCallback(() => {
    setQuestionReopenToken((value) => value + 1);
    conversationRef.current.reconcileQuestions();
  }, []);

  const inSessionDetail = selection !== null && !heroVisible;
  useScreenWakeLock(stageVisible && inSessionDetail);

  const activeSessionId = inSessionDetail && selection.draft !== true ? selection.sessionId : null;
  const sessionSubagents = settling ? EMPTY_SUBAGENTS : conversation.state.subagents;
  const sessionJobs = settling ? EMPTY_JOBS : conversation.jobs;
  const { openSubagentSession, sessionGoals, activeJobs } = useRuntimeFactsReport({
    conversation,
    selection,
    onSelectSession,
    onRuntimeFacts,
    settling,
    reloadNonce: runtimeReloadNonce,
  });
  const subagentRoster = useSubagentRoster({
    sessionId: activeSessionId,
    subagents: sessionSubagents,
    working: conversation.working,
    reloadNonce: runtimeReloadNonce,
  });
  const goalRunningCount = useMemo(() => activeGoalCount(sessionGoals), [sessionGoals]);

  const writable = gate.ready && !gate.readOnly && (workspace !== null || selection !== null);

  const { stageHostRef, inspectorPlacement, headerMetrics } =
    useMobileConversationMetrics({
      inSessionDetail,
      writable,
      working: conversation.working,
      turns: conversation.state.turns,
      modelLabel: effectiveModel.label,
      firstModel: config?.models[0] ?? '',
      reasoningEffort: fixedReasoningEffort ?? config?.reasoningEffort ?? null,
      contextSnapshot,
      sessionCumulative: conversation.sessionCumulative,
      lspActiveCount: conversation.state.lspActiveCount,
      plan: conversation.state.plan,
      goalCount: sessionGoals.length,
      goalRunningCount,
      subagentCount: subagentRoster.ordered.length,
      subagentRunningCount: subagentRoster.runningCount,
      jobCount: sessionJobs.length,
      jobRunningCount: activeJobs,
      onMetaChange,
    });

  return (
    <ConversationActionsProvider value={actions}>
      <div
        ref={stageHostRef}
        className="flex-1 min-w-0 min-h-0 flex flex-row overflow-clip bg-canvas"
      >
        <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-clip bg-canvas">
          <MobileMetricsBar
            metrics={headerMetrics}
            windowClass={windowClass}
            shortViewport={shortViewport}
            openSheetHook={metricsOpenHook}
          />

          {attachmentsState.uploadNotice !== null && (
            <div className="px-3 pt-2 shrink-0">
              <Banner
                tone="danger"
                icon={<AlertCircleIcon size={14} />}
                title={attachmentsState.uploadNotice}
              />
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
              <ConversationCover
                cover={stageVisible ? cover : 'none'}
                content={coverContent}
                hero={{
                  workspaceName: workspace?.name ?? null,
                  pendingQuestionCount:
                    conversation.activeQuestion !== null ? 1 : heroPendingCount,
                  onQuickPrompt: workspace !== null ? handleHeroQuickPrompt : undefined,
                  onStartVoiceCall: workspace !== null ? handleHeroStartCall : undefined,
                  onOpenPendingQuestion:
                    conversation.activeQuestion !== null
                      ? handleReopenCurrentQuestion
                      : onOpenHeroPendingQuestion,
                  busy: creating || conversation.submitting,
                }}
              />
            </div>

            <MobileConversationDock
              shownKey={shown.key}
              sessionKey={sessionKey}
              workspace={workspace}
              selection={selection}
              gate={gate}
              enterSubmits={enterSubmits}
              stagedAttachments={attachmentsState.stagedAttachments}
              onRemoveStagedAttachment={attachmentsState.removeStagedAttachment}
              incomingShareText={incomingShareText}
              incomingShareSource={incomingShareSource}
              onClearIncomingShareText={onClearIncomingShareText}
              dockPlan={dockPlan}
              notifications={conversation.state.notifications}
              voiceStartToken={voiceStartToken}
              voiceStopToken={voiceStopToken}
              busy={conversation.submitting || creating}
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
              activeQuestion={gate.answerable ? conversation.activeQuestion : null}
              onAnswerQuestion={conversation.answerQuestion}
              reopenToken={questionReopenToken}
              questionError={conversation.questionError}
              onDismissQuestionError={conversation.dismissQuestionError}
              onPickAttachment={() => attachmentsState.setAttachSheetOpen(true)}
              ensureVoiceSession={ensureVoiceSession}
              onVoiceTurn={(interactionId, utterance, targetSessionId) => {
                commitCallLine('user', utterance);
                setCallDraft('user', '');
                setFollowToken((value) => value + 1);
                void conversation.attachVoiceTurn(interactionId, utterance, targetSessionId);
              }}
              onVoiceCaptionSink={handleVoiceCaptionSink}
              onVoicePhaseSink={handleVoicePhaseSink}
              onVoiceMutedSink={setCallMuted}
              onVoiceStartingSink={setCallStarting}
              onVoiceControlsSink={setCallControls}
              onHoldHaptic={triggerHaptic}
            />
          </div>
        </div>

        <MobileConversationSheets
          placement={inspectorPlacement}
          cameraInputRef={attachmentsState.cameraInputRef}
          fileInputRef={attachmentsState.fileInputRef}
          docInputRef={attachmentsState.docInputRef}
          onFilesSelected={(event) => void attachmentsState.handleFilesSelected(event)}
          attachSheetOpen={attachmentsState.attachSheetOpen}
          onCloseAttachSheet={() => attachmentsState.setAttachSheetOpen(false)}
          onStartVoice={() => {
            onStartCall?.();
            startVoice();
          }}
          onClipboardText={onClipboardShareText}
          previewAddress={previewAddress}
          onSelectPreviewAddress={(nextAddress) => setPreviewAddress(nextAddress)}
          onClosePreview={() => setPreviewAddress(null)}
          workspace={workspace}
          selection={selection}
          turns={conversation.state.turns}
          goalsOpen={goalsOpen}
          sessionGoals={sessionGoals}
          onCloseGoals={onCloseGoals}
          subagentsOpen={subagentsOpen}
          subagents={subagentRoster.ordered}
          subagentStatusOf={subagentRoster.statusOf}
          subagentRoster={subagentRoster.roster}
          working={conversation.working}
          onReloadSubagents={subagentRoster.reload}
          onCloseSubagents={onCloseSubagents}
          onOpenSubagentSession={openSubagentSession}
          jobsOpen={jobsOpen}
          jobs={sessionJobs}
          onCloseJobs={onCloseJobs}
          onSelectSession={onSelectSession}
        />
      </div>
    </ConversationActionsProvider>
  );
};
