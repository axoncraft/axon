import React, { useEffect, useId, useState } from 'react';
import { ChevronDownIcon } from '../../icons';
import { Button, NumberInput, Switch, Textarea } from '../ui/controls';
import { FormField, INTERACTIVE_ROW, Panel, Text, ToggleField } from '../ui/surfaces';
import {
  analyzeHotWordsInput,
  DEFAULT_END_SILENCE_MS,
  formatHotWordsInput,
  MAX_END_SILENCE_MS,
  MAX_HOT_WORD_CHARS,
  MAX_HOT_WORDS,
  MIN_END_SILENCE_MS,
  normalizeEndSilenceMs,
} from './voiceOptions';

/*
 * 语音识别设置面板：默认折叠，集中承载智能纠错、深度降噪、停顿断句与自定义热词。
 *
 * 与 `VoiceInputSettings`、`VoiceSettings` 同源消费工作台令牌与共用表单控件，
 * 修改开关与判停阈值即时原子落盘；热词编辑按需显式保存，避免每敲一个字触发写盘。
 */

export interface VoiceRecognitionSettingsProps {
  /** 是否开启轻量模型后处理纠错。 */
  asrCorrection: boolean;
  /** 是否开启服务端本地二次降噪。 */
  uplinkDenoise: boolean;
  /** 句末静音判停窗口（ms）。 */
  endSilenceMs: number;
  /** 已保存的用户自定义热词列表。 */
  hotWords: readonly string[];
  /** 是否处于保存提交中。 */
  busy?: boolean;
  /** 窄屏单列紧凑布局。 */
  compact?: boolean;
  /** 是否默认展开（默认折叠）。 */
  defaultOpen?: boolean;
  /** 原子写回局部语音配置。 */
  onSavePatch: (patch: {
    asrCorrection?: boolean;
    uplinkDenoise?: boolean;
    endSilenceMs?: number;
    hotWords?: string[];
  }) => Promise<void> | void;
}

export const VoiceRecognitionSettings: React.FC<VoiceRecognitionSettingsProps> = ({
  asrCorrection,
  uplinkDenoise,
  endSilenceMs,
  hotWords,
  busy = false,
  compact = false,
  defaultOpen = false,
  onSavePatch,
}) => {
  const [open, setOpen] = useState(defaultOpen);
  const contentId = useId();
  const [hotWordsDraft, setHotWordsDraft] = useState(() => formatHotWordsInput(hotWords));
  const savedHotWords = formatHotWordsInput(hotWords);

  useEffect(() => {
    setHotWordsDraft(savedHotWords);
  }, [savedHotWords]);

  const analysis = analyzeHotWordsInput(hotWordsDraft);
  const parsedDraft = analysis.words;
  const hotWordsDirty = formatHotWordsInput(parsedDraft) !== formatHotWordsInput(hotWords);
  const clampedSilence = normalizeEndSilenceMs(endSilenceMs || DEFAULT_END_SILENCE_MS);
  const issueParts: string[] = [];
  if (analysis.tooLongCount > 0) {
    issueParts.push(`已忽略 ${analysis.tooLongCount} 个超长词（限 ${MAX_HOT_WORD_CHARS} 字）`);
  }
  if (analysis.overflowCount > 0) {
    issueParts.push(`最多 ${MAX_HOT_WORDS} 个，末尾 ${analysis.overflowCount} 个不保存`);
  }

  return (
    <Panel clip>
      <button
        type="button"
        aria-expanded={open}
        aria-controls={contentId}
        onClick={() => setOpen((current) => !current)}
        className={`group w-full flex items-center justify-between gap-3 px-3.5 py-3 text-left cursor-pointer ${INTERACTIVE_ROW} focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus focus-visible:outline-offset-[-2px]`}
      >
        <span className="min-w-0 space-y-0.5 block">
          <Text size="sm" strong className="block">
            语音识别设置
          </Text>
          <Text size="xs" tone="secondary" className="block">
            已自动识别项目术语，可按需微调
          </Text>
        </span>
        <span className="shrink-0 inline-flex items-center gap-1 text-xs text-text-tertiary transition-colors duration-100 group-hover:text-text-primary">
          <span>{open ? '收起' : '展开'}</span>
          <ChevronDownIcon
            size={12}
            className={`transition-transform duration-150 ease-out ${open ? 'rotate-180' : 'rotate-0'}`}
          />
        </span>
      </button>

      {open && (
        <div
          id={contentId}
          className="disclosure-enter hairline-t border-border-hairline px-3.5 pt-3 pb-3.5"
        >
          <div
            className={`space-y-3 border-l-2 border-border ${
              compact ? 'ml-1 pl-3' : 'ml-2 pl-4'
            }`}
          >
            <ToggleField
              label="智能纠错"
              description="自动修正同音字和错别字"
              control={
                <Switch
                  label="智能纠错"
                  checked={asrCorrection}
                  disabled={busy}
                  onChange={(next) => void onSavePatch({ asrCorrection: next })}
                />
              }
            />

            <ToggleField
              label="深度降噪"
              description="嘈杂环境建议开启，日常默认已够用"
              control={
                <Switch
                  label="深度降噪"
                  checked={uplinkDenoise}
                  disabled={busy}
                  onChange={(next) => void onSavePatch({ uplinkDenoise: next })}
                />
              }
            />

            <div
              className={
                compact
                  ? 'flex flex-col gap-2'
                  : 'flex items-center justify-between gap-4'
              }
            >
              <div className="min-w-0 space-y-0.5">
                <Text size="sm" className="block">
                  停顿断句（ms）
                </Text>
                <Text size="xs" tone="secondary" className="block">
                  停顿超过此时长自动断句，默认 1100 ms
                </Text>
              </div>
              <NumberInput
                label="停顿断句"
                value={clampedSilence}
                min={MIN_END_SILENCE_MS}
                max={MAX_END_SILENCE_MS}
                step={100}
                integer
                disabled={busy}
                className={compact ? 'w-full' : 'w-32 shrink-0'}
                onChange={(next) => void onSavePatch({ endSilenceMs: normalizeEndSilenceMs(next) })}
              />
            </div>

            <FormField label="自定义热词">
              <div className="space-y-2">
                <Textarea
                  rows={2}
                  value={hotWordsDraft}
                  disabled={busy}
                  placeholder="例如：Axon, Tauri, Cargo, 知微"
                  onChange={(event) => setHotWordsDraft(event.target.value)}
                />
                <Text size="xs" tone="secondary" className="block">
                  逗号、顿号或换行分隔，最多 {MAX_HOT_WORDS} 个
                </Text>
                {issueParts.length > 0 && (
                  <Text size="xs" tone="warning" className="block">
                    {issueParts.join('；')}
                  </Text>
                )}
                {hotWordsDirty && (
                  <div className="flex items-center justify-end gap-2">
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={busy}
                      onClick={() => setHotWordsDraft(savedHotWords)}
                    >
                      还原
                    </Button>
                    <Button
                      variant="primary"
                      size="sm"
                      disabled={busy}
                      onClick={() => void onSavePatch({ hotWords: parsedDraft })}
                    >
                      保存热词
                    </Button>
                  </div>
                )}
              </div>
            </FormField>
          </div>
        </div>
      )}
    </Panel>
  );
};
