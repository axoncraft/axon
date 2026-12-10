/*
 * 语音协议标记的剥离工具（`[tone:…]` / `[text]` / `[voice]`）。
 *
 * 只服务语音链路：通话字幕（`useVoiceCallBridge`）与语音回合收口。普通文字
 * 对话的正文**不要**过这里：助手回复里合法存在 TOML 表头（`[workspace]`）、
 * 行首 Markdown 链接（`[Axon](url)`）、日志标签（`[INFO]`/`[ERROR]`），任何
 * 开放式方括号正则都会把它们吃成残缺内容，复制与导出也跟着坏。
 *
 * 因此判定是**封闭白名单**：只认 `tone` / `text` / `voice` 三个已知协议名，
 * 允许 `name:detail` 形式与全角 `【tone:…】`；并且**围栏代码块（``` / ~~~）
 * 内部一律不剥**，代码块内容按原样保留。
 */

/** 语音链路的协议标签名（含 `[voice]`）；新增协议头必须同步登记在这里。 */
const PROTOCOL_NAMES = new Set(['tone', 'text', 'voice']);

/**
 * 主对话气泡的清洗白名单：只剥语气头与 `[text]`。
 *
 * 刻意不含 `[voice]`：TOML / INI 里 `[voice]` 是很常见的表头，而助手正文会原样
 * 贴配置片段。`[tone:…]` 与 `[text]` 不可能是配置表头，剥这两个才安全。
 */
const TRANSCRIPT_NAMES = new Set(['tone', 'text']);

/** 行首空白（含 UTF-8 BOM 与全角空格）与标签后空白。 */
const LEADING_WS = /^\uFEFF?[\s\u3000]*/;
const TRAILING_WS = /^[\s\u3000]*/;
/** 协议标签内容最大码点数，避免误把超长普通文本放进扫描。 */
const MAX_TAG_INNER_CHARS = 96;

/** 从给定下标起做括号深度平衡扫描，找到匹配右括号的下标；跨行或未闭合返回 -1。 */
function findMatchingClose(
  line: string,
  startIndex: number,
  open: string,
  close: string,
): number {
  let depth = 1;
  for (let idx = startIndex; idx < line.length; idx += 1) {
    const ch = line[idx];
    if (ch === '\n' || ch === '\r') return -1;
    if (ch === open) {
      depth += 1;
    } else if (ch === close) {
      depth -= 1;
      if (depth === 0) return idx;
    }
  }
  return -1;
}

/** 围栏代码块定界行（允许至多三格缩进）。 */
const FENCE_LINE = /^\s{0,3}(?:```|~~~)/;

/** 同一行最多叠这么多枚标签；超出说明不是协议头，停止剥离。 */
const MAX_TAGS_PER_LINE = 4;

/**
 * 行首英文动作/情绪标签：`[giggles]`、`[sighs]`、`[soft laugh]` 这类模型自带的口播描述。
 *
 * 口径（2026-12-10 先生定）：**行首只要是 `[英文]` 就拦**，只放过 Markdown 语法。
 * 不再依赖「后面跟中文」，也不再维护配置表名排除表：模型把口播标签写成
 * `[giggles] Hmm`、`[sighs]：好`、`[chuckles]` 独占一行都很常见，按前缀拦才收得干净。
 *
 * 代价（已知并接受）：正文里**裸写**的 TOML 表头 `[workspace]`、日志级别 `[INFO]`
 * 也会被吃掉。围栏代码块内一律不碰，所以真正的配置片段仍安全；含 `.` 的分段表
 * （`[profile.release]`）与中文/数字方括号不在字符集内，天然保留。
 *
 * 协议名（`tone` / `text` / `voice`）排除在外：它们剥不剥由各自的 names 集合决定，
 * 否则会抢走 `stripTranscriptHeads` 刻意保留 `[voice]` 表头这条约定。
 */
const ACTION_TAG =
  /^[\s\u3000]*\[(?!(?:tone|text|voice)\])[A-Za-z][A-Za-z0-9 _'-]{0,31}\][\s\u3000]*(?![:(])[：]?/;

/** 逐行剥掉行首动作标签。 */
function stripActionTags(line: string): string {
  let next = line;
  for (let round = 0; round < MAX_TAGS_PER_LINE; round += 1) {
    const matched = ACTION_TAG.exec(next);
    if (!matched) break;
    next = next.slice(matched[0].length);
  }
  return next;
}

/** 判定标签内容；只有落在给定名字集合里才返回 true。 */
function isTagInner(inner: string, names: ReadonlySet<string>): boolean {
  const colon = inner.indexOf(':');
  const name = (colon >= 0 ? inner.slice(0, colon) : inner).trim().toLowerCase();
  if (!names.has(name)) return false;
  if (colon < 0) return true;
  // 说明部分不参与判定，但不能跨行或带控制字符。
  return !/[\u0000-\u001f\u007f]/.test(inner.slice(colon + 1));
}

/** 读出行首一枚标签（支持 `[tone:[sad]]` 这类嵌套括号）；不在给定名字集合里时返回 null。 */
function takeLeadingTag(
  line: string,
  names: ReadonlySet<string>,
): { inner: string; rest: string } | null {
  const leading = LEADING_WS.exec(line)?.[0].length ?? 0;
  const open = line[leading];
  const close = open === '[' ? ']' : open === '【' ? '】' : null;
  if (!close) return null;
  const closeIdx = findMatchingClose(line, leading + 1, open, close);
  if (closeIdx < 0) return null;
  const inner = line.slice(leading + 1, closeIdx);
  if (Array.from(inner).length > MAX_TAG_INNER_CHARS) return null;
  if (!isTagInner(inner, names)) return null;
  const after = line.slice(closeIdx + 1);
  const trailing = TRAILING_WS.exec(after)?.[0].length ?? 0;
  return { inner, rest: after.slice(trailing) };
}

/** 行首是不是语气控制头（`[tone:…]` / `【tone:…】`）。 */
function isToneInner(inner: string): boolean {
  return /^tone\s*:/i.test(inner.trim());
}

/** 按给定名字集合逐行剥掉行首标签；围栏代码块内部原样保留。 */
function stripTagsByName(
  text: string,
  names: ReadonlySet<string>,
  options: { actionTags?: boolean } = {},
): string {
  if (!text.includes('[') && !text.includes('【')) return text;
  let inFence = false;
  return text
    .split('\n')
    .map((line) => {
      if (FENCE_LINE.test(line)) {
        inFence = !inFence;
        return line;
      }
      if (inFence) return line;
      let next = line;
      for (let round = 0; round < MAX_TAGS_PER_LINE; round += 1) {
        const tag = takeLeadingTag(next, names);
        if (!tag) break;
        next = tag.rest;
      }
      return options.actionTags === true ? stripActionTags(next) : next;
    })
    .join('\n');
}

/**
 * 去掉行首的语音协议标记（`[tone:…]` / `[text]` / `[voice]`）；围栏代码块与正文
 * 普通方括号原样保留。只给语音链路用（字幕、语音回合收口）。
 */
export function stripSpeechTag(text: string): string {
  return stripTagsByName(text, PROTOCOL_NAMES, { actionTags: true });
}

/**
 * 主对话气泡用的轻量清洗：只剥行首语气头与 `[text]`，不碰 `[voice]`。
 *
 * 历史会话或降级路径里可能残留语音控制头，直接显示就是协议原文；但主对话正文
 * 会原样贴 TOML，所以这里比 `stripSpeechTag` 更窄一层，避免吃掉 `[voice]` 表头。
 *
 * 动作标签（`[giggles]` 这类口播描述）默认也剥：assistant 单元不带渠道字段，
 * 无法逐轮判断是否语音来源，而该规则本身要求「标签后紧跟中文」，TOML 表头与
 * Markdown 结构天然不会命中；确需保留时传 `{ actionTags: false }`。
 */
export function stripTranscriptHeads(
  text: string,
  options: { actionTags?: boolean } = {},
): string {
  return stripTagsByName(text, TRANSCRIPT_NAMES, { actionTags: options.actionTags !== false });
}

/** 剥掉行首叠着的语气头，剩下的第一个标记交回调用方判定。 */
function stripToneHeaders(line: string): string {
  let next = line;
  for (let round = 0; round < MAX_TAGS_PER_LINE; round += 1) {
    const tag = takeLeadingTag(next, PROTOCOL_NAMES);
    if (!tag || !isToneInner(tag.inner)) break;
    next = tag.rest;
  }
  return next;
}

/** 行首的播报标记。 */
const SPEECH_TAG = /^\s*\[text\]/i;

/**
 * 这条回复里是否存在「播报行」（`[text]`）。
 *
 * 与 `isSpeechText` 的单行语义不同：这里逐行扫描并跳过围栏代码块，用于通话字幕
 * 判断「这一轮该念哪一种文本」，避免只看首行时把「首行 `[voice]`、次行 `[text]`」
 * 误判成口语回复。
 */
export function hasSpeechLine(reply: string): boolean {
  if (!reply.includes('[')) return false;
  let inFence = false;
  for (const line of reply.split('\n')) {
    if (FENCE_LINE.test(line)) {
      inFence = !inFence;
      continue;
    }
    if (inFence) continue;
    if (SPEECH_TAG.test(stripToneHeaders(line))) return true;
  }
  return false;
}

/** 判断一条正文是不是「播报文本」：语气头允许在前。 */
export function isSpeechText(text: string): boolean {
  return SPEECH_TAG.test(stripToneHeaders(text));
}

/**
 * 取出一条回复里「该念出来的正文」。
 *
 * 有 `[text]` 行时只取这些行（`[voice]` 行只给眼睛看，不该进字幕），
 * 没有时退回整条正文。两条来源都已剥掉协议标记，返回值可直接上屏送播报。
 * 与 Rust 侧 `voice_tone::speech_text_from_reply` 同义。
 */
export function speechTextFromReply(reply: string): string {
  const spoken: string[] = [];
  /*
   * 与 `hasSpeechLine` 保持一致：围栏代码块里的 `[text]` 只是示例，不是播报指令。
   * 少了这段跳过，正文本身没有 `[text]` 时回退路径会把代码块内的示例当成整段正文。
   */
  let inFence = false;
  for (const line of reply.split('\n')) {
    if (FENCE_LINE.test(line)) {
      inFence = !inFence;
      continue;
    }
    if (inFence) continue;
    const withoutTone = stripToneHeaders(line);
    if (!SPEECH_TAG.test(withoutTone)) continue;
    const body = stripActionTags(withoutTone.replace(SPEECH_TAG, '')).trim();
    if (body.length > 0) spoken.push(body);
  }
  if (spoken.length > 0) return spoken.join('\n');
  return stripSpeechTag(reply).trim();
}
