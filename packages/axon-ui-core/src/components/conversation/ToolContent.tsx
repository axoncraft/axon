import React from 'react';
import { CodeBlock } from './CodeBlock';
import { formatToolContent, shellCommand } from './toolPresentation';

/** 工具输入输出复用代码高亮内核，标题直接融合进紧凑代码块顶栏，消除双层表头噪音。 */
export const ToolContent: React.FC<{
  title: string;
  value: string;
  shell?: boolean;
  language?: string;
  /** 第一段标题栏里附带的操作（贴在复制按钮旁）。 */
  action?: React.ReactNode;
}> = ({ title, value, shell = false, language, action }) => {
  const formatted = formatToolContent(value);
  const command = shell ? shellCommand(value) : null;
  return (
    <section aria-label={title} className="py-1 min-w-0 space-y-2">
      <CodeBlock
        title={title}
        code={formatted.code}
        language={formatted.language ?? language ?? (shell ? 'shell' : null)}
        compact
        action={action}
      />
      {command !== null && (
        <CodeBlock title="命令" code={command} language="shell" compact />
      )}
    </section>
  );
};
