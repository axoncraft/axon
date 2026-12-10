import test from 'node:test';
import assert from 'node:assert/strict';

import {
  hasSpeechLine,
  isSpeechText,
  speechTextFromReply,
  stripSpeechTag,
  stripTranscriptHeads,
} from '@axon/ui-core/conversation/speechTag';

/*
 * 语音协议标记的展示契约。
 *
 * `[tone:…]` / `[text]` / `[voice]` 都是前脑与 TTS 之间的传输约定，不是内容：
 * 一旦漏进字幕，用户就会听到或看到「[tone:neutral] 我这边拿不到系统时钟」。
 *
 * 但剥离必须**封闭**：助手正文里合法存在 TOML 表头（`[workspace]`）、行首
 * Markdown 链接（`[Axon](url)`）、日志标签（`[INFO]`）与中文方括号（`【结论】`）。
 * 这里把「哪些该剥、哪些原样保留、代码块内一律不碰」钉死。
 */

test('stripSpeechTag: 剥掉行首语气头与播报标记', () => {
  assert.equal(stripSpeechTag('[tone:neutral] 我在。'), '我在。');
  assert.equal(stripSpeechTag('[tone:warm|语速放慢] 先生慢用。'), '先生慢用。');
  assert.equal(stripSpeechTag('[tone:[sad]] 别难过。'), '别难过。');
  assert.equal(stripSpeechTag('[tone:[amazed]|轻声] 真的吗？'), '真的吗？');
  assert.equal(stripSpeechTag('【tone:[sad]】 没关系。'), '没关系。');
  assert.equal(stripSpeechTag('【TONE:warm】\n先生好。').trim(), '先生好。');
  assert.equal(stripSpeechTag('[tone:[sad]] [text] 只说这句'), '只说这句');
  assert.equal(stripSpeechTag('[tone:warm] [text] 只说这句'), '只说这句');
  assert.equal(
    stripSpeechTag('第一行\n[text] 第二行\n[voice] 第三行'),
    '第一行\n第二行\n第三行',
  );
  assert.equal(stripSpeechTag('[tone:neutral]'), '');
  assert.equal(stripSpeechTag(''), '');
});

test('stripSpeechTag: 协议名与行首英文标签都剥，Markdown 与非英文保留', () => {
  // 中文方括号、数字开头、带中文说明的方括号不是英文标签。
  assert.equal(stripSpeechTag('[注意] 有风险'), '[注意] 有风险');
  assert.equal(stripSpeechTag('【结论】照旧'), '【结论】照旧');
  assert.equal(stripSpeechTag('[1] 第一点'), '[1] 第一点');
  assert.equal(stripSpeechTag('[注: 这里] 保留'), '[注: 这里] 保留');
  // 行首英文方括号一律拦：裸写的表头与日志标签会连标签一起消失（已知取舍）。
  assert.equal(stripSpeechTag('[workspace]\\nmembers = ["a"]'), '\\nmembers = ["a"]');
  assert.equal(stripSpeechTag('[dependencies]\\nserde = "1"'), '\\nserde = "1"');
  assert.equal(stripSpeechTag('[INFO] 服务已启动'), '服务已启动');
  assert.equal(stripSpeechTag('[ERROR] 连接超时'), '连接超时');
  // 含点的 TOML 分段表不在字符集内，仍然原样保留。
  assert.equal(stripSpeechTag('[profile.release]\\nlto = true'), '[profile.release]\\nlto = true');
  // 行首 Markdown 链接与引用定义不能被截断。
  assert.equal(stripSpeechTag('[Axon](https://axon.example)'), '[Axon](https://axon.example)');
  assert.equal(stripSpeechTag('[docs]: https://axon.example'), '[docs]: https://axon.example');
  // 行内出现不算标记。
  assert.equal(stripSpeechTag('行内出现 `[tone:x]` 不算标记'), '行内出现 `[tone:x]` 不算标记');
});

test('stripSpeechTag: 围栏代码块内部一律不剥', () => {
  const toml = ['```toml', '[voice]', 'model = "x"', '```'].join('\n');
  assert.equal(stripSpeechTag(toml), toml);
  const tildes = ['~~~ini', '[voice]', '~~~'].join('\n');
  assert.equal(stripSpeechTag(tildes), tildes);
  // 代码块外照剥。
  assert.equal(
    stripSpeechTag('[tone:warm] 看这段：\n```toml\n[voice]\n```'),
    '看这段：\n```toml\n[voice]\n```',
  );
});

test('isSpeechText / hasSpeechLine: 语气头在前也认得出播报行', () => {
  assert.equal(isSpeechText('[text] 你好'), true);
  assert.equal(isSpeechText('[tone:warm] [text] 你好'), true);
  assert.equal(isSpeechText('[tone:neutral] 没有播报标记'), false);
  assert.equal(isSpeechText('普通回复'), false);
  // 首行没有、次行有：整条回复仍算「有播报行」。
  assert.equal(hasSpeechLine('[voice] 只给眼睛看\n[text] 念这一句'), true);
  assert.equal(hasSpeechLine('普通回复'), false);
  assert.equal(hasSpeechLine('```md\n[text] 这是代码\n```'), false);
});

test('speechTextFromReply: 代码块里的 [text] 只是示例，不进字幕', () => {
  const reply = '示例长这样：\n```md\n[text] 这是示例\n```\n就这些。';
  // hasSpeechLine 与 speechTextFromReply 必须同一口径：都不认代码块里的示例。
  assert.equal(hasSpeechLine(reply), false);
  assert.equal(speechTextFromReply(reply), reply.trim());
});

test('stripTranscriptHeads: 只剥语气头与 [text]，不碰 TOML 的 [voice]', () => {
  assert.equal(stripTranscriptHeads('[tone:neutral] 我在。'), '我在。');
  assert.equal(stripTranscriptHeads('[text] 只说这句'), '只说这句');
  // 主对话正文会原样贴配置，[voice] 是常见表头，必须保留。
  assert.equal(stripTranscriptHeads('[voice]\\nmodel = "x"'), '[voice]\\nmodel = "x"');
  assert.equal(stripTranscriptHeads('【tone:warm】先生好。'), '先生好。');
  // 围栏代码块内部一律不碰。
  const toml = ['```toml', '[text]', '[voice]', '```'].join('\\n');
  assert.equal(stripTranscriptHeads(toml), toml);
  // 中文方括号与 Markdown 链接不受影响。
  assert.equal(stripTranscriptHeads('【结论】照旧'), '【结论】照旧');
  assert.equal(stripTranscriptHeads('[Axon](https://axon.example)'), '[Axon](https://axon.example)');
});

test('动作标签：语音链路剥掉 [giggles] 这类口播描述', () => {
  assert.equal(stripSpeechTag('[giggles] 那就先安静待着。'), '那就先安静待着。');
  assert.equal(stripSpeechTag('[sighs] 我看看。'), '我看看。');
  assert.equal(stripSpeechTag('[soft laugh] 好。'), '好。');
  // 标签后面不一定是中文：英文、冒号、换行、独占一行都要能吃下。
  assert.equal(stripSpeechTag('[giggles] Hmm, 好的'), 'Hmm, 好的');
  assert.equal(stripSpeechTag('[sighs]：知道了'), '知道了');
  assert.equal(stripSpeechTag('[chuckles]'), '');
  // 日志级别与技术标记是正文本身，不能被当成语气标签吃掉。
  // 行首英文标签按统一口径拦掉（含日志级别与待办标记）。
  assert.equal(stripSpeechTag('[INFO] 服务已启动'), '服务已启动');
  assert.equal(stripSpeechTag('[WARN] 磁盘将满'), '磁盘将满');
  assert.equal(stripSpeechTag('[TODO] 补测试'), '补测试');
  // 含点的 TOML 分段表与 Markdown 语法保留。
  assert.equal(stripSpeechTag('[profile.release]\\nlto = true'), '[profile.release]\\nlto = true');
  assert.equal(stripSpeechTag('[Axon](https://axon.example)'), '[Axon](https://axon.example)');
  assert.equal(stripSpeechTag('[docs]: https://axon.example'), '[docs]: https://axon.example');
});

test('stripTranscriptHeads: 默认剥动作标签，可显式关闭', () => {
  const reply = '[giggles] 那就先安静待着。';
  assert.equal(stripTranscriptHeads(reply), '那就先安静待着。');
  assert.equal(stripTranscriptHeads(reply, { actionTags: false }), reply);
  // 围栏代码块同样受保护。
  const fenced = ['```toml', '[giggles] 示例', '```'].join('\\n');
  assert.equal(stripTranscriptHeads(fenced), fenced);
  // 独占一行的动作标签同样剥掉。
  assert.equal(stripTranscriptHeads('[sighs]\\n知道了'), '\\n知道了');
  // 行首英文标签统一拦；Markdown 链接保留。
  assert.equal(stripTranscriptHeads('[workspace]\\nmembers = []'), '\\nmembers = []');
  assert.equal(stripTranscriptHeads('[INFO] 服务已启动'), '服务已启动');
  assert.equal(stripTranscriptHeads('[Axon](https://axon.example)'), '[Axon](https://axon.example)');
});
