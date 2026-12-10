//! `axon setup` TUI 语音页：目录式管理多渠道与多模型，体验对齐 LLM Providers / Models。
//!
//! 本模块维护一份内存草稿 [`VoiceInteractiveState`]（含 `VoiceConfig` 草稿与 `.env` 密钥变更），
//! 允许用户在同一轮 `axon setup` 中自由新增、编辑、改名、启停、配置密钥或移除多条语音渠道与模型；
//! 按 `[S]` 时统一校验并交由 `SetupTransaction` 原子提交，按 `Esc` / `[Q]` 取消则零写入。

use std::path::Path;

use axon_config::setup::EnvKeyChange;
use axon_config::{AxonConfig, VoiceChannelConfig, VoiceConfig, VoiceModelConfig};

use super::{
    setup_interactive_canvas::{
        ESCAPE_CHOICE, menu_rows, read_single_column_menu_choice, render_setup_frame,
    },
    setup_interactive_prompts::{prompt_yes_no, show_notice_frame},
    setup_interactive_style::{SetupStyle, paint},
    setup_interactive_voice_editors::{
        edit_voice_channel, edit_voice_model, next_unique_name, summarize_voice_diff,
    },
};

const NEW_ITEM_CHOICE: &str = "N";

/// TUI 会话期间暂存的语音配置草稿与 `.env` 密钥变更。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct VoiceInteractiveState {
    /// 暂存的 `[voice]` 段草稿；`None` 表示本轮尚未修改。
    pub(crate) draft: Option<VoiceConfig>,
    /// 暂存的语音渠道密钥变更（写入或清除相邻 `.env`）。
    pub(crate) env_changes: Vec<EnvKeyChange>,
}

impl VoiceInteractiveState {
    /// 本轮是否存在未保存的语音配置或密钥变更。
    #[must_use]
    pub(crate) fn has_pending_changes(&self, original: &VoiceConfig) -> bool {
        !self.env_changes.is_empty() || self.draft.as_ref().is_some_and(|draft| draft != original)
    }

    /// 返回当前面向展示的语音配置快照（有草稿看草稿，无草稿看原始配置）。
    #[must_use]
    pub(crate) fn effective<'a>(&'a self, original: &'a VoiceConfig) -> &'a VoiceConfig {
        self.draft.as_ref().unwrap_or(original)
    }

    /// 生成面向预览与事务报告的中文变更摘要（绝不含密钥明文）。
    #[must_use]
    pub(crate) fn summarize_changes(&self, original: &VoiceConfig) -> Vec<String> {
        let mut summary = match &self.draft {
            Some(draft) if draft != original => summarize_voice_diff(original, draft),
            _ => Vec::new(),
        };
        for change in &self.env_changes {
            match change {
                EnvKeyChange::Set(key, _) => summary.push(format!("已更新语音密钥 {key}")),
                EnvKeyChange::Clear(key) => summary.push(format!("已清除语音密钥 {key}")),
            }
        }
        summary
    }
}

/// 进入 TUI 语音主菜单：管理渠道目录、模型目录或整段重置。
pub(super) fn collect_voice_input(
    config: &AxonConfig,
    env_path: &Path,
    state: &mut VoiceInteractiveState,
) {
    let draft = state.draft.get_or_insert_with(|| config.voice.clone());
    loop {
        let channels_count = draft.channels.len();
        let models_count = draft.models.len();
        let choices = ["1", "2", "3", "R"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let choice = read_single_column_menu_choice(
            |prompt, focus, selected| {
                render_voice_home(draft, config, prompt, focus, selected);
            },
            "选择操作",
            &choices,
            0,
            false,
        );
        match choice.to_ascii_uppercase().as_str() {
            "1" => collect_voice_channel_catalog(draft, env_path, &mut state.env_changes),
            "2" => collect_voice_model_catalog(draft),
            "3" => collect_voice_front_model(draft, config),
            "R" => {
                if (channels_count > 0 || models_count > 0 || draft.front_model.is_some())
                    && prompt_yes_no(
                        "影响：清空全部语音渠道、语音模型与前台快脑配置。确认重置语音配置?",
                        false,
                    )
                {
                    *draft = VoiceConfig::default();
                }
            }
            "0" | "" | ESCAPE_CHOICE => break,
            _ => {}
        }
    }
}

fn collect_voice_front_model(draft: &mut VoiceConfig, config: &AxonConfig) {
    let mut text_models: Vec<String> = Vec::new();
    for model in config
        .models
        .iter()
        .filter(|model| config.model_is_enabled(model) && !model.supports_embedding)
    {
        let label = if model.name.trim().is_empty() {
            model.id.trim()
        } else {
            model.name.trim()
        };
        if !label.is_empty() && !text_models.iter().any(|existing| existing == label) {
            text_models.push(label.to_owned());
        }
    }
    let default_label = if config.agent.default_model.trim().is_empty() {
        "自动回退默认模型".to_owned()
    } else {
        format!("自动回退默认模型 ({})", config.agent.default_model.trim())
    };
    let mut labels = vec![format!("[1] {default_label}")];
    let mut values = vec!["1".to_owned()];
    for (offset, name) in text_models.iter().enumerate() {
        let idx = offset + 2;
        labels.push(format!("[{idx}] {name}"));
        values.push(idx.to_string());
    }
    let choice = read_single_column_menu_choice(
        |prompt, focus, selected| {
            let mut lines = vec![
                paint(SetupStyle::Muted, "主菜单  ›  Voice  ›  语音前台模型"),
                String::new(),
            ];
            lines.extend(menu_rows(&labels, focus, selected));
            lines.extend([
                String::new(),
                paint(
                    SetupStyle::Muted,
                    "留空自动使用 default_model + 轻量人格提示词与无/低思考强度",
                ),
                paint(SetupStyle::Muted, "方向键移动；回车确认；Esc 返回语音菜单"),
                paint(SetupStyle::Accent, prompt),
            ]);
            render_setup_frame(&paint(SetupStyle::Accent, "VOICE FRONT MODEL"), &lines);
        },
        "选择语音前台模型",
        &values,
        0,
        false,
    );
    match choice.as_str() {
        "" | ESCAPE_CHOICE => {}
        "1" => draft.front_model = None,
        other => {
            if let Some(index) = other
                .parse::<usize>()
                .ok()
                .and_then(|value| value.checked_sub(2))
                && let Some(selected) = text_models.get(index)
            {
                draft.front_model = Some(selected.clone());
            }
        }
    }
}

fn render_voice_home(
    voice: &VoiceConfig,
    config: &AxonConfig,
    prompt: &str,
    focus: usize,
    selected: Option<usize>,
) {
    let front_display = match voice.normalized_front_model() {
        Some(model) => model.to_owned(),
        None if config.agent.default_model.trim().is_empty() => "自动回退默认模型".to_owned(),
        None => format!("自动回退 ({})", config.agent.default_model.trim()),
    };
    let mut lines = vec![
        paint(SetupStyle::Muted, "主菜单  ›  Voice"),
        String::new(),
        format!(
            "  状态     : {}",
            if voice.is_available() {
                "已配置"
            } else {
                "未配置"
            }
        ),
        format!("  前台模型 : {front_display}"),
        format!("  渠道     : {} 个", voice.channels.len()),
        format!("  模型     : {} 个", voice.models.len()),
    ];
    for channel in voice.channels.iter().take(4) {
        let flag = if channel.enabled { "启用" } else { "停用" };
        lines.push(format!(
            "    - {} [{} / {}]",
            channel.name, channel.protocol, flag
        ));
    }
    if voice.channels.len() > 4 {
        lines.push(format!("    ... 共 {} 个语音渠道", voice.channels.len()));
    }
    lines.push(String::new());
    lines.extend(menu_rows(
        &[
            format!("[1] 语音渠道目录 ({})", voice.channels.len()),
            format!("[2] 语音模型目录 ({})", voice.models.len()),
            format!("[3] 语音前台模型 ({front_display})"),
            paint(SetupStyle::Warning, "[R] 重置全部语音配置"),
        ],
        focus,
        selected,
    ));
    lines.extend([
        String::new(),
        paint(SetupStyle::Muted, "方向键移动；回车确认；Esc 返回主菜单"),
        paint(SetupStyle::Accent, prompt),
    ]);
    render_setup_frame(&paint(SetupStyle::Accent, "VOICE CONFIGURATION"), &lines);
}

fn collect_voice_channel_catalog(
    draft: &mut VoiceConfig,
    env_path: &Path,
    env_changes: &mut Vec<EnvKeyChange>,
) {
    loop {
        let mut labels = draft
            .channels
            .iter()
            .enumerate()
            .map(|(index, channel)| {
                let owned = draft
                    .models
                    .iter()
                    .filter(|model| model.channel == channel.name)
                    .count();
                let flag = if channel.enabled { "启用" } else { "停用" };
                format!(
                    "[{}] {} / {} ({flag} · {owned} 条模型)",
                    index + 1,
                    channel.name,
                    channel.protocol
                )
            })
            .collect::<Vec<_>>();
        labels.push("[N] 新增语音渠道".to_owned());

        let values = (1..=draft.channels.len())
            .map(|index| index.to_string())
            .chain(std::iter::once(NEW_ITEM_CHOICE.to_owned()))
            .collect::<Vec<_>>();
        let choice = read_single_column_menu_choice(
            |prompt, focus, selected| {
                let mut lines = vec![
                    paint(SetupStyle::Muted, "主菜单  ›  Voice  ›  语音渠道"),
                    String::new(),
                ];
                lines.extend(menu_rows(&labels, focus, selected));
                lines.extend([
                    String::new(),
                    paint(SetupStyle::Muted, "方向键移动；回车确认；Esc 返回语音菜单"),
                    paint(SetupStyle::Accent, prompt),
                ]);
                render_setup_frame(&paint(SetupStyle::Accent, "VOICE CHANNELS CATALOG"), &lines);
            },
            "选择语音渠道",
            &values,
            0,
            false,
        );
        match choice.as_str() {
            NEW_ITEM_CHOICE => {
                let existing: Vec<&str> = draft
                    .channels
                    .iter()
                    .map(|item| item.name.as_str())
                    .collect();
                let name = next_unique_name("volcengine", &existing);
                let mut created = VoiceChannelConfig {
                    name,
                    ..VoiceChannelConfig::default()
                };
                if let Some(url) = axon_config::voice::default_voice_base_url(&created.protocol) {
                    created.base_url = url.to_owned();
                }
                if let Some(env) = axon_config::voice::default_voice_api_key_env(&created.protocol)
                {
                    created.api_key_env = Some(env.to_owned());
                }
                draft.channels.push(created);
                let index = draft.channels.len() - 1;
                edit_voice_channel(draft, env_path, env_changes, index);
            }
            "" | ESCAPE_CHOICE => break,
            _ => {
                let Some(index) = choice
                    .parse::<usize>()
                    .ok()
                    .and_then(|value| value.checked_sub(1))
                else {
                    continue;
                };
                if index < draft.channels.len() {
                    edit_voice_channel(draft, env_path, env_changes, index);
                }
            }
        }
    }
}

fn collect_voice_model_catalog(draft: &mut VoiceConfig) {
    loop {
        let mut labels = draft
            .models
            .iter()
            .enumerate()
            .map(|(index, model)| {
                format!(
                    "[{}] {} [{}] / {}",
                    index + 1,
                    model.name,
                    model.role,
                    model.channel
                )
            })
            .collect::<Vec<_>>();
        labels.push("[N] 新增语音模型".to_owned());

        let values = (1..=draft.models.len())
            .map(|index| index.to_string())
            .chain(std::iter::once(NEW_ITEM_CHOICE.to_owned()))
            .collect::<Vec<_>>();
        let choice = read_single_column_menu_choice(
            |prompt, focus, selected| {
                let mut lines = vec![
                    paint(SetupStyle::Muted, "主菜单  ›  Voice  ›  语音模型"),
                    String::new(),
                ];
                lines.extend(menu_rows(&labels, focus, selected));
                lines.extend([
                    String::new(),
                    paint(SetupStyle::Muted, "方向键移动；回车确认；Esc 返回语音菜单"),
                    paint(SetupStyle::Accent, prompt),
                ]);
                render_setup_frame(&paint(SetupStyle::Accent, "VOICE MODELS CATALOG"), &lines);
            },
            "选择语音模型",
            &values,
            0,
            false,
        );
        match choice.as_str() {
            NEW_ITEM_CHOICE => {
                let Some(default_channel) = draft.channels.first().map(|item| item.name.clone())
                else {
                    show_notice_frame(
                        "需要先配置语音渠道",
                        "请先在「语音渠道目录」中新增至少一个语音渠道，再添加语音模型。",
                    );
                    continue;
                };
                let existing: Vec<&str> =
                    draft.models.iter().map(|item| item.name.as_str()).collect();
                let name = next_unique_name("voice-model", &existing);
                draft.models.push(VoiceModelConfig {
                    name,
                    channel: default_channel,
                    ..VoiceModelConfig::default()
                });
                let index = draft.models.len() - 1;
                edit_voice_model(draft, index);
            }
            "" | ESCAPE_CHOICE => break,
            _ => {
                let Some(index) = choice
                    .parse::<usize>()
                    .ok()
                    .and_then(|value| value.checked_sub(1))
                else {
                    continue;
                };
                if index < draft.models.len() {
                    edit_voice_model(draft, index);
                }
            }
        }
    }
}
