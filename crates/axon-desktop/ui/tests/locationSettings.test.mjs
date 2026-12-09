import test from 'node:test';
import assert from 'node:assert/strict';
import { SETTINGS_SECTIONS } from '../../../../packages/axon-ui-core/src/components/settings/settingsSections.ts';
import {
  configDetail,
  configLabel,
  configOptionLabel,
  hasConfigCopy,
} from '../../../../packages/axon-ui-core/src/configCopy.ts';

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
