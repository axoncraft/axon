/*
 * 语音配置 DTO 与写入入参：与 `[voice]` 段一一对应，安全边界对齐供应商档案。
 *
 * 单独成册的原因有两条：`types.ts` 受 700 行上限约束（tools/check-architecture.py），
 * 而语音配置与模型管理同构，独立成篇更便于对照维护。
 */

/** 语音供应商渠道 DTO：统一双向流式 WebSocket，密钥只以变量名与真实配置状态出现，绝无明文。 */
export interface VoiceChannelDto {
  name: string;
  enabled: boolean;
  protocol: string;
  baseUrl: string;
  apiKeyEnv: string | null;
  apiKeyConfigured: boolean;
  priority: number;
  weight: number;
}

/** 语音产品（模型）DTO。 */
export interface VoiceModelDto {
  name: string;
  channel: string;
  id: string;
  role: string;
  voice: string;
  speechRate: number;
  /** 模型优先级，数值越大越优先。 */
  priority: number;
  /** 同优先级模型的权重。 */
  weight: number;
  /** 火山引擎云端热词表 ID（仅 asr 使用）。 */
  boostingTableId?: string | null;
  /** 火山引擎云端替换纠错表 ID（仅 asr 使用）。 */
  correctTableId?: string | null;
  /** 阿里百炼定制热词 ID（仅 asr 使用）。 */
  vocabularyId?: string | null;
  /** TTS 支持的语气标签清单（仅 tts 使用）。 */
  toneTags?: string[];
}

/** 独立 `[voice]` 段 DTO：读取时附带后端权威候选清单，写回时忽略只读候选。 */
export interface VoiceConfigDto {
  frontModel?: string | null;
  hotWords?: string[];
  uplinkDenoise?: boolean;
  asrCorrection?: boolean;
  endSilenceMs?: number;
  channels: VoiceChannelDto[];
  models: VoiceModelDto[];
  protocols?: string[];
  roles?: string[];
  textModels?: string[];
  defaultModel?: string;
}

/** 语音供应商档案写入入参（不含明文密钥字段）。 */
export interface VoiceChannelInput {
  name: string;
  enabled: boolean;
  protocol: string;
  baseUrl: string;
  apiKeyEnv?: string | null;
  priority: number;
  weight: number;
}

/** 语音产品写入入参（归属由所在供应商统一写入）。 */
export interface VoiceModelInput {
  name: string;
  id: string;
  role: string;
  voice: string;
  speechRate: number;
  priority: number;
  weight: number;
  boostingTableId?: string | null;
  correctTableId?: string | null;
  vocabularyId?: string | null;
  toneTags?: string[];
}
