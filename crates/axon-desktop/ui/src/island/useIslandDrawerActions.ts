import { useCallback, useEffect, useRef, useState } from 'react';
import * as ipc from '@axon/ui-core/ipc';
import type { IslandRuntimeSyncState } from '@axon/ui-core/ipcPreferences';
import type { IslandAnswerPayload, StagedIslandFile } from './IslandDrawer';
import {
  MAX_ISLAND_ATTACHMENT_BYTES,
  formatIslandFileTooLarge,
  mergeStagedFiles,
  readFileAsBase64,
} from './islandModel';

/*
 * 独立灵动岛抽屉内的附件暂存、快捷提交与待确认提问应答协调 Hook。
 *
 * 从 CompanionIslandApp 拆出，确保应用根聚焦窗口生命周期、双窗事件与形态调度。
 */

interface ResolvedSubmitTarget {
  workspaceId: string;
  sessionId: string;
  replyDestination: string;
}

interface UseIslandDrawerActionsParams {
  pendingQuestion: IslandRuntimeSyncState['pendingQuestion'];
  ensureTargetSession: () => Promise<ResolvedSubmitTarget>;
  onRevealChatDrawer: () => void;
  onClearRecentNotice: () => void;
  onClearPendingQuestion: (callId: string) => void;
}

export interface IslandDrawerActions {
  stagedFiles: StagedIslandFile[];
  submitting: boolean;
  answering: boolean;
  feedback: string | null;
  error: string | null;
  pickingFilesRef: React.MutableRefObject<boolean>;
  removeFile: (path: string) => void;
  handleDropFiles: (files: FileList) => Promise<void>;
  handlePickFiles: () => Promise<void>;
  handleSubmitPrompt: (text: string) => Promise<boolean>;
  handleAnswerQuestion: (answer: IslandAnswerPayload) => Promise<void>;
}

export function useIslandDrawerActions({
  pendingQuestion,
  ensureTargetSession,
  onRevealChatDrawer,
  onClearRecentNotice,
  onClearPendingQuestion,
}: UseIslandDrawerActionsParams): IslandDrawerActions {
  const [stagedFiles, setStagedFiles] = useState<StagedIslandFile[]>([]);
  const [submitting, setSubmitting] = useState(false);
  const [answering, setAnswering] = useState(false);
  const [feedback, setFeedback] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const pickingFilesRef = useRef(false);

  /* 反馈提示自动淡出。 */
  useEffect(() => {
    if (feedback === null) return;
    const timer = window.setTimeout(() => setFeedback(null), 3_000);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  const removeFile = useCallback((path: string) => {
    setStagedFiles((prev) => prev.filter((item) => item.path !== path));
  }, []);

  const handleDropFiles = useCallback(
    async (files: FileList) => {
      setError(null);
      const items = Array.from(files).slice(0, 6);
      if (items.length === 0) return;
      onRevealChatDrawer();
      for (const file of items) {
        if (file.size > MAX_ISLAND_ATTACHMENT_BYTES) {
          setError(formatIslandFileTooLarge(file.name));
          continue;
        }
        try {
          const dataBase64 = await readFileAsBase64(file);
          const staged = await ipc.attachmentStage(file.name, dataBase64);
          setStagedFiles((prev) => mergeStagedFiles(prev, [{ name: staged.name, path: staged.path }]));
        } catch (failure: unknown) {
          setError(failure instanceof Error ? failure.message : '文件暂存失败');
        }
      }
    },
    [onRevealChatDrawer],
  );

  const handlePickFiles = useCallback(async () => {
    if (pickingFilesRef.current) return;
    pickingFilesRef.current = true;
    setError(null);
    try {
      const picked = await ipc.attachmentPick();
      if (picked.length > 0) {
        setStagedFiles((prev) => mergeStagedFiles(prev, picked));
      }
    } catch (failure: unknown) {
      setError(failure instanceof Error ? failure.message : '选择文件失败');
    } finally {
      window.setTimeout(() => {
        pickingFilesRef.current = false;
      }, 150);
    }
  }, []);

  const handleSubmitPrompt = useCallback(
    async (text: string): Promise<boolean> => {
      setSubmitting(true);
      setError(null);
      try {
        const target = await ensureTargetSession();
        const attachments = stagedFiles.map((item) => item.path);
        await ipc.conversationSubmit(
          target.workspaceId,
          target.sessionId,
          target.replyDestination,
          text,
          attachments,
        );
        setStagedFiles([]);
        onClearRecentNotice();
        setFeedback('已发送到当前会话');
        void ipc.islandNotifySessionChanged(target.sessionId).catch(() => undefined);
        return true;
      } catch (failure: unknown) {
        setError(failure instanceof Error ? failure.message : '发送失败');
        return false;
      } finally {
        setSubmitting(false);
      }
    },
    [ensureTargetSession, onClearRecentNotice, stagedFiles],
  );

  const handleAnswerQuestion = useCallback(
    async (answer: IslandAnswerPayload) => {
      if (pendingQuestion === null) return;
      setAnswering(true);
      setError(null);
      try {
        await ipc.conversationAnswerQuestion(pendingQuestion.sessionId, pendingQuestion.callId, [
          { id: pendingQuestion.questionId, selected: answer.selected, custom: answer.custom },
        ]);
        const summary = answer.selected[0] ?? answer.custom ?? '已提交';
        onClearPendingQuestion(pendingQuestion.callId);
        setFeedback(`已确认：${summary}`);
        void ipc.islandNotifySessionChanged(pendingQuestion.sessionId).catch(() => undefined);
      } catch (failure: unknown) {
        setError(failure instanceof Error ? failure.message : '提交确认失败');
      } finally {
        setAnswering(false);
      }
    },
    [onClearPendingQuestion, pendingQuestion],
  );

  return {
    stagedFiles,
    submitting,
    answering,
    feedback,
    error,
    pickingFilesRef,
    removeFile,
    handleDropFiles,
    handlePickFiles,
    handleSubmitPrompt,
    handleAnswerQuestion,
  };
}
