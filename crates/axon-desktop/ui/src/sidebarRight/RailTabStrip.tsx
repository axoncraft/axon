import React from 'react';
import {
  CloseIcon,
  CodeIcon,
  ExitFullscreenIcon,
  FileIcon,
  FolderIcon,
  FullscreenIcon,
  PanelRightIcon,
  PlusIcon,
  SplitIcon,
  TerminalIcon,
} from '@axon/ui-core/icons';
import {
  ContextMenu,
  useContextMenu,
  type ContextMenuItem,
} from '@axon/ui-core/components/ui/ContextMenu';
import { FileTypeIcon } from '@axon/ui-core/components/conversation/fileIcons';
import { CompassIcon } from './guideArtwork';
import { addressPath } from './registry';
import type { RailPane, RailTab } from './model';

/*
 * 右侧栏的 tab 条。
 *
 * 一格一条 tab 条：胶囊、关闭、添加控件与分栏控件从左到右排，面板控件压在
 * 最后一格的末端，因此 tab 条本身就是面板的上边，不再单独画标题行。
 *
 * 胶囊在可用宽度不足时先收缩（80 至 170px），长标题由右侧渐变遮罩收尾，
 * 保证关闭按钮不会被横向滚动容器裁掉；到最小宽度后滚动容器才接管横向滚动。
 */

/** tab 图标：统一 14px，且一律吃 currentColor。 */
const TabGlyph: React.FC<{ tab: RailTab }> = ({ tab }) => {
  if (tab.kind === 'guide') return <CompassIcon size={14} className="shrink-0" />;
  if (tab.kind === 'terminal') return <TerminalIcon size={14} className="shrink-0" />;
  // 文件夹只用一种单色图形：与侧栏工作区行同一个轮廓，不在这里另换一套琥珀色。
  if (tab.kind === 'files') return <FolderIcon size={14} className="shrink-0" />;
  if (tab.kind === 'changes') return <CodeIcon size={14} className="shrink-0" />;
  const path = tab.address === null ? null : addressPath(tab.address);
  if (path === null) return <FileIcon size={14} className="shrink-0" />;
  return <FileTypeIcon path={path} size={14} className="shrink-0" />;
};

export interface RailTabStripProps {
  pane: RailPane;
  /** 是否是最后一格：面板控件只画在这里。 */
  last: boolean;
  /** 当前格数：单格给分栏，双格给并栏。 */
  paneCount: number;
  dragging: boolean;
  /** 当前宽度是否放得下两格；放不下时禁用分栏并说明原因。 */
  canSplit: boolean;
  /** 分栏不可用时的原因，同时作为原生提示。 */
  splitHint: string;
  /** 该 tab 能否关闭：独占停靠面的默认页不画关闭入口。 */
  canClose: (tabId: string) => boolean;
  onFocus: (tabId: string) => void;
  onClose: (tabId: string) => void;
  onAdd: () => void;
  onSplit: () => void;
  onDock: () => void;
  onToggleFullscreen: () => void;
  onToggleExpanded: () => void;
}

/*
 * tab 标题的裁切渐隐：不留省略号，在裁切边用遮罩收尾。
 * 溢出判定按既有工作台产品的口径（scrollWidth 比 clientWidth 多出一像素以上即算裁切），
 * 每次提交与元素尺寸变化都重判，因此拖宽面板后遮罩会自己撤掉。
 */
const ClippedTabTitle: React.FC<{ text: string }> = ({ text }) => {
  const ref = React.useRef<HTMLSpanElement>(null);
  const [clipped, setClipped] = React.useState(false);

  React.useLayoutEffect(() => {
    const element = ref.current;
    if (element === null) return undefined;
    const mark = () => setClipped(element.scrollWidth > element.clientWidth + 1);
    mark();
    if (typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver(mark);
    observer.observe(element);
    return () => observer.disconnect();
  }, [text]);

  return (
    <span ref={ref} className="tab-title-clip" data-clipped={clipped ? '' : undefined}>
      {text}
    </span>
  );
};

/** tab 条上的图标控件：28px 方块，与工具栏同一档。 */
const StripButton: React.FC<{
  label: string;
  title?: string;
  disabled?: boolean;
  onClick: () => void;
  children: React.ReactNode;
}> = ({ label, title, disabled = false, onClick, children }) => (
  <button
    type="button"
    aria-label={label}
    title={title ?? label}
    disabled={disabled}
    onClick={onClick}
    className="w-7 h-7 shrink-0 inline-flex items-center justify-center rounded-sm text-text-tertiary transition-colors duration-100 hover:bg-hover hover:text-text-primary disabled:cursor-not-allowed disabled:text-text-caption disabled:hover:bg-transparent"
  >
    {children}
  </button>
);

/** 文档 tab 的右键菜单：与输入坞共用同一套 ContextMenu，点击即关闭该文档。 */
export function tabCloseMenuItems(onClose: () => void): ContextMenuItem[] {
  return [{ label: '关闭', action: onClose }];
}

export const RailTabStrip: React.FC<RailTabStripProps> = ({
  pane,
  last,
  paneCount,
  dragging,
  canSplit,
  splitHint,
  canClose,
  onFocus,
  onClose,
  onAdd,
  onSplit,
  onDock,
  onToggleFullscreen,
  onToggleExpanded,
}) => {
  /*
   * 新增控件是「回到引导页」的路：这一格已经有引导页时它就没有意义，
   * 因此按既有工作台产品的口径只在没有引导页时画出来。
   */
  const showAdd = !pane.tabs.some((tab) => tab.kind === 'guide');
  const split = paneCount === 1;
  const activeId = pane.activeId;
  const menu = useContextMenu();
  const scrollerRef = React.useRef<HTMLDivElement>(null);
  /*
   * 活动 tab 的关闭按钮必须随活动项一起可见：窄栏或 tab 较多时滚动容器会横向裁切，
   * 切换活动项与容器尺寸变化后把那一枚胶囊整枚滚进可视区，避免关闭入口藏在栏外。
   */
  React.useLayoutEffect(() => {
    const scroller = scrollerRef.current;
    if (scroller === null || activeId === null) return undefined;
    const keepActiveVisible = () => {
      const chip = scroller.querySelector<HTMLElement>(
        `[data-rail-tab="${CSS.escape(activeId)}"]`,
      );
      if (chip === null) return;
      const view = chip.getBoundingClientRect();
      const box = scroller.getBoundingClientRect();
      if (view.left < box.left) scroller.scrollLeft -= box.left - view.left;
      else if (view.right > box.right) scroller.scrollLeft += view.right - box.right;
    };
    keepActiveVisible();
    if (typeof ResizeObserver === 'undefined') return undefined;
    const observer = new ResizeObserver(keepActiveVisible);
    observer.observe(scroller);
    return () => observer.disconnect();
  }, [activeId, pane.tabs.length]);
  return (
    <div
      data-tauri-drag-region
      style={
        last ? { paddingRight: 'calc(4px + var(--window-controls-inset, 0px))' } : undefined
      }
      className="shrink-0 h-10 flex items-center gap-1 bg-surface-sunken hairline-b border-border-hairline select-none"
    >
      <div ref={scrollerRef} className="flex-1 min-w-0 flex items-center gap-1 overflow-x-auto no-scrollbar pl-2.5">
        {pane.tabs.map((tab, index) => {
          const active = tab.id === pane.activeId;
          const prevActive = index > 0 && pane.tabs[index - 1]?.id === pane.activeId;
          const closable = canClose(tab.id);
          return (
            <React.Fragment key={tab.id}>
              {/* 仅在两个相邻非激活 tab 之间绘制槽内细分隔线；浮起的激活签自带边界，不画多余竖线 */}
              {index > 0 && !active && !prevActive && (
                <span aria-hidden="true" className="shrink-0 self-center w-hairline h-3.5 bg-border" />
              )}
              <div
                data-active={active ? '' : undefined}
                /* 面板的焦点续接按这个标记找还活着的 tab 胶囊。 */
                data-rail-tab={tab.id}
                onContextMenu={
                  closable
                    ? (event) => menu.open(event, tabCloseMenuItems(() => onClose(tab.id)))
                    : undefined
                }
                className={`tab-chip group relative shrink h-7 min-w-[80px] max-w-[170px] flex items-center rounded-sm transition-colors duration-100 ${
                  active ? 'bg-surface shadow-lift hairline border-border' : 'hover:bg-hover'
                }`}
              >
                <button
                  type="button"
                  onClick={() => onFocus(tab.id)}
                  title={tab.title}
                  aria-pressed={active}
                  className={`h-full w-full pl-2.5 inline-flex items-center gap-1.5 text-row transition-colors duration-100 ${
                    closable ? 'pr-7' : 'pr-2.5'
                  } ${active ? 'text-text-primary font-medium' : 'text-text-secondary'}`}
                >
                  <TabGlyph tab={tab} />
                  <ClippedTabTitle text={tab.title} />
                </button>
                {closable && (
                  <button
                    type="button"
                    aria-label={`关闭 ${tab.title}`}
                    title="关闭"
                    onClick={() => onClose(tab.id)}
                    className={`absolute top-1 right-1 w-5 h-5 inline-flex items-center justify-center rounded-xs text-text-tertiary transition-opacity duration-100 hover:text-text-primary ${
                      active ? 'opacity-100' : 'opacity-0 group-hover:opacity-100 focus-visible:opacity-100'
                    }`}
                  >
                    <CloseIcon size={12} />
                  </button>
                )}
              </div>
            </React.Fragment>
          );
        })}
        {showAdd && (
          <button
            type="button"
            aria-label="回到引导页"
            title="回到引导页"
            onClick={onAdd}
            className="shrink-0 h-7 w-7 inline-flex items-center justify-center rounded-sm text-text-secondary transition-colors duration-100 hover:bg-hover hover:text-text-primary"
          >
            <PlusIcon size={14} />
          </button>
        )}
      </div>

      {/* 末格控件簇：单格三枚 28px（92px 含间隙），分栏之后收成两枚，全屏入口隐藏。 */}
      <div className="shrink-0 flex items-center gap-1 pr-1">
        {last && split && (
          <StripButton label="分栏" title={splitHint} disabled={!canSplit} onClick={onSplit}>
            <SplitIcon size={14} />
          </StripButton>
        )}
        {last && !split && (
          <StripButton label="并掉分栏" onClick={onDock}>
            <SplitIcon size={14} />
          </StripButton>
        )}
        {/*
         * 分栏之后只留两枚（并栏 + 收起）：格子变窄时控件比内容还占地方。
         * 全屏态是例外：出口不能跟着藏起来，否则全屏里就再也退不出来了。
         */}
        {last && (!split || dragging) && (
          <StripButton
            label={dragging ? '退出全屏面板' : '全屏面板'}
            title={dragging ? '退出全屏' : '全屏'}
            onClick={onToggleFullscreen}
          >
            {dragging ? <ExitFullscreenIcon size={14} /> : <FullscreenIcon size={14} />}
          </StripButton>
        )}
        {last && (
          <StripButton label="收起面板" onClick={onToggleExpanded}>
            <PanelRightIcon size={14} />
          </StripButton>
        )}
      </div>
      {menu.menu !== null && (
        <ContextMenu
          items={menu.menu.items}
          position={menu.menu.position}
          onClose={menu.close}
        />
      )}
    </div>
  );
};
