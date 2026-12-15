import React, { useEffect, useRef, useState } from 'react';
import {
  AlertCircleIcon,
  ArrowUpIcon,
  CloseIcon,
  FileIcon,
  OpenInAppIcon,
  PlusIcon,
} from '@axon/ui-core/icons';
import { LivingPortrait, type LivingPortraitMood } from '@axon/ui-core/components/persona/LivingPortrait';
import type { PersonaVisualBundle } from '@axon/ui-core/personaAssets';
import type { ComposerVoice } from '@axon/ui-core/components/conversation/useComposerVoice';
import type { IslandRuntimeSyncState } from '@axon/ui-core/ipcPreferences';
import type { WakeListenerStatus } from '@axon/ui-core/speech/wakeWord';
import type { IslandEdge } from '@axon/ui-core/types';
import { Button, IconButton, SegmentedControl, type SegmentedOption } from '@axon/ui-core/components/ui/controls';
import { Banner, StateDot } from '@axon/ui-core/components/ui/surfaces';
import { IslandCallStage } from './IslandCallStage';

/*
 * 独立灵动岛展开态面板（固定 356px 宽，按停靠方向向屏内展开）。
 *
 * - 顶栏支持原生鼠标拖拽移动与双击居中复位（受 draggable 开关控制）；
 * - 切入对话视图时自动聚焦输入框，支持中文 IME 组合防误发与发送失败保留草稿；
 * - 待确认提问展示倒计时/挂起态，支持单选直答、自由文本直答以及多题/多选一键转入主窗口；
 * - 向宿主汇报真实渲染高度，杜绝内容裁切与多余点击区。
 */

export type IslandDrawerTab = 'chat' | 'call';

const TAB_OPTIONS: readonly SegmentedOption<IslandDrawerTab>[] = [
  { value: 'chat', label: '对话' },
  { value: 'call', label: '通话' },
];

const HEADER_DRAG_THRESHOLD_PX = 5;
const TEXTAREA_MAX_HEIGHT_PX = 88;
const FOCUS_RING = 'focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus';

export interface StagedIslandFile {
  name: string;
  path: string;
}

export interface IslandRecentNotice {
  seq?: number;
  status: string;
  title: string;
  body?: string;
  sessionId: string;
  action?: string | null;
  settingsSection?: string | null;
}

export interface IslandAnswerPayload {
  selected: string[];
  custom: string | null;
}

export interface IslandDrawerProps {
  visuals: PersonaVisualBundle;
  name: string;
  edge: IslandEdge;
  mood: LivingPortraitMood;
  tab: IslandDrawerTab;
  active: boolean;
  draggable: boolean;
  dragActive: boolean;
  onTabChange: (tab: IslandDrawerTab) => void;
  syncState: IslandRuntimeSyncState;
  recentNotice: IslandRecentNotice | null;
  voice: ComposerVoice;
  wakeStatus: WakeListenerStatus;
  lastWakeWord: string | null;
  stagedFiles: readonly StagedIslandFile[];
  submitting: boolean;
  answering: boolean;
  feedback: string | null;
  error: string | null;
  drawerRef: React.RefObject<HTMLDivElement | null>;
  onDraftPresenceChange: (hasDraft: boolean) => void;
  onPickFiles: () => void;
  onPasteFiles: (files: FileList) => void;
  onRemoveFile: (path: string) => void;
  onSubmitPrompt: (text: string) => Promise<boolean>;
  onAnswerQuestion: (answer: IslandAnswerPayload) => Promise<void>;
  onOpenNoticeSession: (sessionId: string) => void;
  onOpenNoticeSettings?: (section: string) => void;
  onDismissNotice: () => void;
  onInterruptTurn?: () => void;
  interrupting?: boolean;
  onBeginDrag: () => void;
  onResetPosition: () => void;
  onOpenMain: () => void;
  onCollapse: () => void;
}

function isImeEnter(event: React.KeyboardEvent<HTMLElement>): boolean {
  return event.nativeEvent.isComposing || event.keyCode === 229;
}

/** 仅在存在截止时刻时按秒刷新剩余秒数，无截止时刻零定时器。 */
function useQuestionCountdown(deadlineAtMs: number | null | undefined, status: string | undefined): number | null {
  const [remaining, setRemaining] = useState<number | null>(() => {
    if (status === 'suspended' || typeof deadlineAtMs !== 'number') return null;
    return Math.max(0, Math.ceil((deadlineAtMs - Date.now()) / 1_000));
  });

  useEffect(() => {
    if (status === 'suspended' || typeof deadlineAtMs !== 'number') {
      setRemaining(null);
      return;
    }
    const update = (): void => {
      setRemaining(Math.max(0, Math.ceil((deadlineAtMs - Date.now()) / 1_000)));
    };
    update();
    const timer = window.setInterval(update, 1_000);
    return () => window.clearInterval(timer);
  }, [deadlineAtMs, status]);

  return remaining;
}

/** 仅在轮次运行中按秒刷新等宽耗时读数，静息态零定时器。 */
function useWorkingElapsedLabel(working: boolean, startedAtMs: number | null | undefined): string | null {
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  useEffect(() => {
    if (!working) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [working, startedAtMs]);

  if (!working || typeof startedAtMs !== 'number' || startedAtMs <= 0) return null;
  const secs = Math.max(0, Math.floor((nowMs - startedAtMs) / 1_000));
  const mins = Math.floor(secs / 60);
  const rem = secs % 60;
  return `${mins}:${rem < 10 ? `0${rem}` : rem}`;
}

export const IslandDrawer: React.FC<IslandDrawerProps> = ({
  visuals,
  name,
  edge,
  mood,
  tab,
  active,
  draggable,
  dragActive,
  onTabChange,
  syncState,
  recentNotice,
  voice,
  wakeStatus,
  lastWakeWord,
  stagedFiles,
  submitting,
  answering,
  feedback,
  error,
  drawerRef,
  onDraftPresenceChange,
  onPickFiles,
  onPasteFiles,
  onRemoveFile,
  onSubmitPrompt,
  onAnswerQuestion,
  onOpenNoticeSession,
  onOpenNoticeSettings,
  onDismissNotice,
  onInterruptTurn,
  interrupting = false,
  onBeginDrag,
  onResetPosition,
  onOpenMain,
  onCollapse,
}) => {
  const [draft, setDraft] = useState('');
  const [customAnswer, setCustomAnswer] = useState('');
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const composingRef = useRef(false);
  const pending = syncState.pendingQuestion;
  const countdownSec = useQuestionCountdown(pending?.deadlineAtMs, pending?.status);
  const elapsedLabel = useWorkingElapsedLabel(syncState.working, syncState.workingStartedAtMs);
  const wakeListening = wakeStatus.state === 'listening';

  const syncTextareaHeight = (): void => {
    const el = textareaRef.current;
    if (el === null || composingRef.current) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(TEXTAREA_MAX_HEIGHT_PX, Math.max(40, el.scrollHeight))}px`;
  };

  useEffect(() => {
    setCustomAnswer('');
  }, [pending?.callId, pending?.questionId]);

  useEffect(() => {
    onDraftPresenceChange(
      draft.trim().length > 0 || customAnswer.trim().length > 0 || stagedFiles.length > 0,
    );
  }, [customAnswer, draft, onDraftPresenceChange, stagedFiles.length]);

  useEffect(() => {
    if (tab !== 'chat') return;
    syncTextareaHeight();
  }, [draft, tab]);

  useEffect(() => {
    if (tab !== 'chat') return;
    const id = window.setTimeout(() => {
      textareaRef.current?.focus();
    }, 30);
    return () => window.clearTimeout(id);
  }, [tab]);

  const handleHeaderMouseDown = (event: React.MouseEvent<HTMLDivElement>): void => {
    if (!draggable || event.button !== 0) return;
    if ((event.target as HTMLElement | null)?.closest('button, [role="group"]') !== null) return;
    const origin = { x: event.clientX, y: event.clientY };
    const handleMove = (moveEvent: MouseEvent): void => {
      if (Math.hypot(moveEvent.clientX - origin.x, moveEvent.clientY - origin.y) >= HEADER_DRAG_THRESHOLD_PX) {
        cleanup();
        onBeginDrag();
      }
    };
    const cleanup = (): void => {
      window.removeEventListener('mousemove', handleMove);
      window.removeEventListener('mouseup', cleanup);
    };
    window.addEventListener('mousemove', handleMove);
    window.addEventListener('mouseup', cleanup);
  };

  const sendDraft = async (): Promise<void> => {
    if (submitting || !syncState.gatewayAvailable) return;
    const trimmed = draft.trim();
    if (trimmed.length === 0 && stagedFiles.length === 0) return;
    const ok = await onSubmitPrompt(trimmed);
    if (ok) setDraft('');
  };

  const sendCustomAnswer = async (): Promise<void> => {
    const trimmed = customAnswer.trim();
    if (trimmed.length === 0 || answering) return;
    await onAnswerQuestion({ selected: [], custom: trimmed });
    setCustomAnswer('');
  };

  const needsFullQuestionView =
    pending !== null && ((pending.questionCount ?? 1) > 1 || pending.multiple === true);

  return (
    <div
      ref={drawerRef}
      data-edge={edge}
      className={`island-panel-in w-[356px] rounded-lg bg-island-panel hairline shadow-island overflow-clip select-none flex flex-col ${
        dragActive ? 'border-focus' : 'border-island-border'
      }`}
    >
      {/* 顶栏（40px 全站统一高度，空白处支持原生拖拽与双击居中） */}
      <div
        onMouseDown={handleHeaderMouseDown}
        onDoubleClick={(event) => {
          if ((event.target as HTMLElement | null)?.closest('button, [role="group"]') !== null) return;
          if (draggable) onResetPosition();
        }}
        className="h-10 px-3 flex items-center justify-between gap-2 hairline-b border-border-hairline"
      >
        <div className="flex min-w-0 items-center gap-2">
          <LivingPortrait
            visuals={visuals}
            name={name}
            size="xs"
            mood={mood}
            showStatusDot
            wakeListening={wakeListening}
            audioReactive={voice.phase === 'listening' || voice.phase === 'speaking'}
            active={active}
          />
          <span className="truncate text-row font-medium text-text-primary">{name}</span>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          <SegmentedControl<IslandDrawerTab>
            label="灵动岛视图"
            options={TAB_OPTIONS}
            value={tab}
            onChange={onTabChange}
          />
          <IconButton label="打开主窗口" onClick={onOpenMain}>
            <OpenInAppIcon size={13} />
          </IconButton>
          <IconButton label="收起灵动岛（Esc）" onClick={onCollapse}>
            <CloseIcon size={13} />
          </IconButton>
        </div>
      </div>

      {/* 待确认问题就地应答卡 */}
      {pending !== null && (
        <div className="px-3.5 py-2.5 bg-surface-sunken/70 hairline-b border-border-hairline space-y-2">
          <div className="flex items-center justify-between gap-2">
            <div className="flex min-w-0 items-center gap-1.5 text-micro font-medium text-gold-ink">
              <span aria-hidden="true" className="w-1.5 h-1.5 rounded-full bg-gold shrink-0" />
              <span className="truncate">{pending.header || '需要确认'}</span>
            </div>
            {pending.status === 'suspended' ? (
              <span className="shrink-0 text-micro text-gold-ink">已挂起</span>
            ) : countdownSec !== null ? (
              <span
                className={`shrink-0 text-micro tabular-nums font-medium ${
                  countdownSec <= 10
                    ? 'text-danger'
                    : countdownSec <= 30
                      ? 'text-gold-ink'
                      : 'text-text-tertiary'
                }`}
              >
                {countdownSec}s
              </span>
            ) : null}
          </div>

          <p data-allow-native-menu className="text-row text-text-primary leading-snug select-text">
            {pending.question}
          </p>

          {needsFullQuestionView ? (
            <div className="flex items-center justify-between gap-2">
              <span className="text-micro text-text-secondary">
                {(pending.questionCount ?? 1) > 1
                  ? `共 ${pending.questionCount} 项待确认`
                  : '该问题支持多选'}
              </span>
              <Button
                variant="outline"
                size="sm"
                onClick={() => onOpenNoticeSession(pending.sessionId)}
              >
                在主窗口作答
              </Button>
            </div>
          ) : pending.options.length > 0 ? (
            <div className="flex flex-wrap gap-1.5">
              {pending.options.slice(0, 4).map((option) => (
                <Button
                  key={option.label}
                  variant="outline"
                  size="sm"
                  disabled={answering}
                  onClick={() => void onAnswerQuestion({ selected: [option.label], custom: null })}
                >
                  {option.label}
                </Button>
              ))}
              {pending.options.length > 4 && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => onOpenNoticeSession(pending.sessionId)}
                >
                  更多选项
                </Button>
              )}
            </div>
          ) : (
            <div className="flex items-center gap-1.5">
              <input
                type="text"
                data-allow-native-menu
                value={customAnswer}
                disabled={answering}
                placeholder="输入回答内容…"
                onChange={(event) => setCustomAnswer(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' && !isImeEnter(event)) {
                    event.preventDefault();
                    void sendCustomAnswer();
                  }
                }}
                className="flex-1 min-w-0 h-7 px-2 rounded-sm bg-surface hairline border-border-input focus:border-focus outline-none text-meta text-text-primary placeholder:text-text-placeholder select-text"
              />
              <Button
                variant="primary"
                size="sm"
                disabled={answering || customAnswer.trim().length === 0}
                onClick={() => void sendCustomAnswer()}
              >
                确认
              </Button>
            </div>
          )}
        </div>
      )}

      {tab === 'call' ? (
        <IslandCallStage
          visuals={visuals}
          name={name}
          voice={voice}
          wakeStatus={wakeStatus}
          lastWakeWord={lastWakeWord}
          active={active}
        />
      ) : (
        <div className="p-3.5 space-y-2.5">
          {/* 当前工作区与实时进展摘要（运行态呈现真实阶段、实时节选、等宽耗时与原位停止键） */}
          <div className="rounded-sm bg-surface-sunken hairline border-border-hairline px-3 py-2 space-y-1">
            <div className="flex items-center justify-between gap-2">
              <div className="flex min-w-0 items-center gap-2">
                {syncState.working ? (
                  <StateDot state="ongoing" tone="accent" />
                ) : (
                  <span
                    aria-hidden="true"
                    className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                      syncState.gatewayAvailable ? 'bg-ok' : 'bg-danger'
                    }`}
                  />
                )}
                <span className="truncate text-row font-medium text-text-primary">
                  {syncState.working
                    ? syncState.workingText || '正在处理…'
                    : !syncState.gatewayAvailable
                      ? '后台服务未连接'
                      : syncState.sessionTitle || syncState.workspaceName || '随时待命'}
                </span>
                {syncState.working && syncState.planProgress && (
                  <span className="shrink-0 rounded bg-surface px-1.5 py-0.5 text-micro tabular-nums text-text-secondary hairline border-border-hairline leading-none">
                    计划 {syncState.planProgress}
                  </span>
                )}
              </div>

              {syncState.working && (
                <div className="flex shrink-0 items-center gap-1.5">
                  {elapsedLabel !== null && (
                    <span className="text-micro tabular-nums text-text-tertiary">
                      {elapsedLabel}
                    </span>
                  )}
                  {syncState.canInterrupt && onInterruptTurn && (
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={interrupting}
                      onClick={onInterruptTurn}
                    >
                      {interrupting ? '停止中' : '停止'}
                    </Button>
                  )}
                </div>
              )}
            </div>

            {syncState.working && syncState.workingDetail ? (
              <p className="line-clamp-2 text-meta text-text-secondary leading-[17px] pl-5 break-words">
                {syncState.workingDetail}
              </p>
            ) : !syncState.working && recentNotice === null && syncState.lastReplyPreview ? (
              <p className="truncate text-micro text-text-secondary leading-4 pl-3.5">
                {syncState.lastReplyPreview}
              </p>
            ) : null}
          </div>

          {/* 刚结束的轮次回执或接管的系统消息（支持一键在主窗口查看） */}
          {recentNotice !== null && !syncState.working && (
            <div
              key={recentNotice.seq ?? `${recentNotice.sessionId}:${recentNotice.title}`}
              data-edge={edge}
              className="island-notice-in rounded-sm bg-surface hairline border-border px-2.5 py-1.5 flex items-center justify-between gap-2"
            >
              <div className="min-w-0 flex-1 space-y-0.5">
                <div className="flex min-w-0 items-center gap-1.5">
                  <span
                    aria-hidden="true"
                    className={`w-1.5 h-1.5 rounded-full shrink-0 ${
                      recentNotice.status === 'failed'
                        ? 'bg-danger'
                        : recentNotice.status === 'interrupted'
                          ? 'bg-gold'
                          : 'bg-ok'
                    }`}
                  />
                  <span className="truncate text-meta font-medium text-text-primary">
                    {recentNotice.body
                      ? recentNotice.title
                      : `${
                          recentNotice.status === 'failed'
                            ? '执行失败：'
                            : recentNotice.status === 'interrupted'
                              ? '已中断：'
                              : '已完成：'
                        }${recentNotice.title}`}
                  </span>
                </div>
                {recentNotice.body && (
                  <p className="truncate text-micro text-text-secondary pl-3">
                    {recentNotice.body}
                  </p>
                )}
              </div>
              <div className="flex shrink-0 items-center gap-1">
                {recentNotice.sessionId.length > 0 ? (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => onOpenNoticeSession(recentNotice.sessionId)}
                  >
                    查看
                  </Button>
                ) : recentNotice.action === 'open_settings' && onOpenNoticeSettings ? (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => onOpenNoticeSettings(recentNotice.settingsSection ?? 'about')}
                  >
                    前往
                  </Button>
                ) : null}
                <IconButton label="关闭提示" onClick={onDismissNotice}>
                  <CloseIcon size={11} />
                </IconButton>
              </div>
            </div>
          )}

          {error !== null && (
            <Banner tone="danger" icon={<AlertCircleIcon size={13} />} title={error} />
          )}

          {feedback !== null && error === null && (
            <div className="text-meta text-text-secondary px-0.5">{feedback}</div>
          )}

          {/* 拖入的文件附件条 */}
          {stagedFiles.length > 0 && (
            <div className="flex flex-wrap gap-1.5">
              {stagedFiles.map((file) => (
                <span
                  key={file.path}
                  className="inline-flex max-w-full items-center gap-1 rounded-sm bg-surface hairline border-border-input px-2 py-0.5 text-micro text-text-primary"
                >
                  <FileIcon size={11} className="shrink-0 text-text-tertiary" />
                  <span className="truncate max-w-[140px]">{file.name}</span>
                  <button
                    type="button"
                    aria-label={`移除 ${file.name}`}
                    onClick={() => onRemoveFile(file.path)}
                    className={`rounded text-text-tertiary hover:text-text-primary ${FOCUS_RING}`}
                  >
                    <CloseIcon size={11} />
                  </button>
                </span>
              ))}
            </div>
          )}

          {/* 快捷输入框（支持文件拖放、原生选文件与剪贴板图片粘贴） */}
          <div className="rounded-md bg-surface hairline border-border-input focus-within:border-focus px-2 py-1.5 flex items-end gap-1.5">
            <IconButton
              label="添加文件附件"
              disabled={submitting || !syncState.gatewayAvailable}
              onClick={onPickFiles}
              className="shrink-0"
            >
              <PlusIcon size={14} />
            </IconButton>
            <textarea
              ref={textareaRef}
              rows={2}
              data-allow-native-menu
              value={draft}
              disabled={submitting || !syncState.gatewayAvailable}
              placeholder={dragActive ? '松开以添加文件附件…' : '说点什么，或拖入/粘贴文件…'}
              onCompositionStart={() => {
                composingRef.current = true;
              }}
              onCompositionEnd={() => {
                composingRef.current = false;
                syncTextareaHeight();
              }}
              onChange={(event) => setDraft(event.target.value)}
              onPaste={(event) => {
                if (event.clipboardData.files.length > 0) {
                  event.preventDefault();
                  onPasteFiles(event.clipboardData.files);
                }
              }}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.shiftKey && !isImeEnter(event)) {
                  event.preventDefault();
                  void sendDraft();
                }
              }}
              className="flex-1 min-w-0 max-h-[88px] resize-none bg-transparent border-none outline-none py-1 text-row text-text-primary placeholder:text-text-placeholder select-text leading-snug"
            />
            <button
              type="button"
              aria-label="发送"
              disabled={
                submitting ||
                !syncState.gatewayAvailable ||
                (draft.trim().length === 0 && stagedFiles.length === 0)
              }
              onClick={() => void sendDraft()}
              className={`btn-tactile w-7 h-7 rounded-sm shrink-0 bg-primary text-white flex items-center justify-center hover:bg-primary-hover disabled:opacity-40 disabled:cursor-not-allowed ${FOCUS_RING}`}
            >
              <ArrowUpIcon size={14} />
            </button>
          </div>
        </div>
      )}
    </div>
  );
};
