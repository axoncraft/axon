import test from 'node:test';
import assert from 'node:assert/strict';
import { matchMobileShortcut } from '../src/layout/useMobileShortcuts.ts';

test('Cmd/Ctrl 组合快捷键在非组词态准确匹配对应动作', () => {
  assert.equal(
    matchMobileShortcut({ key: 'n', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'new-draft',
  );
  assert.equal(
    matchMobileShortcut({ key: 'b', metaKey: false, ctrlKey: true, altKey: false, shiftKey: false }),
    'toggle-nav',
  );
  assert.equal(
    matchMobileShortcut({ key: 'k', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'open-search',
  );
  assert.equal(
    matchMobileShortcut({ key: 'Escape', metaKey: false, ctrlKey: false, altKey: false, shiftKey: false }),
    'escape',
  );
  assert.equal(
    matchMobileShortcut({ key: '1', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'section-chat',
  );
  assert.equal(
    matchMobileShortcut({ key: '2', metaKey: false, ctrlKey: true, altKey: false, shiftKey: false }),
    'section-goals',
  );
  assert.equal(
    matchMobileShortcut({ key: '3', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'section-memory',
  );
  assert.equal(
    matchMobileShortcut({ key: '4', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'section-usage',
  );
  assert.equal(
    matchMobileShortcut({ key: '5', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'section-automation',
  );
  assert.equal(
    matchMobileShortcut({ key: ',', metaKey: true, ctrlKey: false, altKey: false, shiftKey: false }),
    'section-settings',
  );
});

test('IME 组词态、Alt/Shift 组合与无修饰键不劫持输入', () => {
  assert.equal(
    matchMobileShortcut({
      key: 'n',
      metaKey: true,
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      isComposing: true,
    }),
    null,
  );
  assert.equal(
    matchMobileShortcut({ key: 'n', metaKey: true, ctrlKey: false, altKey: true, shiftKey: false }),
    null,
  );
  assert.equal(
    matchMobileShortcut({ key: 'n', metaKey: true, ctrlKey: false, altKey: false, shiftKey: true }),
    null,
  );
  assert.equal(
    matchMobileShortcut({ key: 'n', metaKey: false, ctrlKey: false, altKey: false, shiftKey: false }),
    null,
  );
});
