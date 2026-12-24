import React from 'react';
import { SpinnerIcon, StopIcon } from '../../icons';
import * as ipc from '../../ipc';

/*
 * 运行中工具调用（前台 shell / 检索）的终止入口。
 *
 * 与作业面板的停止按钮同一套两击语义：首击武装成带文案的红色确认胶囊，
 * 窗口内再击一次才真的发请求；成功后原地显示「已终止」，不再重复发请求。
 */

/** 停止确认窗口：首击武装，窗口内再击一次才真的停。 */
const STOP_CONFIRM_MS = 3000;
/** 失败提示停留时长。 */
const CANCEL_ERROR_MS = 2500;

export const ToolCancelButton: React.FC<{
  sessionId: string | null;
  partId: string;
  /** 动作对象的人话名称（「命令」或「检索」），用于标题与无障碍文案。 */
  subject: string;
}> = ({ sessionId, partId, subject }) => {
  const [armed, setArmed] = React.useState(false);
  const [stopping, setStopping] = React.useState(false);
  const [settled, setSettled] = React.useState(false);
  const [failed, setFailed] = React.useState<string | null>(null);
  const armTimer = React.useRef<number | null>(null);
  const failTimer = React.useRef<number | null>(null);

  React.useEffect(
    () => () => {
      if (armTimer.current !== null) window.clearTimeout(armTimer.current);
      if (failTimer.current !== null) window.clearTimeout(failTimer.current);
    },
    [],
  );

  const flashFailed = (message: string) => {
    setFailed(message);
    if (failTimer.current !== null) window.clearTimeout(failTimer.current);
    failTimer.current = window.setTimeout(() => setFailed(null), CANCEL_ERROR_MS);
  };

  const onClick = () => {
    if (stopping || settled) return;
    if (armTimer.current !== null) window.clearTimeout(armTimer.current);
    if (!armed) {
      setFailed(null);
      setArmed(true);
      armTimer.current = window.setTimeout(() => setArmed(false), STOP_CONFIRM_MS);
      return;
    }
    setArmed(false);
    if (sessionId === null) {
      flashFailed('当前会话不可终止');
      return;
    }
    setStopping(true);
    void ipc
      .conversationCancelToolCall(sessionId, partId)
      .then((receipt) => {
        if (!receipt.cancelled) {
          setStopping(false);
          flashFailed('未能终止：调用已结束或当前不可终止');
          return;
        }
        setStopping(false);
        setSettled(true);
      })
      .catch((failure: unknown) => {
        setStopping(false);
        flashFailed(
          failure instanceof Error
            ? failure.message
            : typeof failure === 'string' && failure.length > 0
              ? failure
              : '终止失败',
        );
      });
  };

  if (settled) {
    return (
      <span
        className="shrink-0 inline-flex items-center gap-1 text-meta text-text-tertiary"
        title={`该${subject}已终止`}
      >
        <StopIcon size={11} />
        已终止
      </span>
    );
  }

  if (failed !== null) {
    return (
      <span className="shrink-0 text-meta text-danger" title={failed}>
        未能终止
      </span>
    );
  }

  const label = `终止${subject}`;
  return (
    <button
      type="button"
      disabled={stopping}
      aria-label={
        stopping ? `正在终止${subject}` : armed ? `确认终止${subject}` : label
      }
      title={
        stopping
          ? '正在终止…'
          : armed
            ? `再点一次即终止该${subject}`
            : `${label}（需二次确认）`
      }
      onClick={onClick}
      className={`axon-touch-target shrink-0 h-6 inline-flex items-center justify-center rounded-xs transition-colors duration-100 active:scale-95 disabled:cursor-default disabled:opacity-60 ${
        armed
          ? 'confirm-pop gap-1 px-1.5 border border-danger bg-danger-soft text-danger font-medium'
          : 'w-6 text-text-tertiary hover:bg-hover hover:text-danger'
      }`}
    >
      {stopping ? (
        <SpinnerIcon size={12} className="state-spinner" />
      ) : (
        <StopIcon size={12} />
      )}
      {armed && <span className="text-meta whitespace-nowrap">确认终止</span>}
      {stopping && <span className="text-meta whitespace-nowrap">终止中</span>}
    </button>
  );
};
