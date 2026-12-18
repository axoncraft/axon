import React from 'react';
import { FileIcon, FolderIcon } from '@axon/ui-core/icons';
import { EmptyState } from '@axon/ui-core/components/ui/surfaces';
import { FileTree } from '@axon/ui-core/components/conversation/fileTree';
import type { ChangedFile } from '@axon/ui-core/conversation/transcript';
import { ChangesReview } from './ChangesReview';
import { ChoiceBody } from './ChoiceBody';
import { DocumentPreview } from './DocumentPreview';
import { GuideBody } from './GuideBody';
import { TerminalBody } from './TerminalBody';
import { addressPath, parseChangesAddress, parseChoiceAddress } from './registry';
import type { RailTab } from './model';
import type { RailController } from './useRailLayout';

/* 右侧栏的 tab 正文与分栏拖拽把手；tab 条与胶囊在 RailTabStrip 里。 */

/** tab 正文：按类型选择实现。 */
export const RailTabBody: React.FC<{
  tab: RailTab;
  root: string | null;
  activePath: string | null;
  controller: RailController;
  onOpenFile: (path: string) => void;
  /** 取某一轮的改动文件；这一轮的改动不在当前投影里时返回 null。 */
  changesFor: (turnId: string) => ChangedFile[] | null;
}> = ({ tab, root, activePath, controller, onOpenFile, changesFor }) => {
  /*
   * 引导页与工作区无关：它列的是「能打开什么」，因此没有工作区时照常呈现，
   * 真正的空态落在各自的目标页里（文件页会说「先选择一个工作区」）。
   */
  if (tab.kind === 'guide') {
    return <GuideBody controller={controller} />;
  }
  /*
   * 改动对比不读工作区文件：它的正文来自这一轮的改动事实，因此没有工作区时也照常呈现，
   * 只是「用外部应用打开」这类动作没有可用的根目录而已。
   */
  if (tab.kind === 'changes') {
    const parsed = tab.address === null ? null : parseChangesAddress(tab.address);
    if (parsed === null) {
      return (
        <EmptyState
          className="flex-1"
          icon={<FileIcon size={20} />}
          title="没有可预览的内容"
          description="这个资源地址解析不出改动坐标。"
        />
      );
    }
    return (
      <ChangesReview
        root={root}
        files={changesFor(parsed.turnId)}
        index={tab.params.index ?? 0}
        onOpenFile={onOpenFile}
      />
    );
  }
  if (tab.kind === 'choice') {
    const choice = tab.address === null ? null : parseChoiceAddress(tab.address);
    if (choice === null) {
      return (
        <EmptyState
          className="flex-1"
          icon={<FileIcon size={20} />}
          title="没有可选的候选"
          description="这个资源地址解析不出候选文件。"
        />
      );
    }
    return (
      <ChoiceBody
        reference={choice.reference}
        candidates={choice.candidates}
        onOpen={onOpenFile}
      />
    );
  }
  /*
   * 文件树与终端都要一个工作区当基准；预览页不必：绝对路径与 `~` 开头的路径
   * 不依赖任何根目录，后端本来就允许打开磁盘上的任意一份文件。
   */
  const missingWorkspace = (
    <EmptyState
      className="flex-1"
      icon={<FolderIcon size={20} />}
      title="先选择一个工作区"
      description="选中工作区后才能在这里浏览文件与运行终端。"
    />
  );
  if (tab.kind === 'terminal') {
    return root === null ? (
      missingWorkspace
    ) : (
      <TerminalBody
        root={root}
        shellPath={tab.params.shellPath}
        onRestart={() => controller.newTerminal()}
      />
    );
  }
  if (tab.kind === 'files') {
    return root === null ? (
      missingWorkspace
    ) : (
      <FileTree root={root} activePath={activePath} onOpenFile={onOpenFile} />
    );
  }
  const path = tab.address === null ? null : addressPath(tab.address);
  if (path === null) {
    return (
      <EmptyState
        className="flex-1"
        icon={<FileIcon size={20} />}
        title="没有可预览的文本"
        description="这个资源地址不是工作区里的文件。"
      />
    );
  }
  return (
    <DocumentPreview
      root={root}
      path={path}
      line={tab.params.line}
      viewer={tab.viewer}
      onViewer={(viewer) => controller.selectViewer(tab.id, viewer)}
      onOpenFile={onOpenFile}
    />
  );
};

/** 分栏拖拽把手。 */
export const RailSplitter: React.FC<{ onStart: () => void }> = ({ onStart }) => (
  <div
    role="separator"
    aria-orientation="vertical"
    aria-label="调整分栏比例"
    onMouseDown={(event) => {
      event.preventDefault();
      onStart();
    }}
    className="shrink-0 w-1 cursor-col-resize touch-none bg-border-hairline hover:bg-border-strong transition-colors duration-100"
  />
);
