//! `axon setup` TUI 语音单供应商与单产品字段编辑器，视觉与操作对齐 LLM Provider / Model 编辑页。

use std::path::Path;

use axon_config::VoiceConfig;
use axon_config::setup::EnvKeyChange;
use axon_config::voice::{
    VOICE_CHANNEL_PROTOCOLS, VOICE_ROLE_ASR, VOICE_ROLES, default_voice_api_key_env,
    default_voice_base_url,
};

use super::{
    setup_interactive_canvas::{
        ESCAPE_CHOICE, menu_rows, read_single_column_menu_choice, render_setup_frame,
    },
    setup_interactive_prompts::{
        prompt_choice, prompt_i32, prompt_optional_secret, prompt_string, prompt_u32,
        prompt_yes_no, record_env_change, secret_display_status, show_notice_frame,
    },
    setup_interactive_style::{SetupStyle, paint},
};

fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// 生成目录内不重名的默认名称（如 `volcengine-1`）。
pub(super) fn next_unique_name(prefix: &str, existing: &[&str]) -> String {
    if !existing.contains(&prefix) {
        return prefix.to_owned();
    }
    for index in 1.. {
        let candidate = format!("{prefix}-{index}");
        if !existing.contains(&candidate.as_str()) {
            return candidate;
        }
    }
    format!("{prefix}-new")
}

/// 切换供应商协议时，仅在地址与密钥变量仍为空或上一家默认值时联动更新。
fn apply_protocol_defaults(channel: &mut axon_config::VoiceChannelConfig, next_protocol: &str) {
    let prev_url = default_voice_base_url(&channel.protocol);
    let prev_env = default_voice_api_key_env(&channel.protocol);
    let cur_url = channel.base_url.trim();
    let cur_env = channel.api_key_env.as_deref().map(str::trim).unwrap_or("");

    let replace_url = cur_url.is_empty() || prev_url.is_some_and(|url| cur_url == url);
    let replace_env = cur_env.is_empty() || prev_env.is_some_and(|env| cur_env == env);

    channel.protocol = next_protocol.to_owned();
    if replace_url && let Some(next_url) = default_voice_base_url(next_protocol) {
        channel.base_url = next_url.to_owned();
    }
    if replace_env && let Some(next_env) = default_voice_api_key_env(next_protocol) {
        channel.api_key_env = Some(next_env.to_owned());
    }
}

/// 单个语音供应商的交互编辑循环；若渠道被删除则立即返回。
pub(super) fn edit_voice_channel(
    draft: &mut VoiceConfig,
    env_path: &Path,
    env_changes: &mut Vec<EnvKeyChange>,
    index: usize,
) {
    while let Some(channel) = draft.channels.get(index).cloned() {
        let key_env_display = channel
            .api_key_env
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| default_voice_api_key_env(&channel.protocol))
            .unwrap_or("[未设置]");
        let api_key_status = secret_display_status(
            channel.api_key.is_some(),
            channel.api_key_env.as_deref(),
            env_path,
            env_changes,
        );
        let base_display = if channel.base_url.trim().is_empty() {
            "[未填写]"
        } else {
            channel.base_url.as_str()
        };
        let choices = ["1", "2", "3", "4", "5", "6", "7", "8", "C", "D"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let choice = read_single_column_menu_choice(
            |prompt, focus, selected| {
                let fields = menu_rows(
                    &[
                        format!("[1] 供应商标识       {}", channel.name),
                        format!("[2] 语音供应商       {}", channel.protocol),
                        format!("[3] WebSocket 地址   {base_display}"),
                        format!("[4] Key 环境变量名   {key_env_display}"),
                        format!("[5] API Key          {api_key_status}"),
                        format!(
                            "[6] 启用状态         {}",
                            if channel.enabled {
                                "已启用"
                            } else {
                                "已停用"
                            }
                        ),
                        format!("[7] 优先级(高级)     {}", channel.priority),
                        format!("[8] 权重(高级)       {}", channel.weight),
                        "[C] 清除 API Key".to_owned(),
                        paint(SetupStyle::Error, "[D] 删除此供应商（连带名下产品）"),
                    ],
                    focus,
                    selected,
                );
                let mut lines = vec![
                    paint(
                        SetupStyle::Muted,
                        format!("主菜单  ›  Voice  ›  语音供应商  ›  [{}]", channel.name),
                    ),
                    String::new(),
                ];
                lines.extend(fields);
                lines.extend([
                    String::new(),
                    paint(
                        SetupStyle::Muted,
                        "方向键移动；回车确认；Esc 返回语音供应商目录",
                    ),
                    paint(SetupStyle::Accent, prompt),
                ]);
                render_setup_frame(
                    &paint(SetupStyle::Accent, "VOICE PROVIDER CONFIGURATION"),
                    &lines,
                );
            },
            "选择操作",
            &choices,
            0,
            false,
        );
        match choice.to_ascii_lowercase().as_str() {
            "1" => {
                let next_name = prompt_string(
                    "供应商标识",
                    "语音供应商唯一标识；改名会自动同步名下语音产品的归属。",
                    &channel.name,
                );
                rename_channel_in_draft(draft, index, &next_name);
            }
            "2" => {
                let protocol = prompt_choice(
                    "语音供应商",
                    "选择语音供应商协议（火山引擎或阿里百炼）。",
                    &VOICE_CHANNEL_PROTOCOLS,
                    &channel.protocol,
                );
                if protocol != ESCAPE_CHOICE {
                    apply_protocol_defaults(&mut draft.channels[index], &protocol);
                }
            }
            "3" => {
                draft.channels[index].base_url = prompt_string(
                    "接口地址",
                    "火山引擎填 wss://openspeech.bytedance.com 即可同时承载 ASR 与 TTS；请勿使用 https://ark.cn-beijing.volces.com/api/v3。",
                    &channel.base_url,
                );
            }
            "4" => {
                let default_env = channel
                    .api_key_env
                    .as_deref()
                    .or_else(|| default_voice_api_key_env(&channel.protocol))
                    .unwrap_or("ARK_KEY");
                let value = prompt_string(
                    "Key 环境变量名",
                    "密钥环境变量名称（仅保存变量名，明文写入 .env）。",
                    default_env,
                );
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    draft.channels[index].api_key_env = None;
                } else if is_valid_env_name(trimmed) {
                    draft.channels[index].api_key_env = Some(trimmed.to_owned());
                } else {
                    show_notice_frame(
                        "环境变量名无效",
                        "仅允许字母、数字与下划线，且不能以数字开头。",
                    );
                }
            }
            "5" => {
                if let Some(secret) = prompt_optional_secret(
                    "语音供应商 API Key",
                    "输入后会在确认保存时写入相邻 .env 文件。",
                ) {
                    draft.channels[index].api_key = None;
                    let env_name = ensure_env_name_for_channel(draft, index);
                    record_env_change(env_changes, EnvKeyChange::Set(env_name, secret));
                }
            }
            "6" => {
                draft.channels[index].enabled =
                    prompt_yes_no("是否启用该语音供应商", channel.enabled);
            }
            "7" => {
                draft.channels[index].priority =
                    prompt_i32("路由优先级", "数值越大越优先。", channel.priority);
            }
            "8" => {
                draft.channels[index].weight = prompt_u32(
                    "路由权重",
                    "同优先级供应商权重（至少为 1）。",
                    channel.weight.max(1),
                )
                .max(1);
            }
            "c" => {
                draft.channels[index].api_key = None;
                let env_name = ensure_env_name_for_channel(draft, index);
                record_env_change(env_changes, EnvKeyChange::Clear(env_name));
            }
            "d" => {
                let owned = draft
                    .models
                    .iter()
                    .filter(|model| model.channel == channel.name)
                    .count();
                let confirm = format!(
                    "影响：删除语音供应商 '{}' 及其名下 {} 条语音产品。确认删除?",
                    channel.name, owned
                );
                if prompt_yes_no(&confirm, false) {
                    let _ = draft.remove_channel_profile(&channel.name);
                    break;
                }
            }
            "0" | "" | ESCAPE_CHOICE => break,
            _ => {}
        }
    }
}

/// 单个语音产品的交互编辑循环；若产品被删除则立即返回。
pub(super) fn edit_voice_model(draft: &mut VoiceConfig, index: usize) {
    while let Some(model) = draft.models.get(index).cloned() {
        let is_asr = model.role == VOICE_ROLE_ASR;
        let id_display = if model.id.trim().is_empty() {
            "[未填写]"
        } else {
            model.id.as_str()
        };
        let voice_display = if model.voice.trim().is_empty() {
            "[必填，未填写]"
        } else {
            model.voice.as_str()
        };

        let mut rows = vec![
            format!("[1] 产品名称         {}", model.name),
            format!("[2] 能力类型         {}", model.role),
            format!("[3] 产品 ID          {id_display}"),
            format!("[4] 所属供应商       {}", model.channel),
        ];
        let mut choices = vec![
            "1".to_owned(),
            "2".to_owned(),
            "3".to_owned(),
            "4".to_owned(),
        ];
        if !is_asr {
            rows.push(format!("[5] 音色标识         {voice_display}"));
            rows.push(format!("[6] 语速 (-50..100)  {}", model.speech_rate));
            rows.push(format!("[7] 优先级(高级)     {}", model.priority));
            rows.push(format!("[8] 权重(高级)       {}", model.weight));
            choices.extend(["5", "6", "7", "8"].into_iter().map(str::to_owned));
        } else {
            rows.push(format!("[5] 优先级(高级)     {}", model.priority));
            rows.push(format!("[6] 权重(高级)       {}", model.weight));
            choices.extend(["5", "6"].into_iter().map(str::to_owned));
        }
        rows.push(paint(SetupStyle::Error, "[D] 删除此语音产品"));
        choices.push("D".to_owned());

        let choice = read_single_column_menu_choice(
            |prompt, focus, selected| {
                let fields = menu_rows(&rows, focus, selected);
                let mut lines = vec![
                    paint(
                        SetupStyle::Muted,
                        format!("主菜单  ›  Voice  ›  语音产品  ›  [{}]", model.name),
                    ),
                    String::new(),
                ];
                lines.extend(fields);
                lines.extend([
                    String::new(),
                    paint(
                        SetupStyle::Muted,
                        "方向键移动；回车确认；Esc 返回语音产品目录",
                    ),
                    paint(SetupStyle::Accent, prompt),
                ]);
                render_setup_frame(
                    &paint(SetupStyle::Accent, "VOICE PRODUCT CONFIGURATION"),
                    &lines,
                );
            },
            "选择操作",
            &choices,
            0,
            false,
        );
        match choice.to_ascii_lowercase().as_str() {
            "1" => {
                let next_name = prompt_string("产品名称", "语音产品段内唯一路由名。", &model.name);
                rename_model_in_draft(draft, index, &next_name);
            }
            "2" => {
                let role = prompt_choice(
                    "语音能力",
                    "选择语音产品能力类型（asr 语音识别 / tts 语音合成）。",
                    &VOICE_ROLES,
                    &model.role,
                );
                if role != ESCAPE_CHOICE {
                    if role == VOICE_ROLE_ASR {
                        draft.models[index].voice.clear();
                        draft.models[index].speech_rate = 0;
                    }
                    draft.models[index].role = role;
                }
            }
            "3" => {
                draft.models[index].id = prompt_string(
                    "产品 ID / Resource-Id",
                    "如 seed-tts-2.0、volc.seedasr.sauc.duration、qwen-audio-3.1-tts-plus 等。",
                    &model.id,
                );
            }
            "4" => set_voice_model_channel(draft, index, &model.channel),
            "5" if !is_asr => {
                draft.models[index].voice =
                    prompt_string("音色标识", "语音合成（TTS）必填官方音色 ID。", &model.voice);
            }
            "6" if !is_asr => {
                draft.models[index].speech_rate =
                    prompt_i32("语速", "取值范围 -50 到 100，0 为默认。", model.speech_rate)
                        .clamp(-50, 100);
            }
            "5" if is_asr => {
                draft.models[index].priority =
                    prompt_i32("路由优先级", "数值越大越优先。", model.priority);
            }
            "6" if is_asr => {
                draft.models[index].weight = prompt_u32(
                    "路由权重",
                    "同优先级内权重（至少为 1）。",
                    model.weight.max(1),
                )
                .max(1);
            }
            "7" if !is_asr => {
                draft.models[index].priority =
                    prompt_i32("路由优先级", "数值越大越优先。", model.priority);
            }
            "8" if !is_asr => {
                draft.models[index].weight = prompt_u32(
                    "路由权重",
                    "同优先级内权重（至少为 1）。",
                    model.weight.max(1),
                )
                .max(1);
            }
            "d" => {
                let confirm = format!("确认删除语音产品 '{}'?", model.name);
                if prompt_yes_no(&confirm, false) {
                    draft.models.remove(index);
                    break;
                }
            }
            "0" | "" | ESCAPE_CHOICE => break,
            _ => {}
        }
    }
}

fn set_voice_model_channel(draft: &mut VoiceConfig, index: usize, current: &str) {
    let names: Vec<String> = draft
        .channels
        .iter()
        .map(|channel| channel.name.clone())
        .collect();
    if names.is_empty() {
        return;
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let selected = prompt_choice(
        "所属语音供应商",
        "选择该产品所属的语音供应商。",
        &refs,
        current,
    );
    if selected != ESCAPE_CHOICE {
        draft.models[index].channel = selected;
    }
}

fn ensure_env_name_for_channel(draft: &mut VoiceConfig, index: usize) -> String {
    if let Some(existing) = draft.channels[index]
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return existing.to_owned();
    }
    let fallback = default_voice_api_key_env(&draft.channels[index].protocol)
        .unwrap_or("VOICE_API_KEY")
        .to_owned();
    draft.channels[index].api_key_env = Some(fallback.clone());
    fallback
}

/// 在草稿内安全重命名语音供应商并同步名下产品归属。
pub(super) fn rename_channel_in_draft(
    draft: &mut VoiceConfig,
    index: usize,
    next_name: &str,
) -> bool {
    let trimmed = next_name.trim();
    if trimmed.is_empty() || index >= draft.channels.len() {
        return false;
    }
    let previous = draft.channels[index].name.clone();
    if trimmed == previous {
        return false;
    }
    if draft
        .channels
        .iter()
        .enumerate()
        .any(|(at, item)| at != index && item.name == trimmed)
    {
        return false;
    }
    draft.channels[index].name = trimmed.to_owned();
    for model in &mut draft.models {
        if model.channel == previous {
            model.channel = trimmed.to_owned();
        }
    }
    true
}

/// 在草稿内安全重命名语音产品（防重名）。
pub(super) fn rename_model_in_draft(
    draft: &mut VoiceConfig,
    index: usize,
    next_name: &str,
) -> bool {
    let trimmed = next_name.trim();
    if trimmed.is_empty() || index >= draft.models.len() {
        return false;
    }
    if trimmed == draft.models[index].name {
        return false;
    }
    if draft
        .models
        .iter()
        .enumerate()
        .any(|(at, item)| at != index && item.name == trimmed)
    {
        return false;
    }
    draft.models[index].name = trimmed.to_owned();
    true
}

/// 比较原配置与草稿，生成面向用户的中文语音变更摘要。
pub(super) fn summarize_voice_diff(original: &VoiceConfig, draft: &VoiceConfig) -> Vec<String> {
    let mut summary = Vec::new();
    if original.normalized_front_model() != draft.normalized_front_model() {
        match draft.normalized_front_model() {
            Some(model) => summary.push(format!("已设置语音前台模型为 {model}")),
            None => summary.push("已恢复语音前台模型为自动回退默认模型".to_owned()),
        }
    }
    for channel in &draft.channels {
        match original
            .channels
            .iter()
            .find(|old| old.name == channel.name)
        {
            None => summary.push(format!("已新增语音供应商 {}", channel.name)),
            Some(old) if old != channel => {
                summary.push(format!("已更新语音供应商 {}", channel.name))
            }
            Some(_) => {}
        }
    }
    for old in &original.channels {
        if !draft.channels.iter().any(|cur| cur.name == old.name) {
            summary.push(format!("已移除语音供应商 {}", old.name));
        }
    }
    for model in &draft.models {
        match original.models.iter().find(|old| old.name == model.name) {
            None => summary.push(format!("已新增语音产品 {}", model.name)),
            Some(old) if old != model => summary.push(format!("已更新语音产品 {}", model.name)),
            Some(_) => {}
        }
    }
    for old in &original.models {
        if !draft.models.iter().any(|cur| cur.name == old.name) {
            summary.push(format!("已移除语音产品 {}", old.name));
        }
    }
    if summary.is_empty() && original != draft {
        summary.push("已调整语音配置顺序".to_owned());
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_config::{VoiceChannelConfig, VoiceModelConfig};

    #[test]
    fn unique_name_skips_existing_entries() {
        assert_eq!(next_unique_name("volcengine", &[]), "volcengine");
        assert_eq!(
            next_unique_name("volcengine", &["volcengine", "volcengine-1"]),
            "volcengine-2"
        );
    }

    #[test]
    fn apply_protocol_defaults_updates_only_untouched_defaults() {
        let mut channel = VoiceChannelConfig {
            name: "volcengine".to_owned(),
            base_url: "wss://openspeech.bytedance.com".to_owned(),
            api_key_env: Some("ARK_KEY".to_owned()),
            ..VoiceChannelConfig::default()
        };
        apply_protocol_defaults(&mut channel, "dashscope");
        assert_eq!(
            channel.base_url,
            "wss://dashscope.aliyuncs.com/api-ws/v1/inference"
        );
        assert_eq!(channel.api_key_env.as_deref(), Some("DASHSCOPE_API_KEY"));

        channel.base_url = "wss://custom.invalid/voice".to_owned();
        channel.api_key_env = Some("MY_KEY".to_owned());
        apply_protocol_defaults(&mut channel, "volcengine-ark-multimodal");
        assert_eq!(channel.base_url, "wss://custom.invalid/voice");
        assert_eq!(channel.api_key_env.as_deref(), Some("MY_KEY"));
    }

    #[test]
    fn rename_channel_syncs_owned_models_and_rejects_duplicate() {
        let mut draft = VoiceConfig {
            channels: vec![
                VoiceChannelConfig {
                    name: "a".to_owned(),
                    ..VoiceChannelConfig::default()
                },
                VoiceChannelConfig {
                    name: "b".to_owned(),
                    ..VoiceChannelConfig::default()
                },
            ],
            models: vec![VoiceModelConfig {
                name: "m1".to_owned(),
                channel: "a".to_owned(),
                ..VoiceModelConfig::default()
            }],
            ..VoiceConfig::default()
        };
        assert!(!rename_channel_in_draft(&mut draft, 0, "b"));
        assert!(rename_channel_in_draft(&mut draft, 0, "a-renamed"));
        assert_eq!(draft.channels[0].name, "a-renamed");
        assert_eq!(draft.models[0].channel, "a-renamed");
    }

    #[test]
    fn summarize_diff_reports_added_updated_and_removed_entries() {
        let original = VoiceConfig {
            channels: vec![VoiceChannelConfig {
                name: "old-ch".to_owned(),
                ..VoiceChannelConfig::default()
            }],
            models: vec![VoiceModelConfig {
                name: "old-m".to_owned(),
                channel: "old-ch".to_owned(),
                ..VoiceModelConfig::default()
            }],
            ..VoiceConfig::default()
        };
        let draft = VoiceConfig {
            channels: vec![VoiceChannelConfig {
                name: "new-ch".to_owned(),
                ..VoiceChannelConfig::default()
            }],
            models: vec![],
            ..VoiceConfig::default()
        };
        let summary = summarize_voice_diff(&original, &draft);
        assert!(summary.contains(&"已新增语音供应商 new-ch".to_owned()));
        assert!(summary.contains(&"已移除语音供应商 old-ch".to_owned()));
        assert!(summary.contains(&"已移除语音产品 old-m".to_owned()));
    }
}
