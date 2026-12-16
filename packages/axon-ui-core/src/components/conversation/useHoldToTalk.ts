import React from 'react';

/*
 * 微信式「按住说话」手势：按下即开录，松手转写，上滑进取消区后松手放弃。
 *
 * 只做手势与阈值判断，不碰语音控制器，也不知道麦克风与草稿：三个回调由调用方
 * 接到听写控制器上，因此这套手势也能复用到别的长按场景。
 */

/** 上滑取消阈值（CSS 像素）：从按下点上移超过这个距离即进入取消区。 */
const CANCEL_DISTANCE = 56;
/** 最短有效按住时长；更短的按压按误触处理，不产生转写。 */
const TAP_MAX_MS = 320;

export interface HoldToTalkOptions {
  /** 入口是否可用；不可用时按下不产生任何动作。 */
  enabled: boolean;
  /** 按下：开始录音。 */
  onStart: () => void;
  /** 松手：结束录音并等待转写。 */
  onFinish: () => void;
  /** 取消：丢弃本次录音；`tap` 是误触，`slide` 是上滑放弃。 */
  onCancel: (reason: 'tap' | 'slide') => void;
  /** 手势节点触觉反馈回调（移动端原生壳按需注入）。 */
  onHaptic?: (stage: 'start' | 'arm' | 'unarm' | 'finish' | 'cancel') => void;
}

/** 与按钮绑定的指针事件；手势收口时会释放指针捕获。 */
export interface HoldToTalkHandlers {
  onPointerDown: (event: React.PointerEvent<HTMLButtonElement>) => void;
  onPointerMove: (event: React.PointerEvent<HTMLButtonElement>) => void;
  onPointerUp: (event: React.PointerEvent<HTMLButtonElement>) => void;
  onPointerCancel: (event: React.PointerEvent<HTMLButtonElement>) => void;
  onContextMenu: (event: React.MouseEvent<HTMLButtonElement>) => void;
}

export interface HoldToTalk {
  /** 手指仍压在按钮上。 */
  pressing: boolean;
  /** 手指已滑进取消区，此刻松手不会转写。 */
  armed: boolean;
  handlers: HoldToTalkHandlers;
}

export function useHoldToTalk({
  enabled,
  onStart,
  onFinish,
  onCancel,
  onHaptic,
}: HoldToTalkOptions): HoldToTalk {
  const [pressing, setPressing] = React.useState(false);
  const [armed, setArmed] = React.useState(false);

  /* 手势热路径只读 ref：回调每次渲染都是新函数，重新注册会打断指针捕获。 */
  const latest = React.useRef({ enabled, onStart, onFinish, onCancel, onHaptic });
  latest.current = { enabled, onStart, onFinish, onCancel, onHaptic };

  /** 本次手势的起点；`active` 为假表示当前没有按住。 */
  const gesture = React.useRef({ active: false, startY: 0, startedAt: 0, armed: false });

  const settle = React.useCallback((mode: 'release' | 'slide') => {
    const current = gesture.current;
    if (!current.active) return;
    gesture.current = { active: false, startY: 0, startedAt: 0, armed: false };
    setPressing(false);
    setArmed(false);
    if (mode === 'slide') {
      latest.current.onHaptic?.('cancel');
      latest.current.onCancel('slide');
      return;
    }
    if (Date.now() - current.startedAt < TAP_MAX_MS) {
      latest.current.onCancel('tap');
      return;
    }
    latest.current.onHaptic?.('finish');
    latest.current.onFinish();
  }, []);

  const onPointerDown = React.useCallback((event: React.PointerEvent<HTMLButtonElement>) => {
    if (!latest.current.enabled || gesture.current.active) return;
    // 只认主键：桌面上右键与中键不该开麦。
    if (event.pointerType === 'mouse' && event.button !== 0) return;
    event.preventDefault();
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // 捕获失败只是收不到移出元素后的坐标：松手事件仍会回到按钮上。
    }
    gesture.current = { active: true, startY: event.clientY, startedAt: Date.now(), armed: false };
    setPressing(true);
    setArmed(false);
    latest.current.onHaptic?.('start');
    latest.current.onStart();
  }, []);

  const onPointerMove = React.useCallback((event: React.PointerEvent<HTMLButtonElement>) => {
    const current = gesture.current;
    if (!current.active) return;
    const nextArmed = current.startY - event.clientY >= CANCEL_DISTANCE;
    if (nextArmed === current.armed) return;
    gesture.current = { ...current, armed: nextArmed };
    setArmed(nextArmed);
    latest.current.onHaptic?.(nextArmed ? 'arm' : 'unarm');
  }, []);

  const onPointerUp = React.useCallback(
    (event: React.PointerEvent<HTMLButtonElement>) => {
      if (!gesture.current.active) return;
      try {
        event.currentTarget.releasePointerCapture(event.pointerId);
      } catch {
        // 未捕获时释放会抛：忽略。
      }
      settle(gesture.current.armed ? 'slide' : 'release');
    },
    [settle],
  );

  const onPointerCancel = React.useCallback(() => settle('slide'), [settle]);

  /* 长按会唤起系统上下文菜单（桌面右键、移动端长按），按住期间一律压掉。 */
  const onContextMenu = React.useCallback((event: React.MouseEvent<HTMLButtonElement>) => {
    if (gesture.current.active) event.preventDefault();
  }, []);

  /* 按住期间被卸载（切页、收起输入坞）：必须收口，否则麦克风会一直开着。 */
  React.useEffect(
    () => () => {
      if (!gesture.current.active) return;
      gesture.current = { active: false, startY: 0, startedAt: 0, armed: false };
      latest.current.onCancel('slide');
    },
    [],
  );

  return {
    pressing,
    armed,
    handlers: { onPointerDown, onPointerMove, onPointerUp, onPointerCancel, onContextMenu },
  };
}
