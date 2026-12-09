import React from 'react';
import test from 'node:test';
import assert from 'node:assert/strict';
import { renderToStaticMarkup } from 'react-dom/server';
import { VoiceModelListEditor } from '../../../../packages/axon-ui-core/src/components/settings/VoiceModelListEditor.tsx';
import { VoiceRecognitionSettings } from '../../../../packages/axon-ui-core/src/components/settings/VoiceRecognitionSettings.tsx';
import {
  analyzeHotWordsInput,
  analyzeToneTagsInput,
  applyVoiceProtocolDefaults,
  EMPTY_VOICE_CHANNEL,
  EMPTY_VOICE_MODEL,
  findOrphanVoiceModels,
  formatHotWordsInput,
  formatToneTagsInput,
  hasProtocolAsrTables,
  normalizeEndSilenceMs,
  normalizeVoiceSubmission,
  parseHotWordsInput,
  parseToneTagsInput,
  stripAllOrphanVoiceModels,
  stripForeignVoiceModelTables,
  toVoiceChannelInput,
  toVoiceModelInput,
  validateVoiceChannelDraft,
  voiceFrontModelOptions,
  voiceModelIdPlaceholder,
  voiceProtocolOptions,
  voiceRoleBadge,
  voiceRoleOptions,
  voiceSpeakerPlaceholder,
  voiceToneTagsPlaceholder,
} from '../../../../packages/axon-ui-core/src/components/settings/voiceOptions.ts';

/*
 * 语音设置页纯逻辑契约：供应商选项与默认值联动、仅 ASR / TTS 角色约束、
 * 纯双向流式 WebSocket 校验与提交归一化。
 */

test('供应商与语音能力候选只包含权威值（火山与百炼、ASR 与 TTS）', () => {
  const protocols = voiceProtocolOptions().map((item) => item.value);
  assert.deepEqual(protocols, ['volcengine-ark-multimodal', 'dashscope']);

  const roles = voiceRoleOptions().map((item) => item.value);
  assert.deepEqual(roles, ['asr', 'tts']);
});

test('切换供应商时仅联动未手改的默认地址与默认密钥变量', () => {
  const bailian = applyVoiceProtocolDefaults(EMPTY_VOICE_CHANNEL, 'dashscope');
  assert.equal(bailian.baseUrl, 'wss://dashscope.aliyuncs.com/api-ws/v1/inference');
  assert.equal(bailian.apiKeyEnv, 'DASHSCOPE_API_KEY');

  const custom = {
    ...EMPTY_VOICE_CHANNEL,
    baseUrl: 'wss://custom.example.invalid/voice',
    apiKeyEnv: 'CUSTOM_KEY',
  };
  const switched = applyVoiceProtocolDefaults(custom, 'dashscope');
  assert.equal(switched.baseUrl, 'wss://custom.example.invalid/voice');
  assert.equal(switched.apiKeyEnv, 'CUSTOM_KEY');
});

test('草稿校验拦住空名、重名、非法协议、非法角色、缺音色与语速越界', () => {
  const baseChannel = {
    ...EMPTY_VOICE_CHANNEL,
    name: 'volcengine',
    protocol: 'volcengine-ark-multimodal',
    baseUrl: 'wss://openspeech.bytedance.com',
  };
  const validTts = {
    ...EMPTY_VOICE_MODEL,
    name: 'doubao-tts',
    id: 'seed-tts-2.0',
    role: 'tts',
    voice: 'zh_female_shuangkuaisisi_uranus_bigtts',
    speechRate: 0,
  };
  const validAsr = {
    ...EMPTY_VOICE_MODEL,
    name: 'doubao-asr',
    id: 'volc.seedasr.sauc.duration',
    role: 'asr',
    voice: '',
    speechRate: 0,
  };

  assert.equal(validateVoiceChannelDraft(baseChannel, [validTts, validAsr], [], []), null);
  assert.match(
    validateVoiceChannelDraft({ ...baseChannel, name: '   ' }, [], [], []) ?? '',
    /名称/,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [], ['volcengine'], []) ?? '',
    /重复/,
  );
  assert.match(
    validateVoiceChannelDraft({ ...baseChannel, protocol: 'openai' }, [], [], []) ?? '',
    /不支持/,
  );
  assert.match(
    validateVoiceChannelDraft({ ...baseChannel, baseUrl: 'https://invalid' }, [], [], []) ?? '',
    /ws:\/\//,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [{ ...validTts, role: 'realtime' }], [], []) ?? '',
    /asr 或 tts/,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [{ ...validTts, voice: '  ' }], [], []) ?? '',
    /音色/,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [{ ...validTts, speechRate: 120 }], [], []) ?? '',
    /-50 到 100/,
  );
});

test('提交归一化修剪空白、清空空可选项并剥离 ASR 残留的 TTS 参数', () => {
  const normalized = normalizeVoiceSubmission(
    {
      ...EMPTY_VOICE_CHANNEL,
      name: '  volcengine  ',
      baseUrl: '  wss://openspeech.bytedance.com  ',
      apiKeyEnv: '   ',
      weight: 0,
    },
    [
      {
        ...EMPTY_VOICE_MODEL,
        name: '  doubao-asr  ',
        id: '  volc.seedasr.sauc.duration  ',
        role: '  asr  ',
        voice: 'stale-voice',
        speechRate: 30,
        weight: 0,
      },
    ],
  );
  assert.equal(normalized.channel.name, 'volcengine');
  assert.equal(normalized.channel.apiKeyEnv, null);
  assert.equal(normalized.channel.weight, 1);
  assert.equal(normalized.models[0].name, 'doubao-asr');
  assert.equal(normalized.models[0].voice, '');
  assert.equal(normalized.models[0].speechRate, 0);
  assert.equal(normalized.models[0].weight, 1);
});

test('DTO 转 Input 保持字段完整并钳制最小权重为 1', () => {
  const channelInput = toVoiceChannelInput({
    name: 'bailian',
    enabled: false,
    protocol: 'dashscope',
    baseUrl: 'wss://dashscope.aliyuncs.com/api-ws/v1/inference',
    apiKeyEnv: null,
    apiKeyConfigured: false,
    priority: 10,
    weight: 0,
  });
  assert.equal(channelInput.apiKeyEnv, '');
  assert.equal(channelInput.weight, 1);

  const modelInput = toVoiceModelInput({
    name: 'qwen-tts',
    channel: 'bailian',
    id: 'qwen-audio-3.1-tts-plus',
    role: 'tts',
    voice: 'Cherry',
    speechRate: 15,
    priority: 5,
    weight: 0,
  });
  assert.equal(modelInput.name, 'qwen-tts');
  assert.equal(modelInput.speechRate, 15);
  assert.equal(modelInput.weight, 1);
});

test('语音前台模型候选项包含跟随默认及失效值保留提示，角色徽标输出短标签', () => {
  const normal = voiceFrontModelOptions('', ['qwen-flash', 'gpt-5.4'], 'gpt-5.4');
  assert.equal(normal.staleCurrent, false);
  assert.equal(normal.options[0].value, '');
  assert.match(normal.options[0].label, /跟随默认.*gpt-5\.4/);
  assert.deepEqual(
    normal.options.slice(1).map((item) => item.value),
    ['qwen-flash', 'gpt-5.4'],
  );
  assert.equal(voiceRoleBadge('asr'), 'ASR');
  assert.equal(voiceRoleBadge('tts'), 'TTS');

  const stale = voiceFrontModelOptions('removed-fast', ['qwen-flash'], 'qwen-flash');
  assert.equal(stale.staleCurrent, true);
  assert.equal(stale.options[stale.options.length - 1].value, 'removed-fast');
  assert.equal(stale.options[stale.options.length - 1].hint, '当前不可用');
});

test('多孤儿语音产品识别与一次性清理保留有效归属条目', () => {
  const channels = [{ name: 'volcengine' }];
  const models = [
    {
      name: 'valid-tts',
      channel: 'volcengine',
      id: 'seed-tts-2.0',
      role: 'tts',
      voice: 'v1',
      speechRate: 0,
      priority: 0,
      weight: 1,
    },
    {
      name: 'orphan-1',
      channel: 'deleted-a',
      id: 'id-1',
      role: 'asr',
      voice: '',
      speechRate: 0,
      priority: 0,
      weight: 1,
    },
    {
      name: 'orphan-2',
      channel: 'deleted-b',
      id: 'id-2',
      role: 'tts',
      voice: 'v2',
      speechRate: 0,
      priority: 0,
      weight: 1,
    },
  ];
  const orphans = findOrphanVoiceModels(channels, models);
  assert.deepEqual(
    orphans.map((m) => m.name),
    ['orphan-1', 'orphan-2'],
  );
  const cleaned = stripAllOrphanVoiceModels(channels, models);
  assert.deepEqual(
    cleaned.map((m) => m.name),
    ['valid-tts'],
  );
});

test('阿里百炼与火山引擎占位提示使用流式型号及当前有效音色标识', () => {
  const dashAsr = voiceModelIdPlaceholder('dashscope', 'asr');
  assert.ok(dashAsr.includes('qwen-audio-3.1-asr-flash-streaming'));
  assert.ok(!dashAsr.includes('filetrans'));

  const dashSpeaker = voiceSpeakerPlaceholder('dashscope');
  assert.ok(dashSpeaker.includes('longanlingxin_v3.1'));
  assert.ok(!dashSpeaker.includes('Cherry'));

  const volcSpeaker = voiceSpeakerPlaceholder('volcengine-ark-multimodal');
  assert.ok(volcSpeaker.includes('zh_female_cancan_uranus_bigtts'));
});

test('热词解析支持中英文逗号、顿号与换行并大小写无关去重，且与后端 64 Unicode 字符口径一致', () => {
  const parsed = parseHotWordsInput('  Axon, axon，Tauri、C、知微\nClippy  ');
  assert.deepEqual(parsed, ['Axon', 'Tauri', 'C', '知微', 'Clippy']);
  assert.equal(formatHotWordsInput(parsed), 'Axon, Tauri, C, 知微, Clippy');

  // 32 个非 BMP 字符（UTF-16 长度 64，Unicode 码点数 32）应允许；65 个字符应计数并忽略。
  const thirtyTwoEmoji = '🚀'.repeat(32);
  const sixtyFiveChars = 'a'.repeat(65);
  const analysis = analyzeHotWordsInput(`${thirtyTwoEmoji}, ${sixtyFiveChars}`);
  assert.deepEqual(analysis.words, [thirtyTwoEmoji]);
  assert.equal(analysis.tooLongCount, 1);
  assert.equal(analysis.overflowCount, 0);
});

test('句末停顿阈值自动取整与钳制，且切换协议会清理异构 ASR 表 ID', () => {
  assert.equal(normalizeEndSilenceMs(1100.5), 1101);
  assert.equal(normalizeEndSilenceMs(100), 400);
  assert.equal(normalizeEndSilenceMs(9999), 3000);

  const volcModel = {
    ...EMPTY_VOICE_MODEL,
    name: 'asr-1',
    id: 'qwen-audio-3.1-asr-flash-streaming',
    role: 'asr',
    boostingTableId: 'boost-1',
    correctTableId: 'correct-2',
    vocabularyId: 'vocab-3',
  };
  assert.equal(hasProtocolAsrTables(volcModel, 'volcengine-ark-multimodal'), true);
  assert.equal(hasProtocolAsrTables(volcModel, 'dashscope'), true);

  const switchedToDashscope = stripForeignVoiceModelTables([volcModel], 'dashscope');
  assert.equal(switchedToDashscope[0].boostingTableId, null);
  assert.equal(switchedToDashscope[0].correctTableId, null);
  assert.equal(switchedToDashscope[0].vocabularyId, 'vocab-3');

  const noDashTable = stripForeignVoiceModelTables(
    [{ ...volcModel, vocabularyId: null }],
    'dashscope',
  );
  assert.equal(hasProtocolAsrTables(noDashTable[0], 'dashscope'), false);

  const submitted = normalizeVoiceSubmission(
    { ...EMPTY_VOICE_CHANNEL, name: 'bailian', protocol: 'dashscope', baseUrl: 'wss://dashscope.aliyuncs.com/api-ws/v1/inference' },
    [volcModel],
  );
  assert.equal(submitted.models[0].boostingTableId, null);
  assert.equal(submitted.models[0].correctTableId, null);
  assert.equal(submitted.models[0].vocabularyId, 'vocab-3');
});

test('VoiceModelListEditor 高级设置默认折叠（即便 priority/weight/热词表为非默认值）', () => {
  const models = [
    {
      ...EMPTY_VOICE_MODEL,
      name: 'doubao-asr',
      id: 'volc.seedasr.sauc.duration',
      role: 'asr',
      priority: 100,
      weight: 2,
      boostingTableId: 'boost-1',
      correctTableId: 'correct-1',
    },
    {
      ...EMPTY_VOICE_MODEL,
      name: 'doubao-tts',
      id: 'seed-tts-2.0',
      role: 'tts',
      voice: 'zh_female_cancan_uranus_bigtts',
      priority: 100,
      weight: 1,
    },
  ];
  const html = renderToStaticMarkup(
    React.createElement(VoiceModelListEditor, {
      protocol: 'volcengine-ark-multimodal',
      models,
      onChange: () => undefined,
    }),
  );

  const advancedButtons =
    html.match(/<button[^>]*aria-expanded="false"[^>]*>[\s\S]*?高级设置<\/button>/g) ?? [];
  assert.equal(advancedButtons.length, 2);
  assert.equal(html.includes('aria-expanded="true"'), false);
  assert.equal(html.includes('优先级'), false);
  assert.equal(html.includes('权重'), false);
  assert.equal(html.includes('热词表 ID'), false);
  assert.equal(html.includes('替换词表 ID'), false);
  assert.equal(html.includes('语气标签'), false);
});

test('TTS 语气标签解析支持「标签：含义」、多分隔符去重与非法符拦截，并在提交时对 ASR 自动剥离', () => {
  const parsedPlain = parseToneTagsInput(' 开心, Happy，happy、温柔\n沉稳, |非法, [tone:x] ');
  assert.deepEqual(parsedPlain, ['开心', 'Happy', '温柔', '沉稳']);
  assert.equal(formatToneTagsInput(parsedPlain), '开心, Happy, 温柔, 沉稳');

  const parsedPairs = parseToneTagsInput('[sad]：悲伤 [amazed]: 惊叹 [SAD]：难过');
  assert.deepEqual(parsedPairs, ['[sad]：悲伤', '[amazed]：惊叹']);
  assert.equal(formatToneTagsInput(parsedPairs), '[sad]：悲伤\n[amazed]：惊叹');

  const analysis = analyzeToneTagsInput(
    `[sad]：悲伤, ${'a'.repeat(65)}, 坏|词, [tone:x], []：空标签, [unclosed`,
  );
  assert.deepEqual(analysis.tags, ['[sad]：悲伤']);
  assert.equal(analysis.tooLongCount, 1);
  assert.equal(analysis.invalidCount, 4);

  assert.ok(voiceToneTagsPlaceholder('volcengine-ark-multimodal').includes('[sad]：悲伤'));
  assert.ok(voiceToneTagsPlaceholder('dashscope').includes('[amazed]：惊叹'));

  const dtoTts = toVoiceModelInput({
    name: 'qwen-tts',
    channel: 'bailian',
    id: 'qwen-audio-3.1-tts-plus',
    role: 'tts',
    voice: 'longanlingxin_v3.1',
    speechRate: 0,
    priority: 0,
    weight: 1,
    toneTags: ['[sad]：悲伤', '[amazed]：惊叹'],
  });
  assert.deepEqual(dtoTts.toneTags, ['[sad]：悲伤', '[amazed]：惊叹']);

  const submitted = normalizeVoiceSubmission(
    { ...EMPTY_VOICE_CHANNEL, name: 'volc', protocol: 'volcengine-ark-multimodal' },
    [
      {
        ...EMPTY_VOICE_MODEL,
        name: 'tts-1',
        id: 'seed-tts-2.0',
        role: 'tts',
        voice: 'v1',
        toneTags: [' [sad]: 悲伤 ', '[SAD]：重复', '[amazed]：惊叹'],
      },
      { ...EMPTY_VOICE_MODEL, name: 'asr-1', id: 'asr', role: 'asr', toneTags: ['[sad]：悲伤'] },
    ],
  );
  assert.deepEqual(submitted.models[0].toneTags, ['[sad]：悲伤', '[amazed]：惊叹']);
  assert.deepEqual(submitted.models[1].toneTags, []);
});

test('VoiceRecognitionSettings 默认折叠且标题为「语音识别设置」', () => {
  for (const compact of [false, true]) {
    const html = renderToStaticMarkup(
      React.createElement(VoiceRecognitionSettings, {
        asrCorrection: true,
        uplinkDenoise: false,
        endSilenceMs: 1100,
        hotWords: [],
        compact,
        onSavePatch: () => undefined,
      }),
    );

    assert.ok(html.includes('语音识别设置'));
    assert.ok(html.includes('已自动识别项目术语，可按需微调'));
    assert.ok(html.includes('aria-expanded="false"'));
    assert.ok(html.includes('展开'));
    assert.equal(html.includes('识别优化'), false);
    assert.equal(html.includes('智能纠错'), false);
    assert.equal(html.includes('深度降噪'), false);
    assert.equal(html.includes('停顿断句（ms）'), false);
    assert.equal(html.includes('自定义热词'), false);
  }
});

test('VoiceRecognitionSettings 展开后文案口语化、设置项缩进分层且兼顾移动端阅读', () => {
  const forbiddenTerms = ['前脑', '双脑', '直投', '服务端', '采集端', '神经降噪', '阈值'];

  for (const compact of [false, true]) {
    const html = renderToStaticMarkup(
      React.createElement(VoiceRecognitionSettings, {
        asrCorrection: true,
        uplinkDenoise: false,
        endSilenceMs: 1100,
        hotWords: [],
        compact,
        defaultOpen: true,
        onSavePatch: () => undefined,
      }),
    );

    assert.ok(html.includes('语音识别设置'));
    assert.ok(html.includes('aria-expanded="true"'));
    assert.ok(html.includes('收起'));
    assert.ok(html.includes('border-l-2 border-border'));
    assert.ok(html.includes(compact ? 'ml-1 pl-3' : 'ml-2 pl-4'));
    assert.ok(html.includes('智能纠错'));
    assert.ok(html.includes('自动修正同音字和错别字'));
    assert.ok(html.includes('深度降噪'));
    assert.ok(html.includes('嘈杂环境建议开启，日常默认已够用'));
    assert.ok(html.includes('停顿断句（ms）'));
    assert.ok(html.includes('停顿超过此时长自动断句，默认 1100 ms'));
    assert.ok(html.includes('自定义热词'));
    assert.ok(html.includes('逗号、顿号或换行分隔，最多 200 个'));

    for (const term of forbiddenTerms) {
      assert.equal(html.includes(term), false, `compact=${compact} 不应包含术语: ${term}`);
    }
  }
});
