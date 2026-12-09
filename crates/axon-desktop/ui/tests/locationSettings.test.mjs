import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { SETTINGS_SECTIONS } from '../../../../packages/axon-ui-core/src/components/settings/settingsSections.ts';
import {
  configDetail,
  configLabel,
  configOptionLabel,
  hasConfigCopy,
} from '../../../../packages/axon-ui-core/src/configCopy.ts';
import {
  ensureMobileWebLocationFreshBeforeSubmit,
  invalidateLocationStatusCache,
  prewarmMobileWebLocationStatus,
  withLocationCacheInvalidation,
} from '../../../../packages/axon-ui-core/src/ipcLocation.ts';

test('设置分区导航将「位置」紧随「语音」之后纳入清单', () => {
  const ids = SETTINGS_SECTIONS.map((item) => item.id);
  const voiceIdx = ids.indexOf('voice');
  const locationIdx = ids.indexOf('location');
  assert.ok(voiceIdx >= 0, '必须包含 voice 分区');
  assert.equal(locationIdx, voiceIdx + 1, 'location 分区必须排在 voice 之后');
  assert.equal(SETTINGS_SECTIONS[locationIdx]?.label, '位置');
});

test('四个 [location] 配置项均有中文文案且不含禁用破折号', () => {
  const keys = [
    'location.enabled',
    'location.provider',
    'location.amap_api_key_env',
    'location.tencent_api_key_env',
  ];
  for (const key of keys) {
    assert.equal(hasConfigCopy(key), true, `${key} 必须具备中文文案`);
    const spec = {
      key,
      kind: 'string',
      editable: true,
      description: key,
      setup_module: 'location',
      default_value: '',
      options: [],
      depends_on: [],
    };
    assert.ok(configLabel(spec).length > 0);
    assert.ok(!/[\u2013\u2014]/.test(configLabel(spec)));
    assert.ok(!/[\u2013\u2014]/.test(configDetail(spec)));
  }
  assert.equal(configOptionLabel('location.provider', 'tencent'), '腾讯');
  assert.equal(configOptionLabel('location.provider', 'amap'), '高德');
});

test('ipcLocation 导出缓存失效与提交前有界位置采集函数且能安全短路', async () => {
  assert.equal(typeof invalidateLocationStatusCache, 'function');
  assert.equal(typeof withLocationCacheInvalidation, 'function');
  assert.equal(typeof prewarmMobileWebLocationStatus, 'function');
  assert.equal(typeof ensureMobileWebLocationFreshBeforeSubmit, 'function');

  invalidateLocationStatusCache();
  prewarmMobileWebLocationStatus();
  await ensureMobileWebLocationFreshBeforeSubmit();

  const out = await withLocationCacheInvalidation(Promise.resolve('ok'));
  assert.equal(out, 'ok');
});

test('LocationSettings 为网关和本机提供独立刷新按钮且无禁用破折号', () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const settingsPath = path.resolve(
    here,
    '../../../../packages/axon-ui-core/src/components/settings/LocationSettings.tsx',
  );
  const src = fs.readFileSync(settingsPath, 'utf8');
  assert.ok(src.includes('aria-label="刷新网关位置"'));
  assert.ok(src.includes('aria-label="刷新本机位置"'));
  assert.ok(!/[\u2013\u2014]/.test(src), 'LocationSettings 不应包含 en/em 破折号');
});
