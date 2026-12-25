import type { ConfigKeySpec } from './types';

/*
 * 配置项的中文产品化文案。
 *
 * 桌面端与移动端共用这一份：标签控制在六个汉字以内，说明控制在一行以内，
 * 移动端不展示补充说明也不挂原生悬浮提示（见 `ConfigFieldRow` 的 `hideDetail`），
 * 桌面端把说明作为第二行补充。不出现 name / id / catalog 这类实现词汇。
 */

/** 单个配置项的文案。 */
interface ConfigCopy {
  /** 中文标签。 */
  label: string;
  /** 一行补充说明；不需要补充时省略。 */
  detail?: string;
}

/** 多行长文本输入形态配置。 */
export interface MultilineFieldSpec {
  /** 初始显示行数。 */
  rows: number;
  /** 占位示例文案。 */
  placeholder: string;
  /** 是否使用等宽字体展示地址与网址。 */
  mono?: boolean;
}

/** 与配置项绑定的固定环境变量密钥按钮。 */
export interface ConfigSecretAction {
  /** 写入 `.env` 的目标环境变量名。 */
  envVar: string;
  /** 按钮中文文案。 */
  buttonLabel: string;
}

/** 按配置键登记的文案。 */
const CONFIG_COPY: Record<string, ConfigCopy> = {
  // 通用设置
  'agent.default_model': { label: '主模型', detail: '默认对话模型' },
  'agent.fast_model': { label: '快速模型', detail: '轻量请求使用' },
  'agent.reasoning_effort': { label: '推理强度', detail: '主模型思考深度' },
  'agent.log_level': { label: '日志级别', detail: '日志记录详细度' },
  'agent.max_subagent_threads': { label: '子代理线程', detail: '会话内并发上限' },
  'agent.max_subagent_active_turns': { label: '子代理轮次', detail: '同时运行上限' },
  'agent.primary_turn_max_concurrency': { label: '主轮并发', detail: '多会话同时运行' },
  'agent.post_turn_compact_threshold_percent': { label: '空闲压缩', detail: '回复后自动压缩' },

  // 负载均衡
  'channel_balancer.failure_threshold': { label: '熔断阈值', detail: '连续失败次数' },
  'channel_balancer.cooldown_ms': { label: '熔断冷却', detail: '单位毫秒' },
  'channel_balancer.affinity_ttl_ms': { label: '亲和时长', detail: '单位毫秒' },

  // 记忆
  'memory.embedding.enabled': { label: '向量召回', detail: '关闭时用关键词检索' },
  'memory.embedding.model': { label: '向量模型', detail: '向量召回使用的模型' },

  // 语音
  'voice.front_model': { label: '前台模型', detail: '留空跟随主模型' },

  // 位置
  'location.enabled': { label: '位置感知', detail: '发消息时附带位置' },
  'location.provider': { label: '地图服务', detail: '用于解析街道地址' },
  'location.amap_api_key_env': { label: '高德密钥', detail: '环境变量名' },
  'location.tencent_api_key_env': { label: '腾讯密钥', detail: '环境变量名' },
  'location.tencent_secret_key_env': { label: '腾讯签名密钥', detail: '环境变量名，留空则不签名' },

  // 远控
  'remote.gateway.http_bind': { label: '监听地址', detail: '主机与端口' },
  'remote.tunnel.enabled': { label: '外网穿透', detail: '无需公网可访问' },
  'remote.tunnel.relay_urls': { label: '中继地址', detail: '每行一个' },
  'remote.push.enabled': { label: '离线推送', detail: '离开应用也提醒' },
  'remote.push.relay_url': { label: '转发地址', detail: '苹果安卓推送用' },
  'remote.push.default_privacy_mode': { label: '通知预览', detail: '锁屏是否显示内容' },
};

/** 枚举配置项的中文下拉选项映射：UI 展示中文，写入配置仍保留后端英文枚举。 */
const CONFIG_OPTION_LABELS: Record<string, Record<string, string>> = {
  'agent.reasoning_effort': {
    none: '不开启',
    minimal: '极简',
    low: '较低',
    medium: '适中',
    high: '较高',
    xhigh: '极高',
    max: '最高',
  },
  'agent.log_level': {
    trace: '追踪',
    debug: '调试',
    info: '信息',
    warn: '警告',
    error: '仅错误',
  },
  'remote.push.default_privacy_mode': {
    redacted: '仅提示状态',
    summary: '显示摘要',
  },
  'location.provider': {
    tencent: '腾讯',
    amap: '高德',
  },
};

/** 适合多行输入与纵向拉伸展示的长文本配置项。 */
const CONFIG_MULTILINE_SPECS: Record<string, MultilineFieldSpec> = {
  'remote.tunnel.relay_urls': {
    rows: 3,
    placeholder: 'wss://relay.example.com\n每行一个',
    mono: true,
  },
  'remote.push.relay_url': {
    rows: 2,
    placeholder: 'https://push.example.com',
    mono: true,
  },
};

/** 关联固定环境变量凭据的便捷配置入口。 */
const CONFIG_SECRET_ACTIONS: Record<string, ConfigSecretAction> = {
  'remote.gateway.http_bind': {
    envVar: 'AXON_GATEWAY_API_TOKEN',
    buttonLabel: '配置密钥',
  },
  'remote.push.relay_url': {
    envVar: 'AXON_PUSH_RELAY_TOKEN',
    buttonLabel: '转发密钥',
  },
};

/** 判断配置键是否已登记中文产品化文案。 */
export function hasConfigCopy(key: string): boolean {
  return Object.hasOwn(CONFIG_COPY, key);
}

/** 取枚举选项的中文展示文案；未登记时回落原始枚举值。 */
export function configOptionLabel(key: string, value: string): string {
  return CONFIG_OPTION_LABELS[key]?.[value] ?? value;
}

/** 取多行可拉伸输入配置；非多行字段返回 null。 */
export function configMultilineSpec(key: string): MultilineFieldSpec | null {
  return CONFIG_MULTILINE_SPECS[key] ?? null;
}

/** 取绑定固定环境变量密钥的快捷入口；未绑定时返回 null。 */
export function configSecretAction(key: string): ConfigSecretAction | null {
  return CONFIG_SECRET_ACTIONS[key] ?? null;
}

/** 判断文本里是否含中文。 */
function hasChinese(text: string): boolean {
  return /[\u4e00-\u9fa5]/.test(text);
}

/** 去掉描述里的实现词汇，只保留面向用户的一句中文。 */
function cleanDescription(description: string): string {
  return description
    .replace(/`[^`]*`/g, '')
    .split(/[，,。；;：:（(]/)
    .map((piece) => piece.trim())
    .filter((piece) => piece.length > 0 && hasChinese(piece))
    .join('，');
}

/** 取配置项的中文标签。 */
export function configLabel(spec: ConfigKeySpec): string {
  const copy = CONFIG_COPY[spec.key];
  if (copy !== undefined) return copy.label;
  const cleaned = cleanDescription(spec.description);
  return cleaned.length > 0 ? cleaned : '未命名配置项';
}

/** 取配置项的一行说明；没有可读说明时返回空串。 */
export function configDetail(spec: ConfigKeySpec): string {
  const copy = CONFIG_COPY[spec.key];
  if (copy !== undefined) return copy.detail ?? '';
  return '';
}
