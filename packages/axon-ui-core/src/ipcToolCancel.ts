import { call } from './backend';
import type { ToolCancelReceipt } from './toolCancelTypes';

// ------------------------------------------------------------ 工具调用终止

/** 手动终止某条车道上一项正在执行的工具调用（前台 shell / 检索）。 */
export const conversationCancelToolCall = (
  sessionId: string,
  partId: string,
): Promise<ToolCancelReceipt> => call('conversation_cancel_tool_call', { sessionId, partId });
