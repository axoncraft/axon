import React from 'react';
import { AnimatePresence, motion, useReducedMotion } from 'motion/react';
import { ArrowUpIcon, MicrophoneIcon, PlusIcon, StopIcon } from '../../icons';
import type { VoicePhase } from '../../speech/voiceProtocol';
import { ComposerPicker } from './ComposerPicker';
import type { HoldToTalkHandlers } from './useHoldToTalk';

/*
 * 输入坞底部操作行：附件入口、键盘提示、模型与推理强度选择器、发送/中断主按钮。
 *
 * 发送、忙碌与停止三态通过阻尼弹簧平滑翻转，并在减弱动效偏好下自动退化为瞬时切换。
 */

const ICON_SPRING = { type: 'spring' as const, stiffness: 520, damping: 32 };

export interface ComposerActionBarProps {
  compact: boolean;
  mobile?: boolean;
  enabled: boolean;
  /** 只读会话：模型选择器整块不渲染。 */
  readOnly: boolean;
  hintVisible: boolean;
  hintText: string;
  model: string;
  models: string[];
  effort: string;
  configBusy: boolean;
  configLocked: boolean;
  /** 主按钮就是停止键（输入为空、正在跑）。 */
  showStop: boolean;
  sendable: boolean;
  busy: boolean;
  commandRunning: boolean;
  hasContent: boolean;
  working: boolean;
  /** 麦克风入口是否可用；紧凑子代理条不渲染。 */
  voiceAvailable: boolean;
  /** 语音当前相位；用于区分待机、聆听与播报按钮配色。 */
  voicePhase: VoicePhase;
  /** Space 长按唤醒蓄力中，用于点亮麦克风提示关联。 */
  voiceHolding: boolean;
  /** 点击麦克风开始或结束连续语音对话。 */
  onToggleVoice: () => void;
  /** 手机端按住说话：提供后麦克风按钮换成手势交互，点击 toggle 不再生效。 */
  holdToTalk?: {
    /** 手指正压在按钮上。 */
    pressing: boolean;
    /** 已滑入取消区，松手不转写。 */
    armed: boolean;
    handlers: HoldToTalkHandlers;
  };
  onPickAttachment: () => void;
  onModelChange?: (value: string) => void;
  onReasoningEffortChange?: (value: string) => void;
  onInterrupt: () => void;
  onSubmit: () => void;
}

export const ComposerActionBar: React.FC<ComposerActionBarProps> = ({
  compact,
  mobile = false,
  enabled,
  readOnly,
  hintVisible,
  hintText,
  model,
  models,
  effort,
  configBusy,
  configLocked,
  showStop,
  sendable,
  busy,
  commandRunning,
  hasContent,
  working,
  voiceAvailable,
  voicePhase,
  voiceHolding,
  onToggleVoice,
  holdToTalk,
  onPickAttachment,
  onModelChange,
  onReasoningEffortChange,
  onInterrupt,
  onSubmit,
}) => {
  const reducedMotion = useReducedMotion();
  /*
   * 主按钮一键两用：输入为空且本轮可中断时它就是停止键；一旦有正文或附件，自动切回
   * 发送键。这样同一位置永远表达「现在这一下会发生什么」，不并列两个语义相反的按钮。
   */
  const activeButton = showStop || sendable || (commandRunning && !hasContent);
  const iconState = showStop
    ? 'stop'
    : busy || (commandRunning && !hasContent)
      ? 'busy'
      : 'send';

  return (
    <div className="flex items-center gap-1 [[data-pointer='coarse']_&]:gap-2 px-2.5 pb-2">
      {!compact && (
        <button
          type="button"
          aria-label="添加附件"
          title="添加附件"
          disabled={!enabled}
          onClick={onPickAttachment}
          className={`axon-touch-target shrink-0 rounded-sm flex items-center justify-center text-text-secondary transition-colors duration-100 active:scale-95 hover:bg-hover hover:text-text-primary disabled:cursor-not-allowed disabled:opacity-40 ${
            mobile ? 'w-9 h-9' : 'w-7 h-7'
          }`}
        >
          <PlusIcon size={mobile ? 18 : 16} />
        </button>
      )}

      {hintVisible && (
        <span className="shrink-0 pl-1 text-2xs text-text-tertiary select-none">
          {hintText}
        </span>
      )}

      <div className="flex-1 min-w-0 flex items-center justify-end">
        {/*
          模型区域始终显示当前取值，与主会话一致：只有主会话能改；目标、子代理、cron
          会话照常显示这个模型与思考强度，但选择器锁定，点不开也不可变更。
        */}
        {(model !== '' || !compact) && (
          <ComposerPicker
            model={model}
            models={models}
            effort={effort}
            mobile={mobile}
            configBusy={configBusy}
            configLocked={configLocked || readOnly || compact}
            onModelChange={(value) => onModelChange?.(value)}
            onReasoningEffortChange={(value) => onReasoningEffortChange?.(value)}
          />
        )}
      </div>

      {!compact &&
        (holdToTalk !== undefined ? (
          /*
           * 手机端麦克风是「按住说话」：按下即开录，松手转文字，上滑进取消区。
           * `touch-none` 把纵向滑动交给手势而不是页面滚动，否则上滑取消永远触发不了。
           */
          <button
            type="button"
            aria-label="按住说话，松手转文字"
            title="按住说话，松手转文字"
            disabled={!voiceAvailable}
            {...holdToTalk.handlers}
            className={`axon-touch-target shrink-0 touch-none select-none rounded-full flex items-center justify-center transition-colors duration-100 disabled:cursor-not-allowed disabled:opacity-40 ${
              mobile ? 'w-9 h-9' : 'w-7 h-7'
            } ${
              holdToTalk.armed
                ? 'bg-gold-soft text-gold-ink hairline border-gold/40'
                : holdToTalk.pressing || voicePhase !== 'idle'
                  ? 'bg-focus-soft text-text-link hairline border-focus/40'
                  : 'text-text-secondary hover:bg-hover hover:text-text-primary'
            }`}
          >
            <MicrophoneIcon size={mobile ? 18 : 16} />
          </button>
        ) : (
          <button
            type="button"
            aria-label={
              voicePhase !== 'idle'
                ? '结束语音对话（Esc 或长按空格 3 秒）'
                : '开启连续语音对话（长按空格 3 秒）'
            }
            aria-pressed={voicePhase !== 'idle'}
            title={
              voicePhase !== 'idle'
                ? '结束语音对话（Esc 或长按空格 3 秒）'
                : '开启连续语音对话（长按空格 3 秒）'
            }
            disabled={!voiceAvailable}
            onClick={onToggleVoice}
            className={`axon-touch-target shrink-0 rounded-sm flex items-center justify-center transition-colors duration-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus active:scale-95 disabled:cursor-not-allowed disabled:opacity-40 ${
              mobile ? 'w-9 h-9' : 'w-7 h-7'
            } ${
              voicePhase === 'speaking'
                ? 'bg-ok-soft text-ok-ink hairline border-ok/30'
                : voicePhase !== 'idle' || voiceHolding
                  ? 'bg-focus-soft text-text-link hairline border-focus/30'
                  : 'text-text-secondary hover:bg-hover hover:text-text-primary'
            }`}
          >
            <MicrophoneIcon size={mobile ? 18 : 16} />
          </button>
        ))}

      <button
        type="button"
        aria-label={
          showStop
            ? '停止生成'
            : commandRunning && !hasContent
              ? '正在重载 MCP 服务器'
              : '发送'
        }
        title={
          showStop
            ? '停止生成（Esc）'
            : commandRunning && !hasContent
              ? '正在重载 MCP 服务器，请稍候'
              : working
                ? '发送：Agent 运行中，消息进入排队并在安全边界插入'
                : '发送'
        }
        disabled={showStop ? false : !sendable}
        onClick={showStop ? onInterrupt : onSubmit}
        className={`axon-touch-target group shrink-0 rounded-full flex items-center justify-center transition-transform duration-100 active:scale-92 ${
          mobile ? 'w-9 h-9' : 'w-8 h-8'
        } ${
          activeButton
            ? 'bg-primary text-white shadow-btn-primary hover:bg-primary-hover'
            : 'bg-surface-sunken text-text-tertiary opacity-40'
        } disabled:cursor-not-allowed`}
      >
        <AnimatePresence mode="wait" initial={false}>
          <motion.span
            key={iconState}
            initial={reducedMotion ? false : { opacity: 0, scale: 0.72 }}
            animate={{ opacity: 1, scale: 1 }}
            exit={reducedMotion ? undefined : { opacity: 0, scale: 0.72 }}
            transition={reducedMotion ? { duration: 0 } : ICON_SPRING}
            className="inline-flex items-center justify-center"
          >
            {iconState === 'stop' ? (
              <StopIcon size={16} />
            ) : iconState === 'busy' ? (
              <span className="w-3.5 h-3.5 rounded-full border border-current border-t-transparent state-spinner" />
            ) : (
              <ArrowUpIcon
                size={16}
                className={sendable ? 'transition-transform duration-150 group-hover:-translate-y-0.5' : ''}
              />
            )}
          </motion.span>
        </AnimatePresence>
      </button>
    </div>
  );
};
