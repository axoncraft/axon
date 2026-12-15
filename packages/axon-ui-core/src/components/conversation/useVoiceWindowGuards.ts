import React from 'react';

/*
 * 语音活跃态窗口守卫：任意活跃态下 Esc / blur / visibilitychange 立即关麦并落回 idle。
 *
 * 从 useComposerVoice 拆出以保持单一职责：
 * - Esc 在捕获阶段截停，确保语音开启时的 Esc 只关闭语音，不顺手中断后台运行轮；
 * - window.blur 与 document.visibilitychange (hidden) 防止切窗或最小化后麦克风滞留开启。
 */

export function useVoiceWindowGuards(
  engaged: boolean,
  onClose: () => void,
  keepAliveOnBlur = false,
): void {
  const closeRef = React.useRef(onClose);
  closeRef.current = onClose;

  React.useEffect(() => {
    if (!engaged) return undefined;

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.repeat) return;
      if (event.defaultPrevented) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      closeRef.current();
    };

    const handleBlur = () => {
      if (!keepAliveOnBlur) closeRef.current();
    };

    const handleVisibility = () => {
      if (document.hidden && !keepAliveOnBlur) closeRef.current();
    };

    window.addEventListener('keydown', handleKeyDown, { capture: true });
    window.addEventListener('blur', handleBlur);
    document.addEventListener('visibilitychange', handleVisibility);
    return () => {
      window.removeEventListener('keydown', handleKeyDown, { capture: true });
      window.removeEventListener('blur', handleBlur);
      document.removeEventListener('visibilitychange', handleVisibility);
    };
  }, [engaged, keepAliveOnBlur]);
}
