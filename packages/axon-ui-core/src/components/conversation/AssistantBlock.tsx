import React from 'react';
import { CheckIcon, CopyIcon, DownloadIcon } from '../../icons';
import { exportMarkdownName } from '../../conversation/textExport';
import { Markdown } from './Markdown';
import { MessageActionButton, MessageFooter } from './MessageFooter';
import * as ipc from '../../ipc';
import { MemoryCitationBadge } from '../MemoryCitationBadge';
import { extractMemoryCitationIds } from '../../conversation/memoryCitation';

/*
 * 助手正文：通栏白板，无气泡。
 *
 * 页脚与用户消息、问答单元共用同一份 MessageFooter：时间常显，
 * 操作按钮只在悬浮或键盘聚焦时出现，图形 14px、命中区 28px。
 *
 * 复制交出的是正文原始的 Markdown 源文，而不是渲染后的可见文本：
 * 用户要的是能直接贴到别处的 Markdown，不是丢了标记的纯文本。
 *
 * 语音统一收口在输入坞连续对话里：正文不再挂朗读按钮，
 * 因此这里只负责复制与导出两种「把正文拿走」的动作。
 */

export const AssistantBlock: React.FC<{
  text: string;
  citationText?: string;
  streaming: boolean;
  /** 这一格第一次被看到的服务端记录时间；与用户气泡同款时间标记。 */
  atMs: number | null;
  /** 这一格在时间线里的标识；页脚与导出名仍按它归属。 */
  source: string;
  /**
   * 是否渲染页脚。
   *
   * 没有记录时间的那一格（按索引立起来的历史结论）页脚只剩一条恒定高度的空横条，
   * 而操作按钮本来就悬浮才出现，因此整块不渲染。
   */
  footer?: boolean;
  /** 移动端常显正文复制按钮，并隐藏桌面专属文件保存入口。 */
  mobile?: boolean;
}> = ({ text, citationText = '', streaming, atMs, source: _source, footer = true, mobile = false }) => {
  const ids = React.useMemo(() => streaming ? [] : extractMemoryCitationIds(citationText), [streaming, citationText]);
  const [copied, setCopied] = React.useState(false);
  const [saving, setSaving] = React.useState(false);
  const [saved, setSaved] = React.useState<string | null>(null);
  const [failure, setFailure] = React.useState<string | null>(null);
  const receiptTimer = React.useRef<number | null>(null);
  const savedTimer = React.useRef<number | null>(null);

  React.useEffect(
    () => () => {
      if (receiptTimer.current !== null) window.clearTimeout(receiptTimer.current);
      if (savedTimer.current !== null) window.clearTimeout(savedTimer.current);
    },
    [],
  );

  const copy = () => {
    setFailure(null);
    // 复制走原生剪贴板，非桌面端在桥接不可用时自动回退网页剪贴板。
    void ipc.clipboardWriteText(text).then(
      () => {
        setCopied(true);
        if (receiptTimer.current !== null) window.clearTimeout(receiptTimer.current);
        receiptTimer.current = window.setTimeout(() => setCopied(false), 1500);
      },
      () => setFailure('复制失败：系统剪贴板不可用'),
    );
  };

  /**
   * 导出为 Markdown 文件。
   *
   * 另存为对话框由后端调起（界面没有文件系统权限），因此这里只发一次请求；
   * 对话框在途时按钮置灰，避免连点开出第二个对话框。用户取消返回 null，不是错误。
   * 文件名取正文标题，让用户在下载目录里一眼看出这份文档讲什么。
   */
  const save = () => {
    if (saving) return;
    setSaving(true);
    setFailure(null);
    void ipc
      .exportMarkdown(exportMarkdownName('assistant', text, new Date()), text)
      .then(
        (path) => {
          if (path === null) return;
          setSaved(path);
          if (savedTimer.current !== null) window.clearTimeout(savedTimer.current);
          savedTimer.current = window.setTimeout(() => setSaved(null), 2600);
        },
        (error: unknown) => setFailure(error instanceof Error ? error.message : '导出失败'),
      )
      .finally(() => setSaving(false));
  };

  const copyLabel = mobile ? (copied ? '已复制正文' : '复制正文') : '复制 Markdown';
  const copyTitle = mobile ? (copied ? '已复制' : '复制正文') : '复制为 Markdown';

  return (
    <div data-copyable="" className="group w-full">
      {/* 流式期间的“还在生成”提示由 Markdown 内部新增块的块级淡入承担，正文不再画光标。 */}
      <Markdown source={text} streaming={streaming} />
      {!streaming && ((footer && text.trim().length > 0) || ids.length > 0) && (
        <MessageFooter
          atMs={atMs}
          revealActions={mobile}
          status={
            saved !== null ? (
              <span className="ml-1 min-w-0 truncate text-meta text-text-tertiary confirm-pop">
                已导出到 {saved}
              </span>
            ) : failure !== null ? (
              <span className="ml-1 text-meta text-danger">{failure}</span>
            ) : mobile && copied ? (
              <span className="ml-0.5 text-meta text-ok-ink confirm-pop">已复制</span>
            ) : ids.length > 0 ? <MemoryCitationBadge ids={ids} /> : undefined
          }
        >
          <MessageActionButton
            label={copyLabel}
            title={copyTitle}
            onClick={copy}
            tone={copied ? 'ok' : 'default'}
          >
            {copied ? <CheckIcon size={14} className="confirm-pop" /> : <CopyIcon size={14} />}
          </MessageActionButton>
          {!mobile && (
            <MessageActionButton
              label="下载为 Markdown 文件"
              title="下载为 Markdown 文件"
              onClick={save}
              disabled={saving}
            >
              <DownloadIcon size={14} />
            </MessageActionButton>
          )}
        </MessageFooter>
      )}
    </div>
  );
};
