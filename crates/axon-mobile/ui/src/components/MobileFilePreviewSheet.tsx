import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import * as ipc from '@axon/ui-core/ipc';
import { changedFilesOf, type TurnState } from '@axon/ui-core/conversation/transcript';
import { addressPath, fileAddress, parseChangesAddress, parseChoiceAddress } from '@axon/ui-core/railAddress';
import { isAbsoluteReference } from '@axon/ui-core/resources/referenceIndex';
import { CodeBlock } from '@axon/ui-core/components/conversation/CodeBlock';
import { FileTree } from '@axon/ui-core/components/conversation/fileTree';
import { Markdown } from '@axon/ui-core/components/conversation/Markdown';
import { Button, IconButton, SegmentedControl } from '@axon/ui-core/components/ui/controls';
import { EmptyState, ListRow, LoadingState, Panel, Text } from '@axon/ui-core/components/ui/surfaces';
import { ChevronRightIcon, FileIcon, RefreshIcon } from '@axon/ui-core/icons';
import type { InspectorPlacement } from '../layout/inspectorPlacement';
import { MobileInspectorHost } from './MobileInspectorHost';

export interface MobileFilePreviewSheetProps {
  /** 待预览资源地址或文件路径；null 表示关闭。 */
  address: string | null;
  /** 当前工作区根路径；绝对路径可为空。 */
  workspaceRoot: string | null;
  /** 当前会话轮次（用于读取改动对比）。 */
  turns: readonly TurnState[];
  /** 停靠形态：宽屏右侧停靠或底部弹出层。 */
  placement?: InspectorPlacement;
  /** 在预览内打开另一个路径。 */
  onSelectAddress: (nextAddress: string) => void;
  /** 关闭预览表单。 */
  onClose: () => void;
}

const IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'bmp', 'ico']);
const MARKDOWN_EXTS = new Set(['md', 'markdown']);

function fileExt(path: string): string {
  const clean = path.split(/[\\/]/).pop() ?? '';
  const dot = clean.lastIndexOf('.');
  return dot >= 0 ? clean.slice(dot + 1).toLowerCase() : '';
}

function fileTitle(path: string): string {
  const clean = path.split(/[\\/]/).filter(Boolean).pop();
  return clean && clean.length > 0 ? clean : '文件预览';
}

/**
 * 把工具卡片与快照头里带出来的路径收敛成网关能接受的形态。
 *
 * 预览入口抓到的往往不是干净路径，而是模型产出里那几种「带信息」的写法：
 * - 快照头 `[C:\repo\a.ts#A1B2C3]`，或整段编辑参数（路径只在第一行的方括号里）；
 * - 裸路径带快照标签 `C:\repo\a.ts#A1B2C3`；
 * - Windows verbatim 前缀 `//?/C:/repo/a.ts`、`\\?\C:\repo\a.ts`。
 *
 * 这三种交给网关都会被拒（长路径前缀、备用数据流、目标不存在），而用户只是想看文件。
 * 因此统一在客户端剥成普通绝对路径，只保留末尾 6 位十六进制的快照标签不做误伤：
 * 真正叫 `a#ffffff.ts` 的文件不会被这里的规则截断。
 */
function normalizePreviewPath(raw: string): string {
  let value = raw.trim();
  // 整段工具参数塞进来时，可用的路径只在第一行开头的方括号里。
  const firstLine = value.split(/\r?\n/, 1)[0] ?? '';
  const bracketed = firstLine.match(/^\[([^\]]+)\]/);
  if (bracketed !== null) value = bracketed[1] ?? value;
  value = value.replace(/#[0-9A-Fa-f]{6}$/, '');
  value = value.replace(/^[/\\]{2}[?.][/\\]/, '');
  return value.trim();
}

/** 移动端文件/目录/改动对比预览表单：经网关按文本或原始字节读取远端宿主机文件。 */
export const MobileFilePreviewSheet: React.FC<MobileFilePreviewSheetProps> = ({
  address,
  workspaceRoot,
  turns,
  placement = 'sheet',
  onSelectAddress,
  onClose,
}) => {
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [directoryRoot, setDirectoryRoot] = useState<string | null>(null);
  const [textData, setTextData] = useState<{ text: string; truncated: boolean } | null>(null);
  const [imageData, setImageData] = useState<{ mime: string; base64: string } | null>(null);
  const [mdMode, setMdMode] = useState<'rendered' | 'source'>('rendered');
  const [revision, setRevision] = useState(0);
  const requestSerialRef = useRef(0);

  const choice = useMemo(() => (address ? parseChoiceAddress(address) : null), [address]);
  const changes = useMemo(() => (address ? parseChangesAddress(address) : null), [address]);
  const targetPath = useMemo(() => {
    if (address === null || choice !== null || changes !== null) return null;
    return normalizePreviewPath(addressPath(address) ?? address);
  }, [address, choice, changes]);

  const ext = useMemo(() => (targetPath ? fileExt(targetPath) : ''), [targetPath]);
  const isImage = IMAGE_EXTS.has(ext);
  const isMarkdown = MARKDOWN_EXTS.has(ext);
  const needsWorkspace =
    targetPath !== null && workspaceRoot === null && !isAbsoluteReference(targetPath);

  const loadTarget = useCallback(async () => {
    const serial = ++requestSerialRef.current;
    if (targetPath === null || needsWorkspace) {
      setLoading(false);
      setError(null);
      setDirectoryRoot(null);
      setTextData(null);
      setImageData(null);
      return;
    }
    setLoading(true);
    setError(null);
    setDirectoryRoot(null);
    setTextData(null);
    setImageData(null);

    const base = workspaceRoot ?? '';
    try {
      const stat = await ipc.statWorkspacePath(base, targetPath).catch(() => null);
      if (serial !== requestSerialRef.current) return;
      if (stat?.is_dir) {
        setDirectoryRoot(stat.absolute_path);
        return;
      }
      if (isImage) {
        const bytes = await ipc.readWorkspaceBytes(base, targetPath);
        if (serial !== requestSerialRef.current) return;
        setImageData({ mime: bytes.mime, base64: bytes.data_base64 });
        return;
      }
      const file = await ipc.readWorkspaceFile(base, targetPath);
      if (serial !== requestSerialRef.current) return;
      if (file.binary) {
        setError('该文件为二进制格式，移动端暂不支持文本预览');
        return;
      }
      setTextData({ text: file.content, truncated: file.truncated });
    } catch (caught: unknown) {
      if (serial !== requestSerialRef.current) return;
      setError(caught instanceof Error ? caught.message : '读取远端文件失败');
    } finally {
      if (serial === requestSerialRef.current) {
        setLoading(false);
      }
    }
  }, [isImage, needsWorkspace, targetPath, workspaceRoot]);

  useEffect(() => {
    void loadTarget();
  }, [loadTarget, revision]);

  const sheetTitle = useMemo(() => {
    if (choice !== null) return '选择要预览的文件';
    if (changes !== null) return `第 ${changes.turnNumber} 轮改动`;
    if (targetPath !== null) return fileTitle(targetPath);
    return '文件预览';
  }, [changes, choice, targetPath]);

  const turnChanges = useMemo(() => {
    if (changes === null) return [];
    const turn = turns.find((item) => item.id === changes.turnId);
    return turn === undefined ? [] : changedFilesOf(turn.changes);
  }, [changes, turns]);

  return (
    <MobileInspectorHost
      open={address !== null}
      placement={placement}
      onClose={onClose}
      title={sheetTitle}
      actions={
        targetPath !== null ? (
          <IconButton
            label="重新读取"
            disabled={loading}
            className="min-w-[44px] min-h-[44px]"
            onClick={() => setRevision((v) => v + 1)}
          >
            <RefreshIcon size={16} />
          </IconButton>
        ) : undefined
      }
    >
      <div className="space-y-3 pb-3">
        {choice !== null && (
          <div className="space-y-2">
            <Text tone="secondary" size="xs" className="block">
              引用「{choice.reference}」匹配到多份文件，请选择一份：
            </Text>
            <Panel clip>
              {choice.candidates.map((candidate) => (
                <ListRow
                  key={candidate}
                  className="min-h-[48px] mobile-pressable"
                  onClick={() => onSelectAddress(fileAddress(candidate))}
                >
                  <FileIcon size={15} className="shrink-0 text-text-secondary" />
                  <Text size="xs" className="flex-1 min-w-0 break-all">
                    {candidate}
                  </Text>
                  <ChevronRightIcon size={14} className="shrink-0 text-text-tertiary" />
                </ListRow>
              ))}
            </Panel>
          </div>
        )}

        {changes !== null && (
          <div className="space-y-3">
            {turnChanges.length === 0 ? (
              <EmptyState title="暂无改动明细" description="本轮未记录可查看的文件改动" />
            ) : (
              turnChanges.map((item) => (
                <Panel clip key={item.path} className="p-3 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <Text size="xs" strong className="min-w-0 break-all">
                      {item.path}
                    </Text>
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() => onSelectAddress(fileAddress(item.movePath ?? item.path))}
                    >
                      查看文件
                    </Button>
                  </div>
                  {item.segments.map((seg) => (
                    <CodeBlock key={seg.partId} code={seg.text} language="diff" compact />
                  ))}
                </Panel>
              ))
            )}
          </div>
        )}

        {targetPath !== null && (
          <>
            <Text tone="tertiary" size="micro" className="block break-all selectable-text">
              {targetPath}
            </Text>
            {needsWorkspace ? (
              <EmptyState title="无法确定工作区根目录" description="请先选择一个工作区后再打开相对路径" />
            ) : loading ? (
              <LoadingState label="正在读取远端文件" />
            ) : error !== null ? (
              <EmptyState title="文件预览失败" description={error} />
            ) : directoryRoot !== null ? (
              <Panel clip className="p-2 max-h-[60vh] overflow-y-auto">
                <FileTree
                  root={directoryRoot}
                  activePath={null}
                  onOpenFile={(picked) => onSelectAddress(fileAddress(picked))}
                />
              </Panel>
            ) : imageData !== null ? (
              <Panel clip className="p-3 bg-surface-sunken">
                <img
                  src={`data:${imageData.mime};base64,${imageData.base64}`}
                  alt={sheetTitle}
                  className="max-w-full max-h-[60vh] mx-auto rounded-md object-contain"
                />
              </Panel>
            ) : textData !== null ? (
              <div className="space-y-2">
                {isMarkdown && (
                  <SegmentedControl
                    label="Markdown 显示模式"
                    options={[
                      { value: 'rendered' as const, label: '排版' },
                      { value: 'source' as const, label: '源码' },
                    ]}
                    value={mdMode}
                    onChange={setMdMode}
                  />
                )}
                {textData.truncated && (
                  <Text tone="secondary" size="micro" className="block">
                    文件较大，已按服务端预览上限截断展示
                  </Text>
                )}
                {isMarkdown && mdMode === 'rendered' ? (
                  <Panel clip className="p-3.5 selectable-text text-body leading-relaxed space-y-2">
                    <Markdown source={textData.text} />
                  </Panel>
                ) : (
                  <CodeBlock code={textData.text} language={ext || 'text'} compact />
                )}
              </div>
            ) : null}
          </>
        )}
      </div>
    </MobileInspectorHost>
  );
};
