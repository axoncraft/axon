import React from 'react';
import { AxonLogo, MicrophoneIcon } from '../../icons';
import { BRAND_SLOGAN } from '../../brand';
import { buildHeroGreeting, usePersonaProfile } from '../../personaAssets';
import { LivingPortrait } from '../persona/LivingPortrait';
import { Button } from '../ui/controls';

/*
 * 首屏迎候台。
 *
 * 已配置人设或形象资产时，呈现克制的原生桌面迎候台：
 * 同心双层 L2 活态徽章座 + 时段问候 + 一句低密度副文案 + 紧凑 8px 原生动作行；
 * 未配置人设时自然回落至经典 Axon 品牌首屏（与设置 › 关于共用同一标语定义）。
 */

export interface ConversationHeroProps {
  /** 当前工作区名称（展示在副文案中）。 */
  workspaceName?: string | null;
  /** 当前存在待确认问题时的计数，非零时呈现直达按钮。 */
  pendingQuestionCount?: number;
  /** 触发首屏快捷指令提交。 */
  onQuickPrompt?: (prompt: string) => void;
  /** 发起实时语音通话（桌面端直连灵动岛通话）。 */
  onStartVoiceCall?: () => void;
  /** 跳转或展开待确认问题。 */
  onOpenPendingQuestion?: () => void;
  /** 当前正在创建会话或提交首轮，禁用快捷按钮防连点重复建会话。 */
  busy?: boolean;
  /** 首屏当前是否真正可见可交互；退场态（cover === 'none'）必须关闭指针与活态动效。 */
  interactive?: boolean;
}

export const ConversationHero: React.FC<ConversationHeroProps> = ({
  workspaceName = null,
  pendingQuestionCount = 0,
  onQuickPrompt,
  onStartVoiceCall,
  onOpenPendingQuestion,
  busy = false,
  interactive = true,
}) => {
  const persona = usePersonaProfile();
  const [clockTick, setClockTick] = React.useState(0);

  // 窗口恢复可见时刷新时段问候（零定时器，应用常驻跨日/跨时段自然切问候）。
  React.useEffect(() => {
    if (!interactive || typeof document === 'undefined') return undefined;
    const onVisibility = (): void => {
      if (!document.hidden) setClockTick((value) => value + 1);
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, [interactive]);

  const showPersonaHero = persona.ready || persona.visuals.baseUrl !== null;

  if (!showPersonaHero) {
    return (
      <div className="w-full max-w-chat mx-auto flex flex-col items-center gap-5 px-4 sm:px-6 text-center select-none">
        <div className="flex items-center gap-3">
          <span className="p-1.5 rounded-[12px] bg-surface shadow-lift hairline border-border inline-flex items-center justify-center">
            <AxonLogo size={34} aria-hidden="true" className="shrink-0" />
          </span>
          <span className="text-display font-semibold tracking-[-0.025em] text-text-primary">
            Axon
          </span>
        </div>
        <div className="flex flex-col items-center gap-2">
          <p className="text-heading-1 font-semibold tracking-[-0.02em] text-text-primary">
            {BRAND_SLOGAN}
          </p>
          <p className="max-w-full sm:whitespace-nowrap text-balance text-body text-text-secondary leading-6">
            融入你的工作区与工作节奏，在每一次交互中持续深化认知的专属助理。
          </p>
        </div>
      </div>
    );
  }

  const displayName = persona.name || 'Axon';
  void clockTick;
  const greeting = buildHeroGreeting(persona.address);
  const cleanWorkspace = (workspaceName ?? '').trim();
  const subline =
    cleanWorkspace.length > 0
      ? `${cleanWorkspace} 已就位，随时可以开始。`
      : '随时可以开始，或在侧栏添加一个工作区。';
  const hasActions =
    onQuickPrompt !== undefined ||
    onStartVoiceCall !== undefined ||
    (pendingQuestionCount > 0 && onOpenPendingQuestion !== undefined);

  return (
    <div className="w-full max-w-chat mx-auto flex flex-col items-center gap-4 px-4 sm:px-6 text-center select-none">
      <div className="flex flex-col items-center gap-2">
        <span className="p-1.5 rounded-full bg-surface shadow-lift hairline border-border inline-flex items-center justify-center">
          <LivingPortrait
            visuals={persona.visuals}
            name={displayName}
            size="lg"
            mood={pendingQuestionCount > 0 ? 'attention' : 'idle'}
            showStatusDot
            active={interactive}
          />
        </span>
        <span className="text-meta font-medium text-text-secondary">{displayName}</span>
      </div>

      <div className="flex flex-col items-center gap-1.5">
        <p className="text-heading-1 font-semibold tracking-[-0.02em] text-text-primary">
          {greeting}
        </p>
        <p className="max-w-full text-balance text-body text-text-secondary leading-6">
          {subline}
        </p>
      </div>

      {hasActions && (
        <div
          className={`${
            interactive ? 'pointer-events-auto' : 'pointer-events-none'
          } flex flex-wrap items-center justify-center gap-2 pt-1`}
        >
          {onQuickPrompt !== undefined && (
            <Button
              variant="outline"
              size="sm"
              className="axon-touch-target"
              disabled={busy}
              onClick={() => onQuickPrompt('帮我检查当前工作区的最近改动，并列出需要留意的地方。')}
            >
              核查改动
            </Button>
          )}
          {onStartVoiceCall !== undefined && (
            <Button
              variant="outline"
              size="sm"
              className="axon-touch-target"
              disabled={busy}
              onClick={onStartVoiceCall}
            >
              <MicrophoneIcon size={13} className="text-text-secondary" />
              语音对话
            </Button>
          )}
          {pendingQuestionCount > 0 && onOpenPendingQuestion !== undefined && (
            <Button variant="outline" size="sm" className="axon-touch-target" onClick={onOpenPendingQuestion}>
              <span aria-hidden="true" className="w-1.5 h-1.5 rounded-full bg-gold" />
              待确认 {pendingQuestionCount}
            </Button>
          )}
        </div>
      )}
    </div>
  );
};
