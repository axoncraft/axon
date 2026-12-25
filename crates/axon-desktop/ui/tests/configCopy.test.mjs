import test from 'node:test';
import assert from 'node:assert/strict';

import {
  configDetail,
  configLabel,
  configMultilineSpec,
  configOptionLabel,
  configSecretAction,
  hasConfigCopy,
} from '@axon/ui-core/configCopy';
import {
  HIDDEN_SETTINGS_KEYS,
  SETTINGS_SECTIONS,
  filterSectionConfigSpecs,
} from '@axon/ui-core/components/settings/settingsSections';

const REMOVED_KEYS = [
  'channel_balancer.telemetry_persistence_enabled',
  'remote.gateway.api_token_env',
  'remote.gateway.websocket_bind',
  'remote.gateway.auth_keys',
  'remote.gateway.legacy_token_enabled',
  'remote.gateway.mdns_enabled',
  'remote.tunnel.p2p_enabled',
  'remote.tunnel.udp_reflect_addr',
  'remote.push.relay_token_env',
];

const RETAINED_REMOTE_KEYS = [
  'remote.gateway.http_bind',
  'remote.tunnel.enabled',
  'remote.tunnel.relay_urls',
  'remote.push.enabled',
  'remote.push.relay_url',
  'remote.push.default_privacy_mode',
];

const FORBIDDEN_JARGON = [
  'Daemon',
  'Relay',
  'WebSocket',
  'Webhook',
  'APNs',
  'FCM',
  'Bearer',
  'redacted',
  'summary',
];

test('已移除的 9 个配置项不再保留 UI 文案条目', () => {
  for (const key of REMOVED_KEYS) {
    assert.equal(hasConfigCopy(key), false, `${key} 不应继续存在于 CONFIG_COPY`);
  }
});

test('保留的 6 个远控配置项全部具备新手友好的中文标签与说明', () => {
  for (const key of RETAINED_REMOTE_KEYS) {
    assert.equal(hasConfigCopy(key), true, `${key} 必须具备中文文案`);
    const spec = {
      key,
      kind: 'string',
      editable: true,
      description: '',
      setup_module: 'remote',
      default_value: '',
      options: [],
      depends_on: [],
    };
    const label = configLabel(spec);
    const detail = configDetail(spec);
    assert.ok(label.length > 0);
    assert.ok(detail.length > 0);
    for (const term of FORBIDDEN_JARGON) {
      assert.equal(label.includes(term), false, `${key} label 不应包含术语 ${term}`);
      assert.equal(detail.includes(term), false, `${key} detail 不应包含术语 ${term}`);
    }
  }
});

test('主轮并发配置项具备简洁中文标签与说明', () => {
  assert.equal(hasConfigCopy('agent.primary_turn_max_concurrency'), true);
  const spec = {
    key: 'agent.primary_turn_max_concurrency',
    kind: 'unsigned',
    editable: true,
    description: '',
    setup_module: 'agent',
    default_value: '4',
    options: [],
    depends_on: [],
  };
  assert.equal(configLabel(spec), '主轮并发');
  assert.equal(configDetail(spec), '多会话同时运行');
});

test('记忆分区只展示向量开关与模型且文案简短准确，维度键可写但不在 UI 展示', () => {
  const memorySection = SETTINGS_SECTIONS.find((section) => section.id === 'memory');
  assert.ok(memorySection);
  assert.equal(memorySection.label, '记忆');
  assert.ok(memorySection.description.length <= 10);
  assert.equal(HIDDEN_SETTINGS_KEYS.has('memory.embedding.dimension'), true);
  const mockSpecs = [
    'memory.embedding.enabled',
    'memory.embedding.model',
    'memory.embedding.dimension',
    'skills.disabled',
  ].map((key) => ({
    key,
    kind: key.endsWith('.enabled') ? 'bool' : 'string',
    editable: true,
    description: key,
    setup_module: '',
    default_value: '',
    options: [],
    depends_on: [],
  }));
  const visible = filterSectionConfigSpecs(mockSpecs, memorySection);
  assert.deepEqual(visible.map((item) => item.key), [
    'memory.embedding.enabled',
    'memory.embedding.model',
  ]);
  assert.equal(hasConfigCopy('memory.embedding.dimension'), false);
  for (const item of visible) {
    assert.equal(hasConfigCopy(item.key), true, `${item.key} 应具备中文文案`);
    assert.ok(configLabel(item).length <= 6);
    assert.ok(configDetail(item).length <= 10);
  }
});

test('设置下拉枚举项映射为中文展示，未命中时回落原值', () => {
  assert.equal(configOptionLabel('agent.reasoning_effort', 'none'), '不开启');
  assert.equal(configOptionLabel('agent.reasoning_effort', 'medium'), '适中');
  assert.equal(configOptionLabel('agent.reasoning_effort', 'max'), '最高');
  assert.equal(configOptionLabel('agent.log_level', 'trace'), '追踪');
  assert.equal(configOptionLabel('agent.log_level', 'warn'), '警告');
  assert.equal(
    configOptionLabel('remote.push.default_privacy_mode', 'redacted'),
    '仅提示状态',
  );
  assert.equal(configOptionLabel('remote.push.default_privacy_mode', 'summary'), '显示摘要');
  assert.equal(configOptionLabel('unknown.key', 'raw-value'), 'raw-value');
});

test('多行长文本输入与固定凭据快捷按钮正确挂载在对应远控字段上', () => {
  const tunnelRelays = configMultilineSpec('remote.tunnel.relay_urls');
  assert.equal(tunnelRelays?.rows, 3);
  assert.equal(tunnelRelays?.mono, true);

  const pushRelay = configMultilineSpec('remote.push.relay_url');
  assert.equal(pushRelay?.rows, 2);
  assert.equal(configMultilineSpec('remote.gateway.http_bind'), null);

  assert.deepEqual(configSecretAction('remote.gateway.http_bind'), {
    envVar: 'AXON_GATEWAY_API_TOKEN',
    buttonLabel: '配置密钥',
  });
  assert.deepEqual(configSecretAction('remote.push.relay_url'), {
    envVar: 'AXON_PUSH_RELAY_TOKEN',
    buttonLabel: '转发密钥',
  });
  assert.equal(configSecretAction('remote.tunnel.relay_urls'), null);
});

test('远控分区筛选默认隐藏 remote.push.relay_url，其余 5 项保持可见', () => {
  assert.equal(HIDDEN_SETTINGS_KEYS.has('remote.push.relay_url'), true);
  const remoteSection = SETTINGS_SECTIONS.find((section) => section.id === 'remote');
  assert.ok(remoteSection, 'SETTINGS_SECTIONS 必须包含 remote 分区');
  const mockSpecs = RETAINED_REMOTE_KEYS.map((key) => ({
    key,
    kind: key.endsWith('.enabled') ? 'bool' : 'string',
    editable: true,
    description: key,
    setup_module: 'remote',
    default_value: '',
    options: [],
    depends_on: [],
  }));
  const visibleKeys = filterSectionConfigSpecs(mockSpecs, remoteSection).map((item) => item.key);
  assert.deepEqual(visibleKeys, [
    'remote.gateway.http_bind',
    'remote.tunnel.enabled',
    'remote.tunnel.relay_urls',
    'remote.push.enabled',
    'remote.push.default_privacy_mode',
  ]);
  assert.equal(visibleKeys.includes('remote.push.relay_url'), false);
});
