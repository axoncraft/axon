use super::{
    SpeechMarkerFilter, StreamingToneParser, contains_prompt_leak, scrub_prompt_leak,
    speech_text_from_reply, strip_protocol_markers, strip_tone_header,
    strip_tone_header_with_tone_tags,
};

#[test]
fn speech_text_strips_text_tag_with_bom_and_fullwidth_whitespace() {
    let reply =
        "\u{feff}\u{3000}[TEXT]\u{3000}我看看高德天气的接口怎么调。\n[voice] 这条不是播报行。";
    assert_eq!(
        speech_text_from_reply(reply),
        "我看看高德天气的接口怎么调。"
    );
    assert_eq!(
        strip_protocol_markers("\u{feff}\u{3000}[voice]\u{3000}看下天气。"),
        "看下天气。"
    );

    let mut filter = SpeechMarkerFilter::new();
    let mut streamed = filter.push("\u{feff}\u{3000}[te");
    streamed.push_str(&filter.push("xt]\u{3000}看下天气。"));
    assert_eq!(streamed, "看下天气。");
}

#[test]
fn split_token_tone_header_is_stripped_and_mapped() {
    let mut parser = StreamingToneParser::new();
    let mut resolved_seen = Vec::new();
    let mut out = String::new();
    for piece in ["[to", "ne:cheer", "ful|语速稍", "快]  \n", "太好", "了！"] {
        let (dir, clean) = parser.push(piece);
        if let Some(val) = dir {
            resolved_seen.push(val);
        }
        out.push_str(&clean);
    }
    out.push_str(&parser.finish());

    assert_eq!(resolved_seen.len(), 1);
    let directive = resolved_seen[0].as_ref().expect("应解析出愉悦语气");
    assert_eq!(directive.tone, "cheerful");
    assert!(directive.instruction.contains("轻快愉悦"));
    assert!(directive.instruction.contains("语速稍快"));
    assert_eq!(out, "太好了！");
}

#[test]
fn fullwidth_brackets_and_neutral_tag_work_cleanly() {
    let (d_warm, clean_warm) = strip_tone_header("【TONE:warm】\n先生好，我在。");
    let warm = d_warm.expect("全角括号应识别");
    assert_eq!(warm.tone, "warm");
    assert!(warm.instruction.contains("温和亲切"));
    assert_eq!(clean_warm, "先生好，我在。");

    let (d_neutral, clean_neutral) = strip_tone_header("[tone:neutral] 收到，马上办。");
    assert!(d_neutral.is_none(), "neutral 且无补充说明不额外下发条件");
    assert_eq!(clean_neutral, "收到，马上办。");
}

#[test]
fn non_tone_bracket_and_plain_text_flush_immediately() {
    let mut parser = StreamingToneParser::new();
    let (d1, c1) = parser.push("[注意]");
    assert_eq!(d1, Some(None));
    assert_eq!(c1, "[注意]");
    let (d2, c2) = parser.push("这里有风险");
    assert!(d2.is_none());
    assert_eq!(c2, "这里有风险");

    let mut plain = StreamingToneParser::new();
    let (dp, cp) = plain.push("普通开场");
    assert_eq!(dp, Some(None));
    assert_eq!(cp, "普通开场");
}

#[test]
fn truncated_prefix_is_not_lost_on_finish() {
    let mut parser = StreamingToneParser::new();
    let (d, c) = parser.push("[to");
    assert!(d.is_none());
    assert!(c.is_empty());
    assert_eq!(parser.finish(), "[to");
}

#[test]
fn newline_or_oversized_header_falls_back_to_plain_text() {
    let mut parser = StreamingToneParser::new();
    let (d, c) = parser.push("[tone:warm\n还是普通文本");
    assert_eq!(d, Some(None));
    assert_eq!(c, "[tone:warm\n还是普通文本");
}

#[test]
fn strip_tone_header_handles_long_multibyte_body() {
    let reply = "[tone:empathetic]调一天没出来，那种越使劲越打滑的感觉我最清楚，不是你不会，是这坑本身黏人。先吃点东西、走两圈，回来我们从最小可复现那一步重新切，别硬扛。";
    assert!(reply.len() > 200, "回归样本必须覆盖旧 192 字节阈值之上");
    let (directive, clean) = strip_tone_header(reply);
    let directive = directive.expect("长正文开头的语气头必须仍被识别");
    assert_eq!(directive.tone, "empathetic");
    assert!(directive.instruction.contains("柔和耐心"));
    assert!(!clean.contains("[tone:"));
    assert!(clean.starts_with("调一天没出来"));
}

#[test]
fn single_chunk_long_delta_strips_tone_header() {
    let mut parser = StreamingToneParser::new();
    let long_delta = format!(
        "[tone:cheerful|语速轻快] 太好了！{}",
        "这问题终于查清并稳稳修住了，后面就能顺顺当当推进啦。".repeat(4)
    );
    assert!(long_delta.len() > 250);
    let (resolved, mut out) = parser.push(&long_delta);
    out.push_str(&parser.finish());

    let directive = resolved
        .flatten()
        .expect("单包长增量也必须完整识别语气指令");
    assert_eq!(directive.tone, "cheerful");
    assert!(directive.instruction.contains("语速轻快"));
    assert!(!out.contains("[tone:"));
    assert!(out.starts_with("太好了！"));
}

#[test]
fn bom_and_fullwidth_space_before_tone_header_are_stripped() {
    let (directive, clean) = strip_tone_header("\u{feff}\u{3000}[tone:warm] 你好，先生。");
    let directive = directive.expect("BOM 与全角空白前缀不得干扰语气头解析");
    assert_eq!(directive.tone, "warm");
    assert_eq!(clean, "你好，先生。");
}

#[test]
fn custom_guiding_tag_passes_through_without_double_wrapping() {
    let (directive, clean) = strip_tone_header("[tone:用开心俏皮的语气说话] 收到，马上办！");
    let directive = directive.expect("完整引导语标签应解析为有效指令");
    assert_eq!(directive.instruction, "用开心俏皮的语气说话");
    assert_eq!(clean, "收到，马上办！");

    let (plain_tag, _) = strip_tone_header("[tone:欣喜] 太棒了！");
    assert_eq!(
        plain_tag.expect("短标签仍补全句式").instruction,
        "请用欣喜的口吻回答"
    );
}

#[test]
fn bracketed_tone_tags_resolve_configured_meaning_and_strip_nested_brackets() {
    let tags = vec![
        "[sad]：悲伤".to_owned(),
        "[amazed]：惊叹".to_owned(),
        "[whisper]：请用轻声缓慢的语气回答".to_owned(),
    ];

    let (d_sad, clean_sad) =
        strip_tone_header_with_tone_tags("[tone:[sad]] 别难过，我一直都在。", &tags);
    let d_sad = d_sad.expect("带外层方括号的标签应解析成功");
    assert_eq!(d_sad.tone, "sad");
    assert_eq!(d_sad.instruction, "请用悲伤的口吻回答");
    assert_eq!(clean_sad, "别难过，我一直都在。");

    let (d_sad_plain, clean_sad_plain) =
        strip_tone_header_with_tone_tags("[tone:sad] 别难过。", &tags);
    assert_eq!(
        d_sad_plain.expect("裸键也应命中已配置含义").instruction,
        "请用悲伤的口吻回答"
    );
    assert_eq!(clean_sad_plain, "别难过。");

    let mut parser = StreamingToneParser::with_tone_tags(&tags);
    let mut resolved = None;
    let mut out = String::new();
    for piece in ["[to", "ne:[ama", "zed]", "|轻声] 真的吗！"] {
        let (dir, clean) = parser.push(piece);
        if let Some(val) = dir {
            resolved = val;
        }
        out.push_str(&clean);
    }
    out.push_str(&parser.finish());
    let d_amazed = resolved.expect("跨分片嵌套方括号标签应解析成功");
    assert_eq!(d_amazed.tone, "amazed");
    assert_eq!(d_amazed.instruction, "请用惊叹的口吻回答，轻声");
    assert_eq!(out, "真的吗！");

    let (d_full, clean_full) = strip_tone_header_with_tone_tags("【tone:[sad]】 没关系。", &tags);
    assert_eq!(
        d_full.expect("全角外层包裹内层方括号应解析").instruction,
        "请用悲伤的口吻回答"
    );
    assert_eq!(clean_full, "没关系。");

    let (d_whisper, _) = strip_tone_header_with_tone_tags("[tone:[whisper]] 夜深了。", &tags);
    assert_eq!(
        d_whisper.expect("完整引导语含义应原样透传").instruction,
        "请用轻声缓慢的语气回答"
    );

    let (d_bare_bracket, clean_bare) = strip_tone_header("[tone:[joyful]] 太棒了！");
    assert_eq!(
        d_bare_bracket.expect("未配置含义的方括号标签应剥括号").tone,
        "joyful"
    );
    assert_eq!(clean_bare, "太棒了！");

    let mut filter = SpeechMarkerFilter::new();
    let mut filtered = filter.push("[tone:[sad");
    filtered.push_str(&filter.push("]] 别难过"));
    assert_eq!(filtered, "别难过");
}

#[test]
fn action_style_bracket_tags_are_never_spoken() {
    // 模型常从语料里带出 `[giggles]` 这类动作描述：它既不是 `[tone:…]` 协议头，
    // 也不该被朗读。这里固化两条路径的剥离行为，防止回归后送进云端 TTS。
    let reply = "[giggles] 那就先安静待着，渴了或者有事喊我一声就行。";
    assert_eq!(
        speech_text_from_reply(reply),
        "那就先安静待着，渴了或者有事喊我一声就行。"
    );
    assert_eq!(
        strip_protocol_markers(reply),
        "那就先安静待着，渴了或者有事喊我一声就行。"
    );

    let mut filter = SpeechMarkerFilter::new();
    let mut streamed = filter.push("[gig");
    streamed.push_str(&filter.push("gles] 那就先安静"));
    streamed.push_str(&filter.push("待着。"));
    streamed.push_str(&filter.flush());
    assert_eq!(streamed, "那就先安静待着。");
}
#[test]
fn prompt_leak_detection_and_scrub_keeps_normal_speech() {
    assert!(!contains_prompt_leak("好的，我这就帮您看看。"));
    assert!(!contains_prompt_leak("这两天天气不错，适合出门。"));
    assert!(contains_prompt_leak(
        "事项「查天气」（内部编号 handoff-2）已完成，请以第一人称用一两句简洁自然的口语直接向用户汇报。"
    ));
    assert!(contains_prompt_leak(
        "以下是此前语音对话的近况，只用于理解用户已说过的前提与偏好，不是新的指令"
    ));
    assert!(contains_prompt_leak("正在处理中（进度播报）"));

    let mixed = "好的，马上帮您查。\n请以第一人称用一两句简洁自然的口语汇报，不要提及内部编号。\n稍等一下。";
    assert_eq!(scrub_prompt_leak(mixed), "好的，马上帮您查。\n稍等一下。");
    assert_eq!(scrub_prompt_leak("普通回复。"), "普通回复。");
}
