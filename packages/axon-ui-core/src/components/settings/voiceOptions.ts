/*
 * 语音设置页的纯函数与权威默认选项。
 *
 * 抽离成无 React 依赖模块，既保持页面组件精炼，也能在 `npm test` 里直接验证
 * 选项归一化、供应商默认值联动、草稿转换与表单校验口径。
 */

import type {
  VoiceChannelDto,
  VoiceChannelInput,
  VoiceModelDto,
  VoiceModelInput,
} from '../../voiceTypes';

/** 下拉项结构（与 `SelectOption` 兼容，独立定义以避免测试路径耦合 UI 模块）。 */
export interface VoiceSelectOption {
  value: string;
  label: string;
  hint?: string;
}

/** 构造语音前台模型选择器选项（含留空自动回退项与失效值提示）。 */
export function voiceFrontModelOptions(
  current: string | null | undefined,
  textModels: readonly string[] | undefined,
  defaultModel: string | undefined,
): { options: VoiceSelectOption[]; staleCurrent: boolean } {
  const trimmedCurrent = (current ?? '').trim();
  const trimmedDefault = (defaultModel ?? '').trim();
  const available = [...(textModels ?? [])];
  const fallbackLabel =
    trimmedDefault.length > 0 ? `跟随默认（${trimmedDefault}）` : '跟随默认模型';
  const options: VoiceSelectOption[] = [
    { value: '', label: fallbackLabel, hint: '快速响应' },
    ...available.map((name) => ({ value: name, label: name })),
  ];
  const staleCurrent = trimmedCurrent.length > 0 && !available.includes(trimmedCurrent);
  if (staleCurrent) {
    options.push({
      value: trimmedCurrent,
      label: trimmedCurrent,
      hint: '当前不可用',
    });
  }
  return { options, staleCurrent };
}

/** 支持的语音供应商协议清单（一期：火山引擎与阿里百炼）。 */
export const DEFAULT_VOICE_PROTOCOLS = ['volcengine-ark-multimodal', 'dashscope'] as const;
/** 语音能力角色清单（识别与合成）。 */
export const DEFAULT_VOICE_ROLES = ['asr', 'tts'] as const;

interface ProtocolMeta {
  label: string;
  defaultBaseUrl: string;
  defaultApiKeyEnv: string;
  baseUrlHint: string;
}

const PROTOCOL_META: Record<string, ProtocolMeta> = {
  'volcengine-ark-multimodal': {
    label: '火山引擎',
    defaultBaseUrl: 'wss://openspeech.bytedance.com',
    defaultApiKeyEnv: 'ARK_KEY',
    baseUrlHint: '填 wss:// 根域名即可，勿填 https://',
  },
  dashscope: {
    label: '阿里百炼',
    defaultBaseUrl: 'wss://dashscope.aliyuncs.com/api-ws/v1/inference',
    defaultApiKeyEnv: 'DASHSCOPE_API_KEY',
    baseUrlHint: '默认已填好，可按需改为其他 wss:// 地址',
  },
};

const ROLE_LABELS: Record<string, { label: string; hint: string }> = {
  asr: { label: 'ASR 识别', hint: '语音转文字' },
  tts: { label: 'TTS 合成', hint: '文字转语音' },
};

/** 新建语音供应商的初始值（默认填入火山引擎接入基址与密钥变量名）。 */
export const EMPTY_VOICE_CHANNEL: VoiceChannelInput = {
  name: '',
  enabled: true,
  protocol: 'volcengine-ark-multimodal',
  baseUrl: PROTOCOL_META['volcengine-ark-multimodal'].defaultBaseUrl,
  apiKeyEnv: PROTOCOL_META['volcengine-ark-multimodal'].defaultApiKeyEnv,
  priority: 0,
  weight: 1,
};

/** 句末静音判停默认与边界值（ms）。 */
export const DEFAULT_END_SILENCE_MS = 1_100;
export const MIN_END_SILENCE_MS = 400;
export const MAX_END_SILENCE_MS = 3_000;
export const MAX_HOT_WORDS = 200;
export const MAX_HOT_WORD_CHARS = 64;
export const MAX_TONE_TAGS = 32;
export const MAX_TONE_TAG_CHARS = 64;

/** 规范化句末静音判停毫秒数：取整并钳制到 400..=3000 区间，避免向后端 u32 字段提交小数。 */
export function normalizeEndSilenceMs(raw: number): number {
  const rounded = Number.isFinite(raw) ? Math.round(raw) : DEFAULT_END_SILENCE_MS;
  return Math.min(MAX_END_SILENCE_MS, Math.max(MIN_END_SILENCE_MS, rounded));
}

export interface HotWordsAnalysis {
  words: string[];
  tooLongCount: number;
  overflowCount: number;
}

/** 按 Unicode 码点数分析用户输入热词，区分超长项与超额截断项，口径与 Rust `chars().count()` 一致。 */
export function analyzeHotWordsInput(raw: string): HotWordsAnalysis {
  const seen = new Set<string>();
  const words: string[] = [];
  let tooLongCount = 0;
  let overflowCount = 0;
  for (const part of raw.split(/[,，、\r\n]+/)) {
    const trimmed = part.trim();
    const charLen = Array.from(trimmed).length;
    if (charLen === 0) continue;
    if (charLen > MAX_HOT_WORD_CHARS) {
      tooLongCount += 1;
      continue;
    }
    const key = trimmed.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    if (words.length >= MAX_HOT_WORDS) {
      overflowCount += 1;
      continue;
    }
    words.push(trimmed);
  }
  return { words, tooLongCount, overflowCount };
}

/** 解析用户热词输入（支持中英文逗号、顿号、换行分隔，去重且最多 200 条）。 */
export function parseHotWordsInput(raw: string): string[] {
  return analyzeHotWordsInput(raw).words;
}

/** 格式化热词列表为多词展示文本。 */
export function formatHotWordsInput(words?: readonly string[]): string {
  return (words ?? []).join(', ');
}

export interface ToneTagsAnalysis {
  tags: string[];
  tooLongCount: number;
  invalidCount: number;
  overflowCount: number;
}

const TAG_BRACKETS = new Set(['[', ']', '【', '】']);

function hasTagBracket(text: string): boolean {
  return Array.from(text).some((ch) => TAG_BRACKETS.has(ch));
}

function stripOuterTagBrackets(tag: string): { open: string; inner: string; close: string } | null {
  const trimmed = tag.trim();
  const chars = Array.from(trimmed);
  if (trimmed.startsWith('[') && trimmed.endsWith(']') && chars.length >= 2) {
    return { open: '[', inner: trimmed.slice(1, -1).trim(), close: ']' };
  }
  if (trimmed.startsWith('【') && trimmed.endsWith('】') && chars.length >= 2) {
    return { open: '【', inner: trimmed.slice(1, -1).trim(), close: '】' };
  }
  return null;
}

/** 解析单条 TTS 语气标签（支持 `[sad]：悲伤`、`sad: 悲伤` 或裸标签 `开心`）；非法返回 null。 */
export function parseToneTagEntry(raw: string): { tag: string; meaning: string | null } | null {
  const trimmed = raw.trim();
  if (trimmed.length === 0) return null;
  if (
    Array.from(trimmed).some((ch) => {
      const code = ch.codePointAt(0) ?? 0;
      return ch === '|' || code < 0x20 || code === 0x7f;
    })
  ) {
    return null;
  }

  const colonIdx = trimmed.search(/[：:]/);
  let rawTag = trimmed;
  let rawMeaning: string | null = null;
  if (colonIdx >= 0) {
    rawTag = trimmed.slice(0, colonIdx).trim();
    const tail = trimmed.slice(colonIdx + 1).trim();
    rawMeaning = tail.length > 0 ? tail : null;
  }
  if (rawTag.length === 0) return null;

  let normalizedTag = rawTag;
  if (hasTagBracket(rawTag)) {
    const outer = stripOuterTagBrackets(rawTag);
    if (!outer || outer.inner.length === 0 || hasTagBracket(outer.inner)) {
      return null;
    }
    normalizedTag = `${outer.open}${outer.inner}${outer.close}`;
  }

  if (rawMeaning !== null && hasTagBracket(rawMeaning)) {
    return null;
  }

  return { tag: normalizedTag, meaning: rawMeaning };
}

/** 生成语气标签的大小写无关去重键（剥除最外层成对 `[]`/`【】` 并转小写）。 */
export function toneTagLookupKey(tag: string): string {
  const outer = stripOuterTagBrackets(tag);
  return (outer ? outer.inner : tag.trim()).toLowerCase();
}

/** 按逗号、顿号、换行及「空白后紧跟左方括号」切分语气标签输入，支持 `[sad]：悲伤 [amazed]：惊叹`。 */
export function splitToneTagsInput(raw: string): string[] {
  const out: string[] = [];
  for (const segment of raw.split(/[,，、\r\n]+/)) {
    const trimmed = segment.trim();
    if (trimmed.length === 0) continue;
    let start = 0;
    let sawWsAfterToken = false;
    for (let idx = 0; idx < trimmed.length; idx += 1) {
      const ch = trimmed[idx];
      if (ch === ' ' || ch === '\t' || ch === '\u3000') {
        if (trimmed.slice(start, idx).trim().length > 0) {
          sawWsAfterToken = true;
        }
        continue;
      }
      if (sawWsAfterToken && (ch === '[' || ch === '【')) {
        const piece = trimmed.slice(start, idx).trim();
        if (piece.length > 0) out.push(piece);
        start = idx;
      }
      sawWsAfterToken = false;
    }
    const tail = trimmed.slice(start).trim();
    if (tail.length > 0) out.push(tail);
  }
  return out;
}

/** 按 Unicode 码点数分析 TTS 语气标签输入，口径与 Rust `validate_tone_tags` 一致。 */
export function analyzeToneTagsInput(raw: string): ToneTagsAnalysis {
  const seen = new Set<string>();
  const tags: string[] = [];
  let tooLongCount = 0;
  let invalidCount = 0;
  let overflowCount = 0;
  for (const part of splitToneTagsInput(raw)) {
    const trimmed = part.trim();
    const chars = Array.from(trimmed);
    if (chars.length === 0) continue;
    if (chars.length > MAX_TONE_TAG_CHARS) {
      tooLongCount += 1;
      continue;
    }
    const parsed = parseToneTagEntry(trimmed);
    if (!parsed) {
      invalidCount += 1;
      continue;
    }
    const normalized = parsed.meaning ? `${parsed.tag}：${parsed.meaning}` : parsed.tag;
    const key = toneTagLookupKey(parsed.tag);
    if (seen.has(key)) continue;
    seen.add(key);
    if (tags.length >= MAX_TONE_TAGS) {
      overflowCount += 1;
      continue;
    }
    tags.push(normalized);
  }
  return { tags, tooLongCount, invalidCount, overflowCount };
}

/** 解析 TTS 语气标签输入（支持中英文逗号、顿号、换行及方括号空格分隔，去重且最多 32 条）。 */
export function parseToneTagsInput(raw: string): string[] {
  return analyzeToneTagsInput(raw).tags;
}

/** 格式化语气标签列表（含「标签：含义」条目时每条一行，纯标签时逗号拼接）。 */
export function formatToneTagsInput(tags?: readonly string[]): string {
  const list = tags ?? [];
  if (list.some((item) => item.includes('：') || item.includes(':'))) {
    return list.join('\n');
  }
  return list.join(', ');
}

/** 按供应商给出的 TTS 语气标签占位提示。 */
export function voiceToneTagsPlaceholder(protocol: string): string {
  if (protocol === 'dashscope') {
    return '如 [sad]：悲伤，[amazed]：惊叹，[cheerful]：轻快愉悦';
  }
  if (protocol === 'volcengine-ark-multimodal') {
    return '如 [happy]：开心愉悦，[gentle]：温柔亲切，[sad]：悲伤';
  }
  return '如 [sad]：悲伤，[amazed]：惊叹';
}

/** 新建语音产品的初始值。 */
export const EMPTY_VOICE_MODEL: VoiceModelInput = {
  name: '',
  id: '',
  role: 'tts',
  voice: '',
  speechRate: 0,
  priority: 0,
  weight: 1,
  boostingTableId: null,
  correctTableId: null,
  vocabularyId: null,
  toneTags: [],
};

/** 合并权威候选与当前已存值，避免下拉受控值失配。 */
function mergeValues(
  primary: readonly string[] | undefined,
  fallback: readonly string[],
  current?: string,
): string[] {
  const base = primary !== undefined && primary.length > 0 ? [...primary] : [...fallback];
  if (current !== undefined && current.trim().length > 0 && !base.includes(current)) {
    base.push(current);
  }
  return base;
}

/** 供应商中文名（用于卡片标签）。 */
export function voiceProtocolLabel(protocol: string): string {
  return PROTOCOL_META[protocol]?.label ?? protocol;
}

/** 构造供应商协议选项。 */
export function voiceProtocolOptions(
  protocols?: readonly string[],
  current?: string,
): VoiceSelectOption[] {
  return mergeValues(protocols, DEFAULT_VOICE_PROTOCOLS, current).map((value) => ({
    value,
    label: PROTOCOL_META[value]?.label ?? value,
    hint: PROTOCOL_META[value] !== undefined ? value : undefined,
  }));
}

/** 构造语音能力角色选项（仅 ASR / TTS）。 */
export function voiceRoleOptions(
  roles?: readonly string[],
  current?: string,
): VoiceSelectOption[] {
  return mergeValues(roles, DEFAULT_VOICE_ROLES, current).map((value) => ({
    value,
    label: ROLE_LABELS[value]?.label ?? value,
    hint: ROLE_LABELS[value]?.hint,
  }));
}

/** 角色中文短标签，用于产品行徽标。 */
export function voiceRoleBadge(role: string): string {
  switch (role) {
    case 'tts':
      return 'TTS';
    case 'asr':
      return 'ASR';
    default:
      return role.length > 0 ? role : '未设置';
  }
}

/** 切换供应商协议时，仅在地址与密钥变量仍为空或上一家默认值时自动联动更新。 */
export function applyVoiceProtocolDefaults(
  current: VoiceChannelInput,
  nextProtocol: string,
): VoiceChannelInput {
  const prevMeta = PROTOCOL_META[current.protocol];
  const nextMeta = PROTOCOL_META[nextProtocol];
  const currentUrl = current.baseUrl.trim();
  const currentEnv = (current.apiKeyEnv ?? '').trim();

  const shouldReplaceUrl =
    currentUrl.length === 0 || (prevMeta !== undefined && currentUrl === prevMeta.defaultBaseUrl);
  const shouldReplaceEnv =
    currentEnv.length === 0 ||
    (prevMeta !== undefined && currentEnv === prevMeta.defaultApiKeyEnv);

  return {
    ...current,
    protocol: nextProtocol,
    baseUrl: shouldReplaceUrl && nextMeta !== undefined ? nextMeta.defaultBaseUrl : current.baseUrl,
    apiKeyEnv:
      shouldReplaceEnv && nextMeta !== undefined ? nextMeta.defaultApiKeyEnv : current.apiKeyEnv,
  };
}

/** 按协议给出的密钥变量名占位提示。 */
export function apiKeyEnvPlaceholder(protocol: string): string {
  const meta = PROTOCOL_META[protocol];
  return meta !== undefined ? `例如 ${meta.defaultApiKeyEnv}` : '例如 VOICE_API_KEY';
}

/** 按协议给出的接口地址占位提示。 */
export function baseUrlPlaceholder(protocol: string): string {
  return PROTOCOL_META[protocol]?.defaultBaseUrl ?? 'wss://example.com/voice';
}

/** 按协议给出的接口地址辅助说明。 */
export function voiceBaseUrlHint(protocol: string): string | undefined {
  return PROTOCOL_META[protocol]?.baseUrlHint;
}

/** 按供应商与能力角色给出的产品 ID / Resource-Id 占位提示。 */
export function voiceModelIdPlaceholder(protocol: string, role: string): string {
  if (protocol === 'volcengine-ark-multimodal') {
    return role === 'asr'
      ? '如 volc.seedasr.sauc.duration 或 doubao-seed-asr-2.0'
      : '如 seed-tts-2.0 或 doubao-seed-tts-2.0';
  }
  if (protocol === 'dashscope') {
    return role === 'asr'
      ? '如 qwen-audio-3.1-asr-flash-streaming'
      : '如 qwen-audio-3.1-tts-plus';
  }
  return '产品 ID 或 Resource-Id';
}

/** 按供应商给出的音色占位提示（仅 TTS 使用）。 */
export function voiceSpeakerPlaceholder(protocol: string): string {
  if (protocol === 'volcengine-ark-multimodal') {
    return '如 zh_female_cancan_uranus_bigtts 或 zh_female_shuangkuaisisi_uranus_bigtts';
  }
  if (protocol === 'dashscope') {
    return '如 longanlingxin_v3.1 或 longanfengyue_v3.1';
  }
  return '官方音色 ID';
}

/** 把已登记语音供应商转为可编辑草稿。 */
export function toVoiceChannelInput(channel: VoiceChannelDto): VoiceChannelInput {
  return {
    name: channel.name,
    enabled: channel.enabled,
    protocol: channel.protocol,
    baseUrl: channel.baseUrl,
    apiKeyEnv: channel.apiKeyEnv ?? '',
    priority: channel.priority,
    weight: Math.max(1, channel.weight),
  };
}

/** 把已登记语音产品转为可编辑草稿。 */
export function toVoiceModelInput(model: VoiceModelDto): VoiceModelInput {
  return {
    name: model.name,
    id: model.id,
    role: model.role,
    voice: model.voice,
    speechRate: model.speechRate,
    priority: model.priority,
    weight: Math.max(1, model.weight),
    boostingTableId: model.boostingTableId ?? null,
    correctTableId: model.correctTableId ?? null,
    vocabularyId: model.vocabularyId ?? null,
    toneTags: model.role === 'tts' ? (model.toneTags ?? []) : [],
  };
}

/** 判断 URL 是否具备受支持的 WebSocket 协议前缀。 */
function hasSupportedWsScheme(raw: string): boolean {
  return raw.startsWith('ws://') || raw.startsWith('wss://');
}

/**
 * 提交前即时校验供应商与名下产品草稿。
 *
 * 返回首条可读中文错误；通过时返回 null。后端依然做权威校验，
 * 这里只是把常见拼写与必填疏漏拦在本地，让提示即时落在当前卡片内。
 */
export function validateVoiceChannelDraft(
  channel: VoiceChannelInput,
  models: readonly VoiceModelInput[],
  otherChannelNames: readonly string[],
  otherModelNames: readonly string[],
): string | null {
  const channelName = channel.name.trim();
  if (channelName.length === 0) {
    return '请填写供应商名称';
  }
  if (otherChannelNames.includes(channelName)) {
    return `语音供应商名称重复：${channelName}`;
  }
  if (!DEFAULT_VOICE_PROTOCOLS.includes(channel.protocol.trim() as (typeof DEFAULT_VOICE_PROTOCOLS)[number])) {
    return `暂不支持该语音供应商协议：${channel.protocol}`;
  }
  const baseUrl = channel.baseUrl.trim();
  if (baseUrl.length === 0) {
    return '请填写 WebSocket 地址';
  }
  if (!hasSupportedWsScheme(baseUrl)) {
    return 'WebSocket 地址必须以 ws:// 或 wss:// 开头';
  }

  const seenModels = new Set<string>();
  for (let index = 0; index < models.length; index += 1) {
    const model = models[index];
    const order = index + 1;
    const modelName = model.name.trim();
    if (modelName.length === 0) {
      return `第 ${order} 条语音产品缺少名称`;
    }
    if (seenModels.has(modelName) || otherModelNames.includes(modelName)) {
      return `语音产品名称重复：${modelName}`;
    }
    seenModels.add(modelName);
    if (model.id.trim().length === 0) {
      return `语音产品 ${modelName} 缺少产品 ID 或 Resource-Id`;
    }
    const role = model.role.trim();
    if (role !== 'asr' && role !== 'tts') {
      return `语音产品 ${modelName} 的能力类型只能是 asr 或 tts`;
    }
    if (role === 'tts' && model.voice.trim().length === 0) {
      return `语音合成产品 ${modelName} 必须填写音色`;
    }
    if (role === 'tts' && (model.speechRate < -50 || model.speechRate > 100)) {
      return `语音产品 ${modelName} 的语速必须在 -50 到 100 之间`;
    }
  }
  return null;
}

function normalizeOptionalId(raw: string | null | undefined): string | null {
  const trimmed = (raw ?? '').trim();
  return trimmed.length > 0 ? trimmed : null;
}

function sanitizeModelTablesForProtocol(
  model: VoiceModelInput,
  protocol: string,
): Pick<VoiceModelInput, 'boostingTableId' | 'correctTableId' | 'vocabularyId'> {
  if (model.role.trim() !== 'asr') {
    return { boostingTableId: null, correctTableId: null, vocabularyId: null };
  }
  const trimmedProtocol = protocol.trim();
  if (trimmedProtocol === 'volcengine-ark-multimodal') {
    return {
      boostingTableId: normalizeOptionalId(model.boostingTableId),
      correctTableId: normalizeOptionalId(model.correctTableId),
      vocabularyId: null,
    };
  }
  if (trimmedProtocol === 'dashscope') {
    return {
      boostingTableId: null,
      correctTableId: null,
      vocabularyId: normalizeOptionalId(model.vocabularyId),
    };
  }
  return { boostingTableId: null, correctTableId: null, vocabularyId: null };
}

/** 判断某条 ASR 产品是否在当前供应商协议下配有可见表 ID。 */
export function hasProtocolAsrTables(model: VoiceModelInput, protocol: string): boolean {
  if (model.role.trim() !== 'asr') return false;
  const trimmedProtocol = protocol.trim();
  if (trimmedProtocol === 'volcengine-ark-multimodal') {
    return Boolean(model.boostingTableId?.trim() || model.correctTableId?.trim());
  }
  if (trimmedProtocol === 'dashscope') {
    return Boolean(model.vocabularyId?.trim());
  }
  return false;
}

/** 切换供应商协议时清理非当前厂商专用的 ASR 表 ID，避免隐藏残留触发校验或锁死展开区。 */
export function stripForeignVoiceModelTables(
  models: readonly VoiceModelInput[],
  protocol: string,
): VoiceModelInput[] {
  return models.map((model) => ({
    ...model,
    ...sanitizeModelTablesForProtocol(model, protocol),
  }));
}

/** 规范化提交载荷：修剪空白，空可选字段归为 null，按协议清理非当前厂商表 ID 与无效 TTS 参数。 */
export function normalizeVoiceSubmission(
  channel: VoiceChannelInput,
  models: readonly VoiceModelInput[],
): { channel: VoiceChannelInput; models: VoiceModelInput[] } {
  const apiKeyEnv = (channel.apiKeyEnv ?? '').trim();
  const protocol = channel.protocol.trim();
  return {
    channel: {
      ...channel,
      name: channel.name.trim(),
      protocol,
      baseUrl: channel.baseUrl.trim(),
      apiKeyEnv: apiKeyEnv.length > 0 ? apiKeyEnv : null,
      weight: Math.max(1, Math.round(channel.weight)),
    },
    models: models.map((model) => {
      const role = model.role.trim();
      const isAsr = role === 'asr';
      const normalizedTables = sanitizeModelTablesForProtocol(model, protocol);
      return {
        ...model,
        name: model.name.trim(),
        id: model.id.trim(),
        role,
        voice: isAsr ? '' : model.voice.trim(),
        speechRate: isAsr ? 0 : Math.round(model.speechRate),
        priority: Math.round(model.priority),
        weight: Math.max(1, Math.round(model.weight)),
        ...normalizedTables,
        toneTags: isAsr
          ? []
          : analyzeToneTagsInput((model.toneTags ?? []).join('\n')).tags,
      };
    }),
  };
}

/** 找出引用的供应商已不存在的悬空语音产品。 */
export function findOrphanVoiceModels(
  channels: readonly Pick<VoiceChannelDto, 'name'>[],
  models: readonly VoiceModelDto[],
): VoiceModelDto[] {
  const names = new Set(channels.map((channel) => channel.name));
  return models.filter((model) => !names.has(model.channel));
}

/** 一次性剔除全部悬空语音产品，保留所属供应商仍存在的条目（规避多孤儿逐条删校验死锁）。 */
export function stripAllOrphanVoiceModels(
  channels: readonly Pick<VoiceChannelDto, 'name'>[],
  models: readonly VoiceModelDto[],
): VoiceModelDto[] {
  const names = new Set(channels.map((channel) => channel.name));
  return models.filter((model) => names.has(model.channel));
}
