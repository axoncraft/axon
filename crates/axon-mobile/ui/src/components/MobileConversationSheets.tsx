import React from 'react';
import { goalSessionSelection } from '@axon/ui-core/sessionOpening';
import type { SessionSelection } from '@axon/ui-core/conversation/useConversation';
import type { JobRow, SubagentRow, TurnState } from '@axon/ui-core/conversation/transcript';
import type { GoalCardView } from '@axon/ui-core/goalTypes';
import type { WorkspaceItem } from '@axon/ui-core/types';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileAttachSheet } from './MobileAttachSheet';
import { MobileFilePreviewSheet } from './MobileFilePreviewSheet';
import { MobileGoalsSheet } from './MobileGoalsSheet';
import { MobileJobsSheet } from './MobileJobsSheet';
import { MobileSubagentsSheet } from './MobileSubagentsSheet';

export interface MobileConversationSheetsProps {
  cameraInputRef: React.RefObject<HTMLInputElement | null>;
  fileInputRef: React.RefObject<HTMLInputElement | null>;
  docInputRef: React.RefObject<HTMLInputElement | null>;
  onFilesSelected: (event: React.ChangeEvent<HTMLInputElement>) => void;
  attachSheetOpen: boolean;
  onCloseAttachSheet: () => void;
  onStartVoice: () => void;
  previewAddress: string | null;
  onSelectPreviewAddress: (nextAddress: string) => void;
  onClosePreview: () => void;
  workspace: WorkspaceItem | null;
  selection: SessionSelection | null;
  turns: readonly TurnState[];
  goalsOpen: boolean;
  sessionGoals: GoalCardView[];
  onCloseGoals: () => void;
  subagentsOpen: boolean;
  subagents: SubagentRow[];
  onCloseSubagents: () => void;
  onOpenSubagentSession: (item: SubagentRow) => void;
  jobsOpen: boolean;
  jobs: JobRow[];
  onCloseJobs: () => void;
  onSelectSession: (selection: SessionSelection) => void;
  placement?: InspectorPlacement;
}

/** 集中挂载会话视图的文件选择器和底部弹出表单（附件、预览、目标、子代理、后台任务）。 */
export const MobileConversationSheets: React.FC<MobileConversationSheetsProps> = ({
  cameraInputRef,
  fileInputRef,
  docInputRef,
  onFilesSelected,
  attachSheetOpen,
  onCloseAttachSheet,
  onStartVoice,
  previewAddress,
  onSelectPreviewAddress,
  onClosePreview,
  workspace,
  selection,
  turns,
  goalsOpen,
  sessionGoals,
  onCloseGoals,
  subagentsOpen,
  subagents,
  onCloseSubagents,
  onOpenSubagentSession,
  jobsOpen,
  jobs,
  onCloseJobs,
  onSelectSession,
  placement = 'sheet',
}) => {
  const workspaceRoot = selection?.workspacePath ?? workspace?.path ?? null;

  return (
    <>
      <input
        ref={cameraInputRef}
        type="file"
        accept="image/*"
        capture="environment"
        className="hidden"
        onChange={onFilesSelected}
      />
      <input
        ref={fileInputRef}
        type="file"
        accept="image/*"
        multiple
        className="hidden"
        onChange={onFilesSelected}
      />
      <input ref={docInputRef} type="file" className="hidden" onChange={onFilesSelected} />

      <MobileAttachSheet
        open={attachSheetOpen}
        onClose={onCloseAttachSheet}
        onCamera={() => cameraInputRef.current?.click()}
        onAlbum={() => fileInputRef.current?.click()}
        onFile={() => docInputRef.current?.click()}
        onStartVoice={onStartVoice}
      />

      <MobileFilePreviewSheet
        address={previewAddress}
        placement={placement}
        workspaceRoot={workspaceRoot}
        turns={turns}
        onSelectAddress={onSelectPreviewAddress}
        onClose={onClosePreview}
      />

      <MobileGoalsSheet
        open={goalsOpen}
        placement={placement}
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
        placement={placement}
        sessionId={selection?.sessionId ?? null}
        subagents={subagents}
        onClose={onCloseSubagents}
        onOpenSubagent={(item) => {
          onCloseSubagents();
          if (item.sessionId === null) return;
          const matched = subagents.find(
            (row) => row.sessionId === item.sessionId || row.agentId === item.agentId,
          );
          if (matched !== undefined) {
            onOpenSubagentSession(matched);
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
        placement={placement}
        jobs={jobs}
        sessionId={selection?.sessionId ?? null}
        onClose={onCloseJobs}
      />
    </>
  );
};
