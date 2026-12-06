/*
 * 语音回合的「播报文本」标记。
 *
 * 连续语音里，一轮回复可能同时有「给人看的正文」和「给耳朵听的那一句」；
 * 后者由模型用 `[text]` 前缀单独标出。这个标记属于传输约定，不是给用户看的
 * 内容——凡是把正文渲染到界面上（或送进播报）的地方，都应该先剥掉它。
 */

const SPEECH_TAG = /^\s*\[text\]\s*/i;

/** 去掉行首的 `[text]` 标记；没有标记时原样返回。 */
export function stripSpeechTag(text: string): string {
  return text.replace(SPEECH_TAG, '');
}

/** 判断一条正文是不是「播报文本」。 */
export function isSpeechText(text: string): boolean {
  return SPEECH_TAG.test(text);
}
