/** 用户手动终止单个工具调用（前台 shell / 检索）的回执。 */
export interface ToolCancelReceipt {
  sessionId: string;
  partId: string;
  /** 服务端真实结论：命中正在执行的调用并受理终止才为 true。 */
  cancelled: boolean;
}
