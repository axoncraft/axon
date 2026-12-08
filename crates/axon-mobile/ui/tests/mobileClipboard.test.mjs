import test from 'node:test';
import assert from 'node:assert/strict';
import { createTauriHostBridge, getHostBridge, registerHostBridge } from '@axon/ui-core/hostBridge';
import { clipboardReadText, clipboardWriteText } from '@axon/ui-core/ipc';

const HAD_WINDOW = 'window' in globalThis;
const REAL_WINDOW = globalThis.window;
const NAVIGATOR_DESC = Object.getOwnPropertyDescriptor(globalThis, 'navigator');

function restoreGlobals(previousBridge) {
  registerHostBridge(previousBridge);
  if (HAD_WINDOW) globalThis.window = REAL_WINDOW;
  else delete globalThis.window;
  if (NAVIGATOR_DESC !== undefined) {
    Object.defineProperty(globalThis, 'navigator', NAVIGATOR_DESC);
  } else {
    delete globalThis.navigator;
  }
}

function installHostWindow(invokeImpl) {
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: invokeImpl,
    },
  };
}

function installNavigatorClipboard(clipboardImpl) {
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    writable: true,
    value: { clipboard: clipboardImpl },
  });
}

test('移动宿主原生 clipboard_write_text 成功时直接完成且不触发网页兜底', async () => {
  const previousBridge = getHostBridge();
  const calls = [];
  let webCalled = false;

  installHostWindow(async (cmd, args) => {
    calls.push({ cmd, args });
    return null;
  });
  installNavigatorClipboard({
    writeText: async () => {
      webCalled = true;
    },
  });

  try {
    const bridge = createTauriHostBridge('app');
    assert.ok(bridge !== null);
    registerHostBridge(bridge);

    await clipboardWriteText('ping -n 3 10.99.0.1');
    assert.deepEqual(calls, [
      { cmd: 'clipboard_write_text', args: { text: 'ping -n 3 10.99.0.1' } },
    ]);
    assert.equal(webCalled, false);
  } finally {
    restoreGlobals(previousBridge);
  }
});

test('移动宿主原生 clipboard_write_text 失败时回退到 navigator.clipboard.writeText', async () => {
  const previousBridge = getHostBridge();
  const webWrites = [];

  installHostWindow(async () => {
    throw new Error('当前平台未启用移动端原生剪贴板桥接');
  });
  installNavigatorClipboard({
    writeText: async (text) => {
      webWrites.push(text);
    },
  });

  try {
    const bridge = createTauriHostBridge('app');
    assert.ok(bridge !== null);
    registerHostBridge(bridge);

    await clipboardWriteText('助手回复正文');
    assert.deepEqual(webWrites, ['助手回复正文']);
  } finally {
    restoreGlobals(previousBridge);
  }
});

test('桌面宿主原生 clipboard_write_text 失败时不回退网页剪贴板', async () => {
  const previousBridge = getHostBridge();
  let webCalled = false;

  installHostWindow(async () => {
    throw new Error('写入剪贴板失败：系统剪贴板被占用');
  });
  installNavigatorClipboard({
    writeText: async () => {
      webCalled = true;
    },
  });

  try {
    const bridge = createTauriHostBridge('desktop');
    assert.ok(bridge !== null);
    registerHostBridge(bridge);

    await assert.rejects(
      () => clipboardWriteText('desktop text'),
      /写入剪贴板失败：系统剪贴板被占用/,
    );
    assert.equal(webCalled, false);
  } finally {
    restoreGlobals(previousBridge);
  }
});

test('移动宿主 clipboard_read_text 优先走原生并在失败时回退 navigator.clipboard.readText', async () => {
  const previousBridge = getHostBridge();
  let shouldFailNative = false;

  installHostWindow(async (cmd) => {
    assert.equal(cmd, 'clipboard_read_text');
    if (shouldFailNative) {
      throw new Error('原生读取不可用');
    }
    return 'native-clipboard';
  });
  installNavigatorClipboard({
    readText: async () => 'web-clipboard',
  });

  try {
    const bridge = createTauriHostBridge('app');
    assert.ok(bridge !== null);
    registerHostBridge(bridge);

    assert.equal(await clipboardReadText(), 'native-clipboard');

    shouldFailNative = true;
    assert.equal(await clipboardReadText(), 'web-clipboard');
  } finally {
    restoreGlobals(previousBridge);
  }
});

test('iOS WKWebView 在当前用户手势内同步触发网页剪贴板，不先经过异步原生 IPC', async () => {
  const previousBridge = getHostBridge();
  const order = [];
  const uaDesc = Object.getOwnPropertyDescriptor(globalThis.navigator, 'userAgent');

  installHostWindow(async (cmd) => {
    order.push(`ipc:${cmd}`);
    throw new Error('当前平台未启用移动端原生剪贴板桥接');
  });
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    writable: true,
    value: {
      userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15',
      clipboard: {
        writeText: async (text) => {
          order.push(`web:write:${text}`);
        },
        readText: async () => {
          order.push('web:read');
          return 'ios-text';
        },
      },
    },
  });

  try {
    const bridge = createTauriHostBridge('app');
    registerHostBridge(bridge);

    await clipboardWriteText('iOS gesture preserved');
    assert.deepEqual(order, ['web:write:iOS gesture preserved']);

    assert.equal(await clipboardReadText(), 'ios-text');
    assert.deepEqual(order, ['web:write:iOS gesture preserved', 'web:read']);
  } finally {
    if (uaDesc !== undefined) {
      Object.defineProperty(globalThis.navigator, 'userAgent', uaDesc);
    }
    restoreGlobals(previousBridge);
  }
});

test('非 Android 移动宿主首次探测不支持原生剪贴板后，后续调用直接走网页优先', async () => {
  const previousBridge = getHostBridge();
  let ipcCalls = 0;

  installHostWindow(async () => {
    ipcCalls += 1;
    throw new Error('当前平台未启用移动端原生剪贴板桥接');
  });
  installNavigatorClipboard({
    writeText: async () => {},
  });

  try {
    const bridge = createTauriHostBridge('app');
    registerHostBridge(bridge);

    await clipboardWriteText('first');
    await clipboardWriteText('second');
    assert.equal(ipcCalls, 1, '首次确认桥接未启用后，后续调用不应再跨 IPC 丢手势');
  } finally {
    restoreGlobals(previousBridge);
  }
});
