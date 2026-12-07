import React, { useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { CheckIcon, ChevronDownIcon, CloseIcon } from '../../icons';
import { modelNameOnly } from '../../conversation/format';
import { REASONING_EFFORTS } from '../../conversation/reasoningEffort';
import { IconButton } from '../ui/controls';
import { Dropdown, MenuItem, MenuLabel } from '../ui/overlays';
import { useFocusTrap } from '../ui/useFocusTrap';

/*
 * 输入坞右下角的模型与推理等级切换器。
 *
 * 两项都是可写的真实配置项：主 Agent 每一轮都会重新读取配置，因此这里的改动
 * 对下一轮立即生效，与 TUI 读的是同一份来源。
 *
 * **菜单只有一份实现**：展开、定位、窗口夹取、Esc、方向键与 Home / End、
 * 收起后把焦点还给触发区，全部由共用浮层 `Dropdown` 承担。此前这里自建了第三套
 * 菜单（自己算锚点、自己挂遮罩、只支持鼠标），键盘用户打不开、也走不出去。
 *
 * 两个清单并排成两列：左边模型、右边推理等级。此前是叠在一列里的两段，档位被
 * 十来个模型项压在最下面，每次改思考强度都得先把菜单滚到底；并排之后两列都完整
 * 可见，展开即选，只剩模型列自己承担滚动。
 *
 * 两列是并列而非联动：推理等级是全局配置项，没有按模型区分的档位表，左列选谁
 * 都改变不了右列的候选，做成联动只是假象。
 */

/** 首字母大写的展示形态；取值本身仍是配置里的原始枚举。 */
function displayEffort(value: string): string {
  return value.length === 0 ? value : value[0].toUpperCase() + value.slice(1);
}

export interface ComposerPickerMenuProps {
  /** 当前主模型。 */
  model: string;
  /** 可选模型清单。 */
  models: string[];
  /** 当前推理等级。 */
  effort: string;
  onModelChange: (value: string) => void;
  onReasoningEffortChange: (value: string) => void;
}

/**
 * 菜单本体：模型与推理等级并排两列，各自独立选择。
 *
 * 单独成组件并导出，是为了让静态渲染能覆盖布局本身：菜单只在 `Dropdown` 展开时
 * 渲染，整块组件的静态输出只有触发区，「档位有没有被压进滚动区」这件事就测不到。
 */
export const ComposerPickerMenu: React.FC<ComposerPickerMenuProps> = ({
  model,
  models,
  effort,
  onModelChange,
  onReasoningEffortChange,
}) => (
  <div className="flex items-stretch gap-1">
    {/* 左列：模型。名称长短不一，列宽定死，菜单宽度才不会随当前模型跳动。 */}
    <div data-column="model" className="flex flex-col w-[220px] min-w-0">
      <MenuLabel>模型</MenuLabel>
      {models.length === 0 ? (
        <span className="block px-2.5 py-1.5 text-meta text-text-tertiary">
          配置里还没有可用模型
        </span>
      ) : (
        /* 滚动只发生在这一列：模型清单会随配置变长，档位固定七项。 */
        <div className="max-h-[224px] overflow-y-auto scroll-visible">
          {models.map((option) => (
            <MenuItem
              key={option}
              selected={option === model}
              onSelect={() => onModelChange(option)}
            >
              {option}
            </MenuItem>
          ))}
        </div>
      )}
    </div>

    <div className="w-hairline self-stretch bg-border-hairline" role="separator" />

    {/* 右列：推理等级。七项定高，整列不滚，展开就是全貌。 */}
    <div data-column="effort" className="flex flex-col w-[124px]">
      <MenuLabel>推理等级</MenuLabel>
      {REASONING_EFFORTS.map((option) => (
        <MenuItem
          key={option}
          selected={option === effort}
          onSelect={() => onReasoningEffortChange(option)}
        >
          {displayEffort(option)}
        </MenuItem>
      ))}
    </div>
  </div>
);

function shouldUseCompactSheet(mobile: boolean): boolean {
  if (!mobile || typeof window === 'undefined') return false;
  if (typeof document !== 'undefined') {
    const { layoutClass, shortViewport } = document.documentElement.dataset;
    if (layoutClass === 'compact' || shortViewport === 'true') return true;
    if (layoutClass === 'medium' || layoutClass === 'expanded') return false;
  }
  return window.innerWidth < 600 || window.innerHeight < 480;
}

export interface ComposerPickerProps {
  /** 当前主模型。 */
  model: string;
  /** 可选模型清单。 */
  models: string[];
  /** 当前推理等级。 */
  effort: string;
  /** 是否处于移动端紧凑触控环境。 */
  mobile?: boolean;
  /** 配置写入期间暂停切换。 */
  configBusy: boolean;
  /** 自动化会话的模型与思考强度由后端锁定，界面不给改。 */
  configLocked: boolean;
  onModelChange: (value: string) => void;
  onReasoningEffortChange: (value: string) => void;
}

export const ComposerPicker: React.FC<ComposerPickerProps> = ({
  model,
  models,
  effort,
  mobile = false,
  configBusy,
  configLocked,
  onModelChange,
  onReasoningEffortChange,
}) => {
  const [sheetOpen, setSheetOpen] = useState(false);
  const [dragOffsetY, setDragOffsetY] = useState(0);
  const [draggingSheet, setDraggingSheet] = useState(false);
  const [useCompactSheet, setUseCompactSheet] = useState<boolean>(() => shouldUseCompactSheet(mobile));
  const dragStartYRef = useRef<number | null>(null);
  const dragOffsetYRef = useRef(0);
  const sheetRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const sync = (): void => {
      const next = shouldUseCompactSheet(mobile);
      setUseCompactSheet(next);
      if (!next) {
        setSheetOpen(false);
      }
    };
    sync();
    if (typeof window === 'undefined') return undefined;
    window.addEventListener('resize', sync);
    const observer =
      typeof MutationObserver !== 'undefined' && typeof document !== 'undefined'
        ? new MutationObserver(sync)
        : null;
    observer?.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-layout-class', 'data-short-viewport'],
    });
    return () => {
      window.removeEventListener('resize', sync);
      observer?.disconnect();
    };
  }, [mobile]);

  useFocusTrap(sheetRef, useCompactSheet && sheetOpen);

  useEffect(() => {
    if (!sheetOpen) {
      setDragOffsetY(0);
      setDraggingSheet(false);
      dragStartYRef.current = null;
      dragOffsetYRef.current = 0;
      return undefined;
    }
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.stopPropagation();
        setSheetOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [sheetOpen]);

  const handleSheetDragStart = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (!event.isPrimary) return;
    if ((event.target as HTMLElement | null)?.closest('button') !== null) return;
    dragStartYRef.current = event.clientY;
    dragOffsetYRef.current = 0;
    setDraggingSheet(true);
    setDragOffsetY(0);
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const handleSheetDragMove = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (dragStartYRef.current === null) return;
    const delta = Math.max(0, event.clientY - dragStartYRef.current);
    dragOffsetYRef.current = delta;
    setDragOffsetY(delta);
  };

  const handleSheetDragEnd = (event: React.PointerEvent<HTMLDivElement>): void => {
    if (dragStartYRef.current === null) return;
    const dismissed =
      dragOffsetYRef.current > 72 || event.clientY - dragStartYRef.current > 72;
    dragStartYRef.current = null;
    dragOffsetYRef.current = 0;
    setDraggingSheet(false);
    setDragOffsetY(0);
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (dismissed) {
      setSheetOpen(false);
    }
  };

  if (useCompactSheet) {
    return (
      <>
        <button
          type="button"
          onClick={() => setSheetOpen(true)}
          disabled={configBusy || configLocked}
          title={configLocked ? '自动化会话的模型和思考强度已固定' : undefined}
          aria-haspopup="dialog"
          aria-expanded={sheetOpen}
          aria-label={`模型与推理等级：${modelNameOnly(model) || '未选择模型'}，${displayEffort(effort)}`}
          className="axon-touch-target max-w-full min-w-0 h-7 pl-2.5 pr-1.5 inline-flex items-center gap-1 rounded-full text-row text-text-secondary transition-colors duration-100 hover:bg-hover hover:text-text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus disabled:cursor-wait disabled:opacity-40"
        >
          <span className="min-w-0 truncate">
            {modelNameOnly(model) || '未选择模型'}
          </span>
          <span className="text-text-tertiary shrink-0">{displayEffort(effort)}</span>
          <ChevronDownIcon size={12} className="text-text-tertiary shrink-0" />
        </button>

        {sheetOpen &&
          typeof document !== 'undefined' &&
          createPortal(
            <div
              style={{ height: 'var(--app-viewport-height, 100dvh)' }}
              className="fixed inset-x-0 top-0 z-[1000] flex items-end justify-center"
            >
              <div
                aria-hidden="true"
                onClick={() => setSheetOpen(false)}
                style={{ height: 'var(--app-viewport-height, 100dvh)' }}
                className="overlay-scrim-in fixed inset-x-0 top-0 bg-scrim"
              />
              <section
                ref={sheetRef}
                role="dialog"
                aria-modal="true"
                aria-label="选择模型与推理等级"
                tabIndex={-1}
                style={{
                  transform: `translateY(${dragOffsetY}px)`,
                  transition: draggingSheet ? 'none' : 'transform 200ms var(--ease-spring-smooth)',
                  maxHeight:
                    'min(82dvh, calc(var(--app-viewport-height, 100dvh) - var(--safe-top) - 16px))',
                  paddingBottom: 'calc(16px + var(--effective-safe-bottom, var(--safe-bottom)))',
                }}
                className="relative z-10 w-full max-w-xl flex flex-col bg-surface rounded-t-[20px] shadow-panel hairline-t border-border-hairline overflow-clip focus:outline-none"
              >
                <div
                  onPointerDown={handleSheetDragStart}
                  onPointerMove={handleSheetDragMove}
                  onPointerUp={handleSheetDragEnd}
                  onPointerCancel={handleSheetDragEnd}
                  className="shrink-0 pt-2.5 pb-2 px-4 flex flex-col gap-2 hairline-b border-border-hairline touch-none"
                >
                  <div className="flex justify-center">
                    <span aria-hidden="true" className="w-9 h-1 rounded-full bg-border-strong" />
                  </div>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-sm font-semibold text-text-primary">模型与推理等级</span>
                    <IconButton
                      label="关闭模型选择器"
                      className="min-w-[44px] min-h-[44px]"
                      onClick={() => setSheetOpen(false)}
                    >
                      <CloseIcon size={16} />
                    </IconButton>
                  </div>
                </div>
                <div className="flex-1 min-h-0 overflow-y-auto px-4 py-3 space-y-4">
                  <div className="space-y-1">
                    <div className="text-micro font-medium text-text-tertiary px-1 pb-1">模型</div>
                    {models.length === 0 ? (
                      <span className="block px-2 py-2 text-meta text-text-tertiary">
                        配置里还没有可用模型
                      </span>
                    ) : (
                      <div className="space-y-1">
                        {models.map((option) => {
                          const selected = option === model;
                          return (
                            <button
                              key={option}
                              type="button"
                              onClick={() => {
                                onModelChange(option);
                                setSheetOpen(false);
                              }}
                              className={`w-full min-h-[44px] px-3 rounded-lg flex items-center justify-between gap-2 text-left text-row transition-transform duration-100 active:scale-[0.985] ${
                                selected
                                  ? 'bg-active font-medium text-text-primary hairline border-border-selected'
                                  : 'text-text-primary hover:bg-hover'
                              }`}
                            >
                              <span className="min-w-0 flex-1 truncate">{option}</span>
                              {selected && (
                                <CheckIcon size={14} className="shrink-0 text-text-link" />
                              )}
                            </button>
                          );
                        })}
                      </div>
                    )}
                  </div>

                  <div className="space-y-1.5">
                    <div className="text-micro font-medium text-text-tertiary px-1">推理等级</div>
                    <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
                      {REASONING_EFFORTS.map((option) => {
                        const selected = option === effort;
                        return (
                          <button
                            key={option}
                            type="button"
                            onClick={() => {
                              onReasoningEffortChange(option);
                              setSheetOpen(false);
                            }}
                            className={`min-h-[44px] px-3 rounded-lg hairline flex items-center justify-center gap-1.5 text-row transition-transform duration-100 active:scale-[0.985] ${
                              selected
                                ? 'bg-active border-border-selected font-medium text-text-primary'
                                : 'bg-surface border-border text-text-secondary hover:bg-hover hover:text-text-primary'
                            }`}
                          >
                            <span>{displayEffort(option)}</span>
                          </button>
                        );
                      })}
                    </div>
                  </div>
                </div>
              </section>
            </div>,
            document.body,
          )}
      </>
    );
  }

  return (
    <Dropdown
      align="end"
      placement="above"
      closeOnSelect
      className="max-w-full min-w-0"
      /*
       * 整块卡片不再自己滚：滚动交给两列各自承担，卡片高度只由最高的一列决定，
       * 向上展开时不会被窗口下缘夹取。
       */
      menuClassName="max-w-[min(420px,calc(100vw-24px))]"
      trigger={({ open, toggle }) => (
        <button
          type="button"
          onClick={toggle}
          disabled={configBusy || configLocked}
          title={configLocked ? '自动化会话的模型和思考强度已固定' : undefined}
          aria-haspopup="menu"
          aria-expanded={open}
          /* 无障碍名称带上当前取值：按钮上的字被读屏器念成名称时，这一句才是完整读数。 */
          aria-label={`模型与推理等级：${modelNameOnly(model) || '未选择模型'}，${displayEffort(effort)}`}
          className="axon-touch-target max-w-full min-w-0 h-7 pl-2.5 pr-1.5 inline-flex items-center gap-1 rounded-full text-row text-text-secondary transition-colors duration-100 hover:bg-hover hover:text-text-primary focus-visible:outline focus-visible:outline-2 focus-visible:outline-focus disabled:cursor-wait disabled:opacity-40"
        >
          <span className={`${mobile ? 'min-w-0' : 'max-w-[220px]'} truncate`}>
            {modelNameOnly(model) || '未选择模型'}
          </span>
          <span className="text-text-tertiary shrink-0">{displayEffort(effort)}</span>
          <ChevronDownIcon
            size={12}
            className={`text-text-tertiary transition-transform duration-150 ${open ? 'rotate-180' : ''}`}
          />
        </button>
      )}
    >
      <ComposerPickerMenu
        model={model}
        models={models}
        effort={effort}
        onModelChange={onModelChange}
        onReasoningEffortChange={onReasoningEffortChange}
      />
    </Dropdown>
  );
};
