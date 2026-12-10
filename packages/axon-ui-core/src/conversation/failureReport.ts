/*
 * 失败回执的解读：把 `run_failed` 这类结构化失败说成一张卡片能用的字段。
 *
 * 两个来源都要认：终态载荷里已经整理好的 `failure` 字段（新路径），以及
 * 历史会话里被写进正文的那段 JSON（旧路径）。旧路径的载荷可能被上游按长度截断，
 * 因此解析失败时按字段名就地扫一遍字符串，而不是把半截 JSON 甩给用户。
 */

/** 解读后的失败事实。 */
export interface FailureReport {
  /** 一行结论，取自供应商的脱敏说明。 */
  reason: string;
  /** 失败类别与错误码，用于给结论定性。 */
  category: string;
  code: string;
  /** 供应商与模型；未知时为空串。 */
  provider: string;
  model: string;
  /** 供应商返回的 HTTP 状态码；未知时为 null。 */
  httpStatus: number | null;
  /** 是否可重试。 */
  retryable: boolean;
  /** 渠道尝试次数；未知时为 null。 */
  attemptCount: number | null;
  /** 触发失败的供应商终态事件类型（如 `response.failed`）；未知时为空串。 */
  providerEventType: string;
  /** 供应商或边缘网关返回的请求 ID；未知时为空串。 */
  upstreamRequestId: string;
  /** 供应商原生错误类型（如 `invalid_request_error`）；未知时为空串。 */
  providerErrorType: string;
  /** 供应商指出的问题参数名（如 `reasoning_summary`）；未知时为空串。 */
  providerErrorParam: string;
  /** 失败细分类型（`incomplete` / `invalid_response` 等）；未知时为空串。 */
  failureKind: string;
  /** 协议失败时缺失的字段名；未知时为空串。 */
  missingField: string;
  /** 不完整工具调用在响应中的索引；未知时为 null。 */
  callIndex: number | null;
  /** 原始回执文本；没有结构可展示时为空串。 */
  raw: string;
}

/** 面向用户的标题：按错误码给一句人话，认不出时按类别回落，最后才用通用标题。 */
export function failureHeadline(report: FailureReport): string {
  const code = report.code.toLowerCase();
  // 上游按调用方所在地拒绝服务：真机样本是 Gemini 经中转渠道回的
  // `User location is not supported for the API use.`（status: FAILED_PRECONDITION）。
  // 这类失败与请求内容无关，改渠道或换模型才过得去，因此单独给一句结论。
  if (LOCATION_BLOCKED.test(report.reason)) return '该渠道不支持当前地区';
  if (OVERFLOW_REASON.test(report.reason)) return '上下文超出窗口';
  // 协议与参数类：请求本身没被接受，改协议字段或参数才过得去。
  if (code === 'unknown_field' || code === 'unrecognized_field') return '请求字段不被供应商接受';
  if (code === 'invalid_parameter' || code === 'invalid_request_error') return '请求未被供应商接受';
  if (code === 'unsupported_parameter') return '该供应商不支持请求里的参数';
  // 容量与配额类。
  if (
    code === 'context_overflow' ||
    code === 'context_length_exceeded' ||
    code === 'context_window_exceeded'
  ) {
    return '上下文超出窗口';
  }
  if (code === 'rate_limited' || code === 'rate_limit_exceeded' || code === 'too_many_requests') {
    return '供应商限流';
  }
  if (code === 'insufficient_quota' || code === 'quota_exceeded') return '供应商额度不足';
  // 凭据与权限类。
  if (code === 'unauthorized' || code === 'invalid_api_key' || code === 'authentication_error') {
    return '凭据无效';
  }
  if (code === 'permission_denied' || code === 'forbidden') return '凭据权限不足';
  // 网络与上游类。
  if (code === 'timeout' || code === 'request_timeout') return '供应商响应超时';
  if (code === 'server_error' || code === 'internal_error') return '供应商内部错误';
  if (code === 'invalid_image' || code === 'image_too_small') return '图片不符合供应商要求';
  if (code === 'model_not_found') return '模型不可用';
  if (report.category.toLowerCase() === 'provider_transport') return '供应商请求失败';
  if (report.category.toLowerCase() === 'provider_protocol') return '供应商响应不符合协议';
  if (report.category.toLowerCase() === 'runtime') return '程序执行未完成';
  return '本轮执行未完成';
}

/** 供应商直接回的 `{code, message, data, traceId}` 信封。 */
const PROVIDER_ENVELOPE_KEYS = ['code', 'message'];

/** 上游按地区拒绝服务的文案特征；各家中转渠道都原样透传这句英文。 */
const LOCATION_BLOCKED = /location is not supported|unsupported (?:country|region)|not available in your (?:country|region)/i;

/**
 * 从供应商错误信封解读失败；不是信封时返回 null。
 *
 * 这类回执没有 `failure` 包装层（真机样本：`{"code":"UNKNOWN_FIELD","message":
 * "未知请求字段：reasoning_summary","data":{"field":"reasoning_summary"},
 * "traceId":"trace_..."}`），因此按 `code` + `message` 这一对判形。
 */
function reportFromProviderEnvelope(payload: Record<string, unknown>, raw: string): FailureReport | null {
  if (!PROVIDER_ENVELOPE_KEYS.every((key) => typeof payload[key] === 'string')) return null;
  const code = stringOf(payload.code);
  const message = stringOf(payload.message);
  if (code.length === 0 && message.length === 0) return null;
  return {
    reason: message.length > 0 ? message : code,
    category: stringOf(payload.category),
    code,
    provider: stringOf(payload.provider),
    model: stringOf(payload.model),
    httpStatus: numberOrNull(payload.httpStatus) ?? numberOrNull(payload.status),
    retryable: payload.retryable === true,
    attemptCount: numberOrNull(payload.attemptCount),
    providerEventType: stringOf(payload.providerEventType),
    upstreamRequestId: stringOf(payload.upstreamRequestId),
    providerErrorType: stringOf(payload.providerErrorType),
    providerErrorParam: stringOf(payload.providerErrorParam),
    failureKind: stringOf(payload.failureKind),
    missingField: stringOf(payload.missingField),
    callIndex: numberOrNull(payload.callIndex),
    raw,
  };
}

/** 从文本里解读失败回执；认不出结构时返回 null。 */
export function parseFailureReport(text: string): FailureReport | null {
  const source = text.trim();
  if (source.length === 0) return null;
  // 供应商失败原文（`provider_code=` 标记或 Rust Debug 外壳）按它自己的读数解读。
  const transport = reportFromTransportText(source);
  const raw = extractJsonObject(source);
  if (raw !== null) {
    const parsed = tryParse(raw);
    if (parsed !== null) {
      const report = reportFromPayload(parsed, raw);
      if (report !== null) return report;
    }
    // 载荷被截断或整体不可解析：字段本身往往还在，按名扫一遍仍然能给出一句人话。
    const reason = scanStringField(raw, 'message') ?? scanStringField(raw, 'redactedMessage');
    const code = scanStringField(raw, 'code');
    if (reason !== null || code !== null) {
      const scanned: FailureReport = {
        reason: reason ?? code ?? '',
        category: scanStringField(raw, 'category') ?? '',
        code: code ?? '',
        provider: scanStringField(raw, 'provider') ?? '',
        model: scanStringField(raw, 'model') ?? '',
        httpStatus: scanNumberField(raw, 'httpStatus'),
        retryable: scanBooleanField(raw, 'retryable') ?? false,
        attemptCount: scanNumberField(raw, 'attemptCount'),
        providerEventType: scanStringField(raw, 'providerEventType') ?? '',
        upstreamRequestId: scanStringField(raw, 'upstreamRequestId') ?? '',
        providerErrorType: scanStringField(raw, 'providerErrorType') ?? '',
        providerErrorParam: scanStringField(raw, 'providerErrorParam') ?? '',
        failureKind: scanStringField(raw, 'failureKind') ?? '',
        missingField: scanStringField(raw, 'missingField') ?? '',
        callIndex: scanNumberField(raw, 'callIndex'),
        raw,
      };
      // 正文里的标记带着更具体的错误码与状态：拼上去，别让结构化载荷的缺项吞掉读数。
      return transport === null ? scanned : enrichFailureReport(scanned, transport);
    }
  }
  // 供应商失败原文：Rust Debug 外壳（`Provider(Transport { … })`）或 `provider_code=` 标记。
  return transport;
}

/**
 * 取出文本里的第一个完整 JSON 对象。
 *
 * 失败回执后面常跟着别的说明（真机样本：`本轮执行未完成：{...}；reason=...`），
 * 按「第一个 `{` 到末尾」切会把尾巴一起吃进去，整段 JSON 因此解析失败。
 * 这里按括号配平取，字符串内的括号与转义不参与计数。
 */
function extractJsonObject(text: string): string | null {
  const start = text.indexOf('{');
  if (start < 0) return null;
  let depth = 0;
  let inString = false;
  let escaped = false;
  for (let index = start; index < text.length; index += 1) {
    const character = text[index];
    if (inString) {
      if (escaped) escaped = false;
      else if (character === '\\') escaped = true;
      else if (character === '"') inString = false;
      continue;
    }
    if (character === '"') {
      inString = true;
      continue;
    }
    if (character === '{') depth += 1;
    else if (character === '}') {
      depth -= 1;
      if (depth === 0) return text.slice(start, index + 1);
    }
  }
  // 没配平（载荷被截断）：交给扫描路径，保留半截文本。
  return text.slice(start);
}

/** 从终态载荷里取结构化失败；没有时返回 null。 */
export function failureReportFromPayload(payload: unknown): FailureReport | null {
  if (payload === null || typeof payload !== 'object') return null;
  const failure = (payload as { failure?: unknown }).failure;
  if (failure === null || typeof failure !== 'object') return null;
  const record = failure as Record<string, unknown>;
  const fields = payload as Record<string, unknown>;
  const reason = stringOf(record.redactedMessage);
  const code = stringOf(record.code);
  if (reason.length === 0 && code.length === 0) return null;
  return {
    reason: reason.length > 0 ? reason : code,
    category: stringOf(record.category),
    code,
    provider: stringOf(fields.provider),
    model: stringOf(fields.model),
    httpStatus: numberOrNull(record.httpStatus) ?? numberOrNull(fields.httpStatus),
    retryable: record.retryable === true,
    attemptCount: numberOrNull(record.attemptCount),
    providerEventType: stringOf(record.providerEventType),
    upstreamRequestId: stringOf(record.upstreamRequestId),
    providerErrorType: stringOf(record.providerErrorType),
    providerErrorParam: stringOf(record.providerErrorParam),
    failureKind: stringOf(record.failureKind),
    missingField: stringOf(record.missingField),
    callIndex: numberOrNull(record.callIndex),
    raw: '',
  };
}

function tryParse(text: string): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(text);
    return value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

function reportFromPayload(payload: Record<string, unknown>, raw: string): FailureReport | null {
  const failure =
    payload.failure !== null && typeof payload.failure === 'object'
      ? (payload.failure as Record<string, unknown>)
      : null;
  if (failure === null) {
    // 没有 `failure` 包装层时，可能是供应商直接回的 `{code, message}` 信封。
    return reportFromProviderEnvelope(payload, raw);
  }
  const reason = stringOf(failure.redactedMessage);
  const code = stringOf(failure.code);
  if (reason.length === 0 && code.length === 0) return null;
  return {
    reason: reason.length > 0 ? reason : code,
    category: stringOf(failure.category),
    code,
    provider: stringOf(payload.provider),
    model: stringOf(payload.model),
    httpStatus: numberOrNull(failure.httpStatus) ?? numberOrNull(payload.httpStatus),
    retryable: failure.retryable === true,
    attemptCount: numberOrNull(failure.attemptCount),
    providerEventType: stringOf(failure.providerEventType),
    upstreamRequestId: stringOf(failure.upstreamRequestId),
    providerErrorType: stringOf(failure.providerErrorType),
    providerErrorParam: stringOf(failure.providerErrorParam),
    failureKind: stringOf(failure.failureKind),
    missingField: stringOf(failure.missingField),
    callIndex: numberOrNull(failure.callIndex),
    raw,
  };
}

/** 从运行时失败事件解读失败：字段已经是结构化的，直接映射。 */
export function failureReportFromRuntimeFailure(failure: {
  category?: string;
  code?: string;
  redactedMessage?: string;
  httpStatus?: number | null;
  retryable?: boolean;
  attemptCount?: number | null;
  providerEventType?: string;
  upstreamRequestId?: string;
  providerErrorType?: string;
  providerErrorParam?: string;
  failureKind?: string;
  missingField?: string;
  callIndex?: number | null;
}): FailureReport | null {
  const code = (failure.code ?? '').trim();
  const message = (failure.redactedMessage ?? '').trim();
  if (code.length === 0 && message.length === 0) return null;
  return {
    reason: message.length > 0 ? message : code,
    category: (failure.category ?? '').trim(),
    code,
    provider: '',
    model: '',
    httpStatus: failure.httpStatus ?? null,
    retryable: failure.retryable === true,
    attemptCount: failure.attemptCount ?? null,
    providerEventType: (failure.providerEventType ?? '').trim(),
    upstreamRequestId: (failure.upstreamRequestId ?? '').trim(),
    providerErrorType: (failure.providerErrorType ?? '').trim(),
    providerErrorParam: (failure.providerErrorParam ?? '').trim(),
    failureKind: (failure.failureKind ?? '').trim(),
    missingField: (failure.missingField ?? '').trim(),
    callIndex: failure.callIndex ?? null,
    raw: '',
  };
}

function stringOf(value: unknown): string {
  return typeof value === 'string' ? value.trim() : '';
}

function numberOrNull(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** 扫一个字符串字段：`"<field>":"…"`，按最小转义集还原。 */
function scanStringField(text: string, field: string): string | null {
  const needle = `"${field}":"`;
  const start = text.indexOf(needle);
  if (start < 0) return null;
  let value = '';
  let escaped = false;
  for (const character of text.slice(start + needle.length)) {
    if (escaped) {
      value += character === 'n' ? '\n' : character === 't' ? '\t' : character;
      escaped = false;
      continue;
    }
    if (character === '\\') {
      escaped = true;
      continue;
    }
    if (character === '"') break;
    value += character;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function scanNumberField(text: string, field: string): number | null {
  const needle = `"${field}":`;
  const start = text.indexOf(needle);
  if (start < 0) return null;
  let digits = '';
  for (const character of text.slice(start + needle.length)) {
    if (character >= '0' && character <= '9') {
      digits += character;
      continue;
    }
    break;
  }
  return digits.length > 0 ? Number(digits) : null;
}

function scanBooleanField(text: string, field: string): boolean | null {
  const needle = `"${field}":`;
  const start = text.indexOf(needle);
  if (start < 0) return null;
  const rest = text.slice(start + needle.length);
  if (rest.startsWith('true')) return true;
  if (rest.startsWith('false')) return false;
  return null;
}

/** 供应商窗口超限的文案特征；各家中转渠道都原样透传这句英文。 */
const OVERFLOW_REASON =
  /input token count exceeds|maximum number of tokens|maximum context length|context (?:window|length) (?:exceeded|is too long)/i;

/** Rust Debug 形状的 Provider 传输错误头；旧版正文把它连同结构一起写给了用户。 */
const TRANSPORT_DEBUG_HEAD = 'Provider(Transport {';

/** 供应商失败原文里的稳定标记：`provider_code=context_window_exceeded`。 */
const PROVIDER_CODE_MARKER = /provider_code=([A-Za-z0-9_.-]+)/;

/**
 * 从供应商失败原文里解读失败。
 *
 * 运行侧把 Provider 的原始说明直接写进正文时有两种形状：旧版带一层 Rust Debug
 * （`Provider(Transport { message: "…", http_status: Some(400) })`），新版只留
 * `provider_code=…; {json}`。两者给出同一组事实：错误码、HTTP 状态与一句人话；
 * 供应商英文原文留在原始回执里，现场不丢。
 */
function reportFromTransportText(source: string): FailureReport | null {
  const marker = PROVIDER_CODE_MARKER.exec(source);
  const debugHead = source.indexOf(TRANSPORT_DEBUG_HEAD);
  let message = '';
  let httpStatus: number | null = null;
  if (debugHead >= 0) {
    const body = source.slice(debugHead + TRANSPORT_DEBUG_HEAD.length);
    message = debugStringField(body, 'message') ?? '';
    const status = /http_status:\s*Some\((\d{3})\)/.exec(body);
    httpStatus = status === null ? null : Number(status[1]);
  }
  const carrier = message.length > 0 ? message : source;
  const envelope = tryParse(extractJsonObject(carrier) ?? '');
  const providerError = envelope === null ? null : envelope.error;
  const inner =
    providerError !== null && typeof providerError === 'object'
      ? (providerError as Record<string, unknown>)
      : null;
  const innerMessage = stringOf(inner?.message);
  const innerCode = inner?.code;
  const code = marker?.[1] ?? (typeof innerCode === 'string' ? innerCode.trim() : '');
  const reasonText = innerMessage.length > 0 ? innerMessage : message;
  if (code.length === 0 && reasonText.length === 0) return null;
  const status = httpStatus ?? (typeof innerCode === 'number' ? innerCode : null);
  const overflow = OVERFLOW_REASON.test(reasonText) || OVERFLOW_REASON.test(message);
  return {
    reason: overflow ? overflowReadout(reasonText) : reasonText || code,
    category: 'provider_transport',
    code,
    provider: '',
    model: '',
    httpStatus: status,
    retryable: status !== null && (status === 429 || status >= 500),
    attemptCount: null,
    providerEventType: '',
    upstreamRequestId: '',
    providerErrorType: stringOf(inner?.type),
    providerErrorParam: '',
    failureKind: '',
    missingField: '',
    callIndex: null,
    raw: source,
  };
}

/** 读 Rust Debug 里的字符串字段：`message: "…"`，按最小转义集还原。 */
function debugStringField(text: string, field: string): string | null {
  const needle = `${field}: "`;
  const start = text.indexOf(needle);
  if (start < 0) return null;
  let value = '';
  let escaped = false;
  for (const character of text.slice(start + needle.length)) {
    if (escaped) {
      value +=
        character === 'n' ? '\n' : character === 'r' ? '\r' : character === 't' ? '\t' : character;
      escaped = false;
      continue;
    }
    if (character === '\\') {
      escaped = true;
      continue;
    }
    if (character === '"') break;
    value += character;
  }
  return value.length > 0 ? value : null;
}

/**
 * 卡片上的一行结论：窗口溢出的英文读数翻成中文 token 读数。
 *
 * 供应商原文往往是一整句英文（`The input token count exceeds …; input token count:
 * 1314469.`）；把窗口上限与本次输入两个数提出来就够读者判断差距，英文原文仍在
 * 原始回执里。其余失败原样返回供应商说明。
 */
export function failureReason(report: FailureReport): string {
  if (!OVERFLOW_REASON.test(report.reason)) return report.reason;
  return overflowReadout(report.reason);
}

function overflowReadout(message: string): string {
  const input = /input token count[:：]?\s*([\d,]+)/i.exec(message);
  const limit =
    /maximum number of tokens allowed\s*\(([\d,]+)\)/i.exec(message) ??
    /maximum context length is\s*([\d,]+)/i.exec(message);
  const grouped = (value: string) =>
    value.replace(/,/g, '').replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  if (input !== null && limit !== null) {
    return `输入 ${grouped(input[1])} tokens，超过窗口上限 ${grouped(limit[1])} tokens。`;
  }
  if (input !== null) return `输入 ${grouped(input[1])} tokens，超出模型窗口。`;
  if (limit !== null) return `请求超出模型窗口上限 ${grouped(limit[1])} tokens。`;
  return message;
}

/**
 * 结构化失败与正文解析结果合并：结构化字段优先，缺的用正文里的读数补齐。
 *
 * 运行侧的结构化 `failure` 有时缺错误码或状态（旧版只把整段原文写进脱敏结论），
 * 而正文回声里仍带着 `provider_code=…` 与窗口读数；两者拼起来才是完整的事实。
 * 窗口溢出以正文里的中文读数结论为准，供应商英文原文留在原始回执。
 */
export function enrichFailureReport(
  base: FailureReport,
  extra: FailureReport | null,
): FailureReport {
  if (extra === null) return base;
  const overflow = extra.code === 'context_window_exceeded';
  return {
    ...base,
    reason: overflow && extra.reason.length > 0 ? extra.reason : base.reason || extra.reason,
    category: overflow && extra.category.length > 0 ? extra.category : base.category || extra.category,
    code: overflow && extra.code.length > 0 ? extra.code : base.code || extra.code,
    httpStatus: overflow ? extra.httpStatus ?? base.httpStatus : base.httpStatus ?? extra.httpStatus,
    retryable: overflow ? extra.retryable : base.retryable,
    attemptCount: base.attemptCount ?? extra.attemptCount,
    providerEventType: base.providerEventType || extra.providerEventType,
    upstreamRequestId: base.upstreamRequestId || extra.upstreamRequestId,
    providerErrorType: base.providerErrorType || extra.providerErrorType,
    providerErrorParam: base.providerErrorParam || extra.providerErrorParam,
    failureKind: base.failureKind || extra.failureKind,
    missingField: base.missingField || extra.missingField,
    callIndex: base.callIndex ?? extra.callIndex,
    // 原始回执取两段里更完整的那一份：正文原文通常比内嵌 JSON 更能还原现场。
    raw: extra.raw.length > base.raw.length ? extra.raw : base.raw,
  };
}
