import test from 'node:test';
import assert from 'node:assert/strict';
import { createTauriHostBridge, getHostBridge, registerHostBridge } from '@axon/ui-core/hostBridge';
import { isDesktopHost, isNativeHost } from '@axon/ui-core/backend';
import { connectionPairFromQr } from '@axon/ui-core/ipcTunnel';

const HAD_WINDOW = 'window' in globalThis;
const REAL_WINDOW = globalThis.window;

function restoreWindow() {
  if (HAD_WINDOW) globalThis.window = REAL_WINDOW;
  else delete globalThis.window;
}

test('移动端桥接调用配对兑换命令时注入 app 身份并透传参数', async () => {
  const previousBridge = getHostBridge();
  const recorded = [];

  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke: async (cmd, args) => {
        recorded.push({ cmd, args });
        return {
          activeId: 'p1',
          activeLabel: '家里主机',
          mode: 'direct',
          isCloud: true,
          endpoint: 'http://192.168.10.99:3143',
          readOnly: false,
          onboardingVersion: 1,
          needsOnboarding: false,
          notice: null,
          health: { dot: 'done', label: '已连接', detail: '延迟 5 毫秒' },
          backendVersion: '0.0.3',
          latencyMs: 5,
          clockOffsetMs: 0,
          clockVerified: true,
          capsKnown: true,
          capabilities: [],
          superAdmin: false,
          uploadLimitBytes: 67108864,
          plaintextPrivate: true,
          secretStoreAvailable: false,
          secretStoreReason: null,
          profiles: [],
          keyManagementVisible: false,
        };
      },
    },
  };

  try {
    const bridge = createTauriHostBridge('app');
    assert.ok(bridge !== null);
    assert.equal(bridge.kind, 'app');
    registerHostBridge(bridge);
    assert.equal(isNativeHost(), true);
    assert.equal(isDesktopHost(), false);

    const snap = await connectionPairFromQr('axon://pair/v1?payload=abc', 'pixel_7', '测试主机');
    assert.equal(snap.activeId, 'p1');
    assert.equal(recorded.length, 1);
    assert.equal(recorded[0].cmd, 'connection_pair_from_qr');
    // 设备三事实随配对一起上报：未提供时显式传 null，主机端按「未上报」处理。
    assert.deepEqual(recorded[0].args, {
      qrRaw: 'axon://pair/v1?payload=abc',
      deviceName: 'pixel_7',
      profileLabel: '测试主机',
      deviceTag: null,
      deviceModel: null,
    });
  } finally {
    if (previousBridge !== null) registerHostBridge(previousBridge);
    restoreWindow();
  }
});
