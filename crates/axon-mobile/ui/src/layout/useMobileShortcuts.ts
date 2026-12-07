import { useEffect, useRef } from 'react';
import { isImeComposingKey } from './useViewportInsets';

export type MobileShortcutAction =
  | 'new-draft'
  | 'toggle-nav'
  | 'open-search'
  | 'escape'
  | 'section-chat'
  | 'section-goals'
  | 'section-memory'
  | 'section-usage'
  | 'section-automation'
  | 'section-settings';

export interface ShortcutKeyInput {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  isComposing?: boolean;
}

/**
 * 匹配 iPad 外接键盘与桌面快捷键（WBS 7.1.4）。
 *
 * 中文输入法组词态或伴随 Alt 键时直接让行，不劫持文本输入。
 */
export function matchMobileShortcut(input: ShortcutKeyInput): MobileShortcutAction | null {
  if (input.isComposing === true || input.altKey || input.shiftKey) {
    return null;
  }
  if (!input.metaKey && !input.ctrlKey && input.key === 'Escape') {
    return 'escape';
  }
  const mod = input.metaKey || input.ctrlKey;
  if (!mod) {
    return null;
  }
  switch (input.key.toLowerCase()) {
    case 'n':
      return 'new-draft';
    case 'b':
      return 'toggle-nav';
    case 'k':
      return 'open-search';
    case '1':
      return 'section-chat';
    case '2':
      return 'section-goals';
    case '3':
      return 'section-memory';
    case '4':
      return 'section-usage';
    case '5':
      return 'section-automation';
    case ',':
      return 'section-settings';
    default:
      return null;
  }
}

/** 注册平板与外接键盘快捷键，组词态自动抑制。 */
export function useMobileShortcuts(
  imeComposing: boolean,
  onAction: (action: MobileShortcutAction) => void,
): void {
  const handlerRef = useRef(onAction);
  handlerRef.current = onAction;
  const composingRef = useRef(imeComposing);
  composingRef.current = imeComposing;

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      const action = matchMobileShortcut({
        key: event.key,
        metaKey: event.metaKey,
        ctrlKey: event.ctrlKey,
        altKey: event.altKey,
        shiftKey: event.shiftKey,
        isComposing: composingRef.current || isImeComposingKey(event),
      });
      if (action === null) {
        return;
      }
      event.preventDefault();
      handlerRef.current(action);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);
}
