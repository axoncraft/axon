import React from 'react';
import { structuredInputBlock } from '../../conversation/references';
import { matchBuiltinCommand } from '../../conversation/builtinCommands';
import { openWebLink } from '../../conversation/openWebLink';
import { ComposerTray } from './ComposerTray';
import { caretLineBoundary, revealCaret } from './composerCaretLine';
import { useComposerKeyHandler } from './composerKeys';
import { createComposerSubmit } from './composerSubmit';
import { FIELD_SIZING_SUPPORTED } from './composerSizing';
import { useConversationActions } from './actions';
import { ComposerWorkingLine, ComposerNotices } from './ComposerStatus';
import { ComposerCandidateLayer } from './ComposerCandidateLayer';
import { ComposerOverlays } from './ComposerOverlays';
import { composerOptionId } from './ComposerCandidates';
import { ComposerActionBar } from './ComposerActionBar';
import { ComposerTextArea } from './ComposerTextArea';
import { ComposerVoiceBar, ComposerVoiceLayer } from './ComposerVoiceLayer';
import { VoiceHoldProgress } from './VoiceHoldProgress';
import { useComposerVoice } from './useComposerVoice';
import { useVoiceDockBridge } from './useVoiceDockBridge';
import { useHoldToTalk } from './useHoldToTalk';
import { useExpiringNotice } from './composerNotice';
import { useComposerAttachments } from './useComposerAttachments';
import { useComposerEditing, type CaretRange } from './useComposerEditing';
import { useComposerLinks } from './useComposerLinks';
import { useInputHistory } from './useInputHistory';
import { useReferenceCompletion } from './useReferenceCompletion';
import { useSkillNames } from '../../conversation/skillCatalog';
import { useSlashCompletion } from './useSlashCompletion';
import { useContextMenu } from '../ui/ContextMenu';
import { ComposerQuestionCard } from './ComposerQuestionCard';
import { useQuestionCard } from './useQuestionCard';
import { McpServerPanel } from './McpServerPanel';
import { FOCUS_COMPOSER_WINDOW_EVENT } from '../../hostBridge';
import { useComposerCommandRun } from './useComposerCommandRun';
import type { InputDockProps } from './inputDockTypes';
import * as DOCK from './inputDockConstants';

export type { InputDockProps } from './inputDockTypes';

/*
 * 悬浮输入坞。
 *
 * 只接入有真实后端来源的能力：多行输入与提交、模型与推理等级、附件、`@` 文件引用
 * 与 `/` 指令。每块能力各有归属：编辑与撤销历史在 useComposerEditing，附件落盘的三条
 * 路径（粘贴、拖放、系统选择器）在 useComposerAttachments，模型与推理等级在
 * ComposerPicker，两组候选在 useReferenceCompletion 与 useSlashCompletion。
 * 本组件只负责把它们摆到位并处理键盘。
 */


export const InputDock: React.FC<InputDockProps> = ({
  workspaceRoot,
  workspaceId = null,
  replyDestination = '',
  sessionId = '',
  voiceTarget,
  voiceCaptionSink,
  voicePhaseSink, voiceMutedSink, voiceStartingSink, voiceControlsSink,
  onHoldHaptic,
  enabled,
  busy,
  compact = false,
  hintVisible = false,
  placeholder,
  disabledPlaceholder,
  hint,
  model = '',
  models = [],
  configBusy = false,
  configLocked = false,
  reasoningEffort = null,
  onModelChange,
  onReasoningEffortChange,
  onRunCommand,
  onSubmit,
  error,
  working,
  onInterrupt,
  sessionKey = null,
  readOnly = false,
  activeQuestion = null,
  onAnswerQuestion,
  reopenToken = 0,
  questionError = null,
  onDismissQuestionError,
  mobile = false, enterSubmits,
  onPickAttachment: onPickAttachmentProp,
  voiceStartToken = 0,
  voiceStopToken = 0,
}) => {
  /*
   * 问答占座卡：何时占位、草稿存在哪、外部入口怎么叫回来，与输入和提交无关，
   * 因此整套状态在 useQuestionCard 里。
   */
  const question = useQuestionCard(activeQuestion, reopenToken, sessionKey);

  /*
   * 全局快捷键（Ctrl + Alt + Space）唤回窗口后，App 会把聚焦请求转成一条窗口事件；
   * 输入坞自己在这里接住它并聚焦：只有它知道自己的 textarea 是哪一个。
   */
  const areaRef = React.useRef<HTMLTextAreaElement>(null);
  React.useEffect(() => {
    const focusComposer = () => areaRef.current?.focus();
    window.addEventListener(FOCUS_COMPOSER_WINDOW_EVENT, focusComposer);
    return () => window.removeEventListener(FOCUS_COMPOSER_WINDOW_EVENT, focusComposer);
  }, []);

  /** 光标位置：`@` 与 `/` 两种 token 的判定都依赖它，而 textarea 的值本身不携带光标。 */
  const [caret, setCaret] = React.useState(0);
  /** 程序化写入正文后要落到的光标位置；等 DOM 更新完再应用。 */
  const [pendingCaret, setPendingCaret] = React.useState<number | null>(null);
  /** 输入坞自身的错误（历史写入失败）；附件与拖放的提示在附件控制器里。 */
  const [localError, setLocalError] = React.useState<string | null>(null);
  /*
   * 它是这一次写入没成的回执，不是常驻状态：与同一行上的外部错误同规则，到点自己退场，
   * 否则输入框上方会一直留着一行与当前输入无关的红字。
   */
  useExpiringNotice(localError, () => setLocalError(null));
  /** 正在放大查看的附件图片；为空时不显示浮层。 */
  const [previewing, setPreviewing] = React.useState<string | null>(null);
  /** 会话动作：把附件在右侧栏打开。 */
  const actions = useConversationActions();
  /** 候选菜单的锚点：菜单贴在卡片上沿，与它同宽。 */
  const cardRef = React.useRef<HTMLDivElement>(null);
  const {
    attachments,
    notice,
    dragging,
    notify,
    handlePaste,
    pick,
    remove,
    clear,
    stageLargeText,
    dropHandlers,
  } = useComposerAttachments(sessionKey);
  /*
   * 右键菜单的粘贴要先经过编辑控制器，而链接控制器又依赖编辑控制器的写入，
   * 因此用一个稳定的转发把两边接上：编辑控制器先拿到入口，链接控制器随后挂上。
   */
  const pasteProjection = React.useRef<
    (pasted: string, range: CaretRange) => { text: string; caret: number } | null
  >(() => null);
  const preparePaste = React.useCallback(
    (pasted: string, range: CaretRange) =>
      compact ? null : pasteProjection.current(pasted, range),
    [compact],
  );
  const editing = useComposerEditing({
    areaRef, draftKey: sessionKey, acceptDraftInsert: !compact && enabled,
    onLargeText: stageLargeText,
    onNotice: (text) => notify(text, 'danger'),
    onCaretRequest: setPendingCaret, preparePaste,
  });
  const menu = useContextMenu();
  const text = editing.text;
  /** 连续语音对话控制器：Space 长按 3 秒或点麦克风唤醒，紧凑子代理条不接。 */
  const voice = useComposerVoice({
    enabled: !compact && enabled,
    capabilityPending: !compact && voiceTarget?.capabilityPending === true,
    workspaceId,
    replyDestination,
    sessionId,
    text,
    hasAttachments: attachments.length > 0,
    commit: editing.commit,
    mode: 'conversation',
    readAloud: true,
    ensureSession: voiceTarget?.ensureSession,
    onTurn: voiceTarget?.onTurn,
    model,
    reasoningEffort,
    disableSpaceHold: mobile,
  });

  /*
   * 听写控制器：手机端「按住说话」用它。`mode: 'dictation'` 下网关只做识别不提交，
   * 定稿由控制器自己并进草稿，因此用户拿到的是可编辑、可撤回的文字，而不是已发送消息。
   * 它与连续对话共用同一条语音通道：两路控制器不会同时持有会话，帧只投给活跃的那一路。
   */
  const dictation = useComposerVoice({
    enabled: !compact && enabled && mobile,
    capabilityPending: !compact && voiceTarget?.capabilityPending === true,
    workspaceId,
    replyDestination,
    sessionId,
    text,
    commit: editing.commit,
    mode: 'dictation',
    readAloud: false,
    ensureSession: voiceTarget?.ensureSession,
    maxRecordingMs: DOCK.DICTATION_LIMIT_MS,
    autoStartOnConfirm: false,
    disableSpaceHold: true,
  });
  useVoiceDockBridge({
    partial: voice.partial, phase: voice.phase, muted: voice.muted,
    starting: voice.starting || voice.permission !== null,
    cancel: voice.cancel, start: voice.toggle, interrupt: voice.interrupt,
    toggleMute: voice.toggleMute, commitUtterance: voice.commitUtterance,
    captionSink: voiceCaptionSink, phaseSink: voicePhaseSink,
    mutedSink: voiceMutedSink, startingSink: voiceStartingSink,
    controlsSink: voiceControlsSink, stopToken: voiceStopToken,
  });
  /* 按下即开录、松手转写、上滑放弃；连续对话在跑时不让按住说话抢通道。 */
  const hold = useHoldToTalk({
    enabled: dictation.available && voice.phase === 'idle',
    onStart: () => dictation.toggle(),
    onFinish: () => dictation.finish(),
    onCancel: () => dictation.cancel(),
    onHaptic: onHoldHaptic
      ? (s) => onHoldHaptic(s === 'start' ? 'long_press' : s === 'finish' ? 'confirm' : 'selection')
      : undefined,
  });
  /** 本机指令（`/mcp`）的执行态、回执与清单：按下即转圈，结束换回执与清单。 */
  const command = useComposerCommandRun(onRunCommand, notify);
  /** 链接占位：粘贴时收成短占位符，提交时展开回完整地址。 */
  const links = useComposerLinks({
    text,
    commit: editing.commit,
    requestCaret: setPendingCaret,
    draftKey: sessionKey,
  });
  pasteProjection.current = links.projectPaste;
  /** `@` 文件引用、`/` 指令与输入历史各一个控制器：取数与缓存都不属于渲染。 */
  const references = useReferenceCompletion({ workspaceRoot, text, caret });
  const slash = useSlashCompletion({ text, caret });
  /** 已安装技能名：输入框用它点亮正文里的 `/name`，与候选菜单读同一份清单。 */
  const skillNames = useSkillNames();
  const recall = useInputHistory();
  /*
   * 语音关闭后把焦点还给输入框：仅当窗口仍在前台聚焦时聚焦，避免 blur / 隐藏收麦时抢焦点。
   */
  const voicePhaseRef = React.useRef(voice.phase);
  React.useEffect(() => {
    const before = voicePhaseRef.current;
    voicePhaseRef.current = voice.phase;
    if (
      !mobile &&
      before !== 'idle' &&
      voice.phase === 'idle' &&
      !document.hidden &&
      document.hasFocus()
    ) {
      areaRef.current?.focus();
    }
  }, [mobile, voice.phase]);

  /*
   * 外部入口请求切换连续语音：令牌每次自增触发一次，与麦克风按钮共用同一条 toggle 路径。
   */
  const voiceStartTokenRef = React.useRef(voiceStartToken);
  const voiceToggleRef = React.useRef(voice.toggle);
  voiceToggleRef.current = voice.toggle;
  React.useEffect(() => {
    if (voiceStartToken === voiceStartTokenRef.current) return;
    voiceStartTokenRef.current = voiceStartToken;
    voiceToggleRef.current();
  }, [voiceStartToken]);


  const hasText = text.trim().length > 0;
  /** 有内容待发：运行中也照样成立；那时这条消息进入排队，由后端在安全边界插入。 */
  const hasContent = hasText || attachments.length > 0;
  const sendable = hasContent && enabled && !busy;
  /**
   * 本轮允许被打断。
   *
   * 正文装载期间不能（那段时间一个请求都还没发出），因此它同时是「停止键要不要在」
   * 的总判据：只要在跑且可中断，停止入口就一直在，与输入框里有没有内容无关。
   */
  const interruptible = working !== null && working.interruptible;
  /**
   * 主按钮让位给中断。
   *
   * 与 TUI 的 Enter/Esc 分工一致：Enter 排队发送，Esc 中断。提交在途时（busy）
   * 必须保持发送按钮，否则「点一下发送」会在回执回来之前变成「点一下中断」。
   * 输入框里有内容时主按钮是发送键，停止入口改由它旁边那枚常驻图标承担：
   * 此前一并让位，边打字边想停手时停止键就消失了。
   */
  const showStop = interruptible && !hasContent && !busy;

  /**
   * 输入法组合中。
   *
   * 拼音串是输入法的中间态，不是用户写下的正文：它一变长就可能多折一行，
   * 输入坞随之长高一行，正文视口就矮一行，贴底跟随再把整块正文顶上去。
   * 组合期间每敲一个键都这样来一次，读起来就是上方正文一直在跳。
   * 因此组合期间不重新量高度（超出的部分由输入框自己滚动），确认之后再量一次。
   */
  const [composing, setComposing] = React.useState(false);

  /**
   * 正文变高时把输入框一起撑开，最多撑到 MAX_ROWS 行。
   *
   * 先归零再按 scrollHeight 设定：不归零的话高度只增不减，删掉几行之后
   * 输入框会留着一块空白。
   */
  const resize = React.useCallback(() => {
    // 引擎支持 field-sizing 时高度完全由 CSS 决定：这里连读都不读，
    // 因此打字换行全程零强制同步回流。
    if (FIELD_SIZING_SUPPORTED) return;
    const area = areaRef.current;
    if (area === null) return;
    area.style.height = 'auto';
    area.style.height = `${Math.min(area.scrollHeight, DOCK.MAX_HEIGHT)}px`;
  }, []);

  React.useEffect(() => {
    if (composing) return;
    resize();
  }, [composing, resize, text]);

  /*
   * 程序化写入正文之后再把光标落到位。
   *
   * 直接在新值写下去之前调 setSelectionRange 只会作用在旧文本上（被夹到旧长度），
   * 因此这里等这一次渲染落地后再设置，并把焦点交回输入框。
   */
  React.useEffect(() => {
    if (pendingCaret === null) return;
    const area = areaRef.current;
    if (area !== null) {
      area.focus();
      area.setSelectionRange(pendingCaret, pendingCaret);
      // 程序化落光标不会让输入框自己滚过去：不补这一下，翻回一条长历史之后
      // 光标就停在框外，肉眼看到的是「光标不见了」。
      revealCaret(area);
      setCaret(pendingCaret);
    }
    setPendingCaret(null);
  }, [pendingCaret]);

  /**
   * 提交或执行指令之后复位输入坞：草稿、附件、候选、输入历史与编辑历史一起回到初值。
   *
   * 高度同时收回一行，否则空输入框会留着上一次撑开的高度。
   */
  const resetComposer = React.useCallback(() => {
    editing.reset();
    clear();
    links.reset();
    references.reset();
    slash.reset();
    recall.reset();
    setCaret(0);
    if (!FIELD_SIZING_SUPPORTED && areaRef.current !== null) {
      areaRef.current.style.height = `${DOCK.LINE_HEIGHT + DOCK.VERTICAL_PADDING}px`;
    }
  }, [editing, clear, links, references, slash, recall]);

  const submit = createComposerSubmit({
    text,
    attachments,
    hasContent,
    busy,
    enabled,
    expandLinks: links.expand,
    buildStructuredInput: (outgoing, paths) =>
      structuredInputBlock(outgoing, references.references, paths),
    runCommand: onRunCommand,
    runLocalCommand: command.run,
    reset: resetComposer,
    recordHistory: (outgoing) => recall.record(outgoing, setLocalError),
    send: onSubmit,
    matchCommand: matchBuiltinCommand,
  });

  /** 采纳一个 `@` 候选项：目录继续下钻，文件结束这一次引用。 */
  const acceptReference = React.useCallback(
    (index: number) => {
      const step = references.accept(index, text);
      if (step === null) return;
      editing.commit(step.text);
      setPendingCaret(step.caret);
    },
    [editing, references, text],
  );
  /** 采纳一条斜杠指令：把指令名写进正文，光标停在名字之后。 */
  const acceptSlash = React.useCallback(
    (index: number) => {
      const step = slash.accept(index, text);
      if (step === null) return;
      editing.commit(step.text);
      setPendingCaret(step.caret);
    },
    [editing, slash, text],
  );

  /**
   * 当前打开的那一组候选。
   *
   * `@` 与 `/` 两段 token 都要求光标之前没有空白，因此同一时刻至多有一组；
   * 键盘与无障碍声明读的是同一份结论，不会出现「界面收起、键盘还在选」。
   */
  const openCandidates =
    references.options.length > 0
      ? {
          listId: DOCK.REFERENCE_LIST_ID,
          isReference: true,
          count: references.options.length,
          index: references.index,
        }
      : slash.open
        ? {
            listId: DOCK.SLASH_LIST_ID,
            isReference: false,
            count: slash.options.length,
            index: slash.index,
          }
        : null;

  /*
   * 键盘约定全部交给 composerKeys 里的接线：撤销/恢复、候选选择、历史翻页与提交
   * 只通过这份上下文往来，组件本身不再持有这些分支。
   */
  const caretPlacement = React.useCallback(
    () => (areaRef.current === null ? null : caretLineBoundary(areaRef.current)),
    [],
  );

  const onKeyDown = useComposerKeyHandler({
    text,
    caret,
    references,
    slash,
    openCandidates,
    undo: editing.undo,
    redo: editing.redo,
    selectAll: editing.selectAll,
    commitText: editing.commit,
    requestCaret: setPendingCaret,
    previousHistory: recall.previous,
    nextHistory: recall.next,
    historyActive: recall.active,
    caretPlacement,
    enterSubmits: enterSubmits ?? !mobile,
    submit,
  });

  const effort = reasoningEffort ?? 'medium';

  // 判定是否占座：处于 pending/extended 且未被用户收起时占座；
  // 由外部入口叫回来的卡片同样占座，挂起中的提问只有这一条路径能回到主展示位。
  const occupiesDock = question.visible;

  return (
    /*
     * 正常流式布局，不再绝对定位：输入坞浮在正文之上时，
     * 滚动中的正文会从输入框背面穿过去，边界感只能靠留白假装。
     */
    <div
      {...dropHandlers}
      className={`relative shrink-0 flex justify-center bg-canvas ${
        mobile ? 'px-2.5 pb-2 pt-1.5' : compact ? 'px-2 pb-2.5 pt-2' : 'px-4 pb-4 pt-3'
      }`}
    >
      <div className="w-full max-w-chat relative">
        {/* 收起走面板内部的 110ms 退场，因此这里必须常驻渲染：条件挂载会让退场无从发生。 */}
        <McpServerPanel servers={command.servers} onClose={command.close} />
        {/* 占座卡：抢占输入坞主展示位；语音激活时保留语音舞台以便随时打断或关闭热麦 */}
        {occupiesDock && activeQuestion ? (
          <>
            {!compact && <ComposerVoiceLayer voice={voice} />}
            {!compact && !mobile && voice.phase !== 'idle' && (
              <div className="mb-2 overflow-hidden rounded-[18px] bg-surface hairline border-border shadow-dock">
                <ComposerVoiceBar voice={voice} />
              </div>
            )}
            <ComposerQuestionCard
              question={activeQuestion}
              busy={busy}
              enterSubmits={enterSubmits ?? !mobile}
              draft={question.draft}
              onDraftChange={question.setDraft}
              onSubmit={(answers) => onAnswerQuestion?.(activeQuestion.callId, answers)}
              onDismiss={question.dismiss}
            />
          </>
        ) : (
          <>
            {!compact && <ComposerVoiceLayer voice={voice} />}
            {!compact && mobile && <ComposerVoiceLayer voice={dictation} />}
            {/* 本机指令的执行态：按下即出现，结束后换成回执与清单。 */}
            {command.label !== null && (
              <ComposerWorkingLine primary={command.label} elapsedMs={command.elapsedMs} queued={0} interruptible={false} />
            )}
            <ComposerNotices error={error} localError={localError} notice={notice} />
            {/* 工作状态行：与 TUI 的 composer dock 同位置同口径，运行期间一直保留。 */}
            {working !== null && (
              <ComposerWorkingLine
                primary={working.primary}
                elapsedMs={working.elapsedMs}
                queued={working.queued}
                interruptible={working.interruptible}
                interruptHint={mobile ? null : undefined}
                mobile={mobile}
              />
            )}
            {/*
              双层同心倒角输入坞（Double-Bezel Architecture）：
              外层采用 3px 极轻透微下沉托槽，运行期间叠加柔和呼吸微光；
              内层是 18px 圆角的纯白浮起核心，聚焦态保持立体投影绝不塌陷。
            */}
            <div className="dock-shell relative p-[3px] rounded-[21px] bg-surface-sunken/45 hairline border-border-hairline">
              {/* 聚焦呼吸贴在托槽边框本身：inset-0 加同心 21px 圆角，既不内缩也不外扩。 */}
              <span
                aria-hidden="true"
                className="dock-focus-frame pointer-events-none absolute inset-0 z-20 rounded-[21px]"
              />
              {(working !== null ||
                command.running !== null ||
                voice.phase !== 'idle' ||
                voice.holdProgress > 0) && (
                <span
                  aria-hidden="true"
                  className={`dock-ambient-glow pointer-events-none absolute inset-0 rounded-[21px] hairline ${
                    voice.phase === 'speaking'
                      ? 'border-ok/50'
                      : voice.phase === 'thinking' || voice.phase === 'interrupted'
                        ? 'border-border-strong'
                        : 'border-focus/55'
                  }`}
                />
              )}
              <div
                ref={cardRef}
                className={`relative overflow-hidden rounded-[18px] bg-surface hairline shadow-dock transition-colors duration-100 ${
                  dragging
                    ? 'border-focus bg-hover'
                    : voice.phase === 'speaking'
                      ? 'border-ok/45'
                      : voice.phase === 'listening' ||
                          voice.phase === 'arming' ||
                          voice.holdProgress > 0
                        ? 'border-focus/60'
                        : voice.phase !== 'idle'
                          ? 'border-border-strong'
                          : 'border-border'
                }`}
              >
                {/* 顶边 3 秒长按蓄力进度轨：与输入坞内卡圆角融为一体。 */}
                {!compact && !mobile && (
                  <VoiceHoldProgress
                    progress={voice.holdProgress}
                    closing={voice.phase !== 'idle'}
                  />
                )}
                {/* 语音声学舞台长在坞内：移动端改由全屏通话舞台与随身微岛承接，不叠加桌面条。 */}
                {!compact && !mobile && <ComposerVoiceBar voice={voice} />}
                {!compact && (links.links.length > 0 || attachments.length > 0) && (
                  <ComposerTray
                    links={links.links}
                    attachments={attachments}
                    attachmentOpen={(attachment) =>
                      attachment.image
                        ? () => setPreviewing(attachment.path)
                        : actions === null
                          ? undefined
                          : () => actions.openFile(attachment.path)
                    }
                    onRemoveAttachment={remove}
                    onOpenLink={(url) => {
                      void openWebLink(url).then((failure) => {
                        if (failure !== null) notify(failure, 'danger');
                      });
                    }}
                    onRemoveLink={links.remove}
                  />
                )}

                <ComposerTextArea
                  areaRef={areaRef}
                  text={text}
                  disabled={!enabled}
                  placeholder={
                    !enabled
                      ? disabledPlaceholder ?? DOCK.PLACEHOLDER_DISABLED
                      : placeholder ?? (occupiesDock ? DOCK.PLACEHOLDER_OCCUPIED : DOCK.PLACEHOLDER_READY)
                  }
                  skillNames={skillNames}
                  linkTokens={links.tokens}
                  height={DOCK.LINE_HEIGHT + DOCK.VERTICAL_PADDING}
                  onChange={editing.onChange}
                  onCaret={setCaret}
                  onPaste={(event) => {
                    if (handlePaste(event) || compact) return;
                    const area = event.currentTarget;
                    const pasted = event.clipboardData.getData('text');
                    if (
                      links.paste(pasted, {
                        start: area.selectionStart,
                        end: area.selectionEnd,
                      })
                    ) {
                      event.preventDefault();
                    }
                  }}
                  onCompositionStart={() => {
                    setComposing(true);
                    editing.onCompositionStart();
                  }}
                  onCompositionEnd={(event) => {
                    setComposing(false);
                    editing.onCompositionEnd(event);
                  }}
                  onKeyDown={onKeyDown}
                  onContextMenu={
                    mobile ? undefined : (event) => menu.open(event, editing.buildMenu())
                  }
                  ariaExpanded={openCandidates !== null}
                  ariaControls={openCandidates?.listId}
                  ariaActiveDescendant={
                    openCandidates === null
                      ? undefined
                      : composerOptionId(openCandidates.listId, openCandidates.index)
                  }
                />

                <ComposerActionBar
                  compact={compact}
                  mobile={mobile}
                  enabled={enabled}
                  readOnly={readOnly}
                  hintVisible={mobile ? false : hintVisible}
                  hintText={hint ?? DOCK.KEYBOARD_HINT}
                  model={model}
                  models={models}
                  effort={effort}
                  configBusy={configBusy}
                  configLocked={configLocked}
                  showStop={showStop}
                  sendable={sendable}
                  busy={busy}
                  commandRunning={command.running !== null}
                  hasContent={hasContent}
                  working={working !== null}
                  voiceAvailable={voice.available}
                  voicePhase={voice.phase}
                  voiceHolding={voice.holdProgress > 0}
                  onToggleVoice={voice.toggle}
                  holdToTalk={
                    mobile && !compact
                      ? { pressing: hold.pressing, armed: hold.armed, handlers: hold.handlers }
                      : undefined
                  }
                  onPickAttachment={() => {
                    if (onPickAttachmentProp !== undefined) {
                      onPickAttachmentProp();
                      return;
                    }
                    setLocalError(null);
                    pick();
                  }}
                  onModelChange={onModelChange}
                  onReasoningEffortChange={onReasoningEffortChange}
                  onInterrupt={onInterrupt}
                  onSubmit={submit}
                />
              </div>
            </div>
            {/*
              候选菜单是贴着卡片上沿的浮层，因此展开与收起都不改卡片版面。
              两种候选互斥，同一时刻只有一组会渲染。
            */}
            <ComposerCandidateLayer
              anchor={cardRef.current}
              slashListId={DOCK.SLASH_LIST_ID}
              referenceListId={DOCK.REFERENCE_LIST_ID}
              slash={slash}
              references={references}
              onAcceptSlash={acceptSlash}
              onAcceptReference={acceptReference}
            />
          </>
        )}
      </div>
      <ComposerOverlays
        mobile={mobile}
        compact={compact}
        menu={menu.menu}
        onCloseMenu={menu.close}
        previewing={previewing}
        onClosePreview={() => setPreviewing(null)}
        questionError={questionError}
        onDismissQuestionError={onDismissQuestionError}
        holdPressing={hold.pressing}
        holdArmed={hold.armed}
        dictationActive={dictation.active}
        dictationPhase={dictation.phase}
        dictationPartial={dictation.partial}
        dictationElapsedMs={dictation.elapsedMs}
        dictationLimitMs={DOCK.DICTATION_LIMIT_MS}
      />
    </div>
  );
};
