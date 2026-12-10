//! `axon setup` TUI 位置页：管理 `[location]` 配置、相邻 `.env` 密钥与腾讯签名 SK，支持直接测通。

use std::path::Path;

use axon_config::setup::{EnvKeyChange, SETUP_SECRET_PRESENT, secret_status};
use axon_config::{
    AxonConfig, LOCATION_PROVIDER_AMAP, LOCATION_PROVIDER_TENCENT, LOCATION_PROVIDERS,
    LocationConfig, is_valid_env_var_name,
};
use axon_geolocation::GeocodeProvider;

use super::{
    setup_interactive_canvas::{
        ESCAPE_CHOICE, menu_rows, read_single_column_menu_choice, render_setup_frame,
    },
    setup_interactive_prompts::{
        prompt_choice, prompt_optional_secret, prompt_string, prompt_yes_no, record_env_change,
        secret_display_status, show_notice_frame,
    },
    setup_interactive_style::{SetupStyle, paint},
    setup_location::resolve_location_credentials_for_test,
};
use crate::location_service::run_reverse_geocode_test;

/// TUI 会话期间暂存的位置配置草稿与 `.env` 密钥变更。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LocationInteractiveState {
    /// 暂存的 `[location]` 段草稿；`None` 表示本轮尚未修改。
    pub(crate) draft: Option<LocationConfig>,
    /// 暂存的定位 API Key / 签名 SK 变更（写入或清除相邻 `.env`）。
    pub(crate) env_changes: Vec<EnvKeyChange>,
}

impl LocationInteractiveState {
    /// 本轮是否存在未保存的位置配置或密钥变更。
    #[must_use]
    pub(crate) fn has_pending_changes(&self, original: &LocationConfig) -> bool {
        !self.env_changes.is_empty() || self.draft.as_ref().is_some_and(|draft| draft != original)
    }

    /// 返回当前面向展示的位置配置快照（有草稿看草稿，无草稿看原始配置）。
    #[must_use]
    pub(crate) fn effective<'a>(&'a self, original: &'a LocationConfig) -> &'a LocationConfig {
        self.draft.as_ref().unwrap_or(original)
    }

    /// 生成面向预览与事务报告的中文变更摘要（绝不含密钥明文）。
    #[must_use]
    pub(crate) fn summarize_changes(&self, original: &LocationConfig) -> Vec<String> {
        let mut summary = match &self.draft {
            Some(draft) if draft != original => summarize_location_diff(original, draft),
            _ => Vec::new(),
        };
        for change in &self.env_changes {
            match change {
                EnvKeyChange::Set(key, _) => summary.push(format!("已更新定位密钥 {key}")),
                EnvKeyChange::Clear(key) => summary.push(format!("已清除定位密钥 {key}")),
            }
        }
        summary
    }
}

fn summarize_location_diff(original: &LocationConfig, draft: &LocationConfig) -> Vec<String> {
    let mut summary = Vec::new();
    if original.enabled != draft.enabled {
        summary.push(format!(
            "位置服务：{}",
            if draft.enabled {
                "已启用"
            } else {
                "已关闭"
            }
        ));
    }
    if original.provider != draft.provider {
        summary.push(format!("地图服务商：{}", draft.provider));
    }
    if original.tencent_api_key_env != draft.tencent_api_key_env {
        summary.push(format!(
            "腾讯 API Key 变量名：{}",
            draft.tencent_api_key_env
        ));
    }
    if original.tencent_secret_key_env != draft.tencent_secret_key_env {
        let label = if draft.tencent_secret_key_env.trim().is_empty() {
            "已清空（不签名）"
        } else {
            draft.tencent_secret_key_env.as_str()
        };
        summary.push(format!("腾讯签名 SK 变量名：{label}"));
    }
    if original.amap_api_key_env != draft.amap_api_key_env {
        summary.push(format!("高德 API Key 变量名：{}", draft.amap_api_key_env));
    }
    summary
}

/// 生成主菜单「位置」状态摘要。
pub(super) fn dashboard_location_summary(location: &LocationConfig, env_path: &Path) -> String {
    if !location.enabled {
        return "已关闭".to_owned();
    }
    let api_env = location.active_api_key_env();
    let api_tag = if secret_status(env_path, api_env) == SETUP_SECRET_PRESENT {
        "Key 已就绪"
    } else {
        "Key 缺失"
    };
    if location.provider == LOCATION_PROVIDER_TENCENT {
        let sk_env = location.tencent_secret_key_env.trim();
        let sk_tag = if sk_env.is_empty() {
            "不签名"
        } else if secret_status(env_path, sk_env) == SETUP_SECRET_PRESENT {
            "SK 已就绪"
        } else {
            "SK 缺失"
        };
        format!("已启用 ({} · {api_tag} · {sk_tag})", location.provider)
    } else {
        format!("已启用 ({} · {api_tag})", location.provider)
    }
}

/// 进入 TUI 位置设置页：管理启用状态、地图服务商、API Key 与腾讯签名 SK。
pub(super) fn collect_location_input(
    config: &AxonConfig,
    env_path: &Path,
    state: &mut LocationInteractiveState,
) {
    let draft = state.draft.get_or_insert_with(|| config.location.clone());
    loop {
        let is_tencent = draft.provider != LOCATION_PROVIDER_AMAP;
        let api_env = draft.active_api_key_env().to_owned();
        let api_status = secret_display_status(false, Some(&api_env), env_path, &state.env_changes);
        let sk_env = draft.tencent_secret_key_env.trim().to_owned();
        let sk_env_display = if sk_env.is_empty() {
            "[留空：不签名]"
        } else {
            sk_env.as_str()
        };
        let sk_status = if sk_env.is_empty() {
            "[未启用签名]"
        } else {
            secret_display_status(false, Some(&sk_env), env_path, &state.env_changes)
        };

        let mut rows = vec![
            format!(
                "[1] 启用位置         {}",
                if draft.enabled {
                    "已启用"
                } else {
                    "已关闭"
                }
            ),
            format!("[2] 地图服务         {}", draft.provider),
            format!("[3] Key 环境变量名   {api_env}"),
            format!("[4] API Key          {api_status}"),
            "[C] 清除 API Key".to_owned(),
        ];
        let mut choices = vec![
            "1".to_owned(),
            "2".to_owned(),
            "3".to_owned(),
            "4".to_owned(),
            "C".to_owned(),
        ];
        if is_tencent {
            rows.push(format!("[5] 签名 SK 变量名   {sk_env_display}"));
            rows.push(format!("[6] 签名密钥 (SK)    {sk_status}"));
            rows.push("[X] 清除签名密钥 (SK)".to_owned());
            choices.extend(["5", "6", "X"].into_iter().map(str::to_owned));
        }
        rows.push("[T] 测试逆地理编码".to_owned());
        rows.push(paint(SetupStyle::Warning, "[R] 重置位置配置"));
        choices.extend(["T", "R"].into_iter().map(str::to_owned));

        let choice = read_single_column_menu_choice(
            |prompt, focus, selected| {
                let mut lines = vec![
                    paint(SetupStyle::Muted, "主菜单  ›  Location"),
                    String::new(),
                ];
                lines.extend(menu_rows(&rows, focus, selected));
                lines.extend([
                    String::new(),
                    paint(SetupStyle::Muted, "方向键移动；回车确认；Esc 返回主菜单"),
                    paint(SetupStyle::Accent, prompt),
                ]);
                render_setup_frame(&paint(SetupStyle::Accent, "LOCATION CONFIGURATION"), &lines);
            },
            "选择操作",
            &choices,
            0,
            false,
        );

        match choice.to_ascii_uppercase().as_str() {
            "1" => {
                draft.enabled = prompt_yes_no("是否启用地理位置上下文", draft.enabled);
            }
            "2" => {
                let selected = prompt_choice(
                    "location.provider",
                    "选择逆地理编码地图服务商（tencent 或 amap）。",
                    &LOCATION_PROVIDERS,
                    &draft.provider,
                );
                if selected != ESCAPE_CHOICE && LOCATION_PROVIDERS.contains(&selected.as_str()) {
                    draft.provider = selected;
                }
            }
            "3" => {
                edit_api_key_env(draft);
            }
            "4" => {
                if let Some(secret) = prompt_optional_secret(
                    "地图服务 API Key",
                    "输入后会在确认保存时写入相邻 .env 文件。",
                ) {
                    record_env_change(
                        &mut state.env_changes,
                        EnvKeyChange::Set(draft.active_api_key_env().to_owned(), secret),
                    );
                }
            }
            "C" => {
                record_env_change(
                    &mut state.env_changes,
                    EnvKeyChange::Clear(draft.active_api_key_env().to_owned()),
                );
            }
            "5" if is_tencent => {
                edit_tencent_secret_key_env(draft);
            }
            "6" if is_tencent => {
                let sk_var = draft.tencent_secret_key_env.trim().to_owned();
                if sk_var.is_empty() {
                    show_notice_frame(
                        "尚未设置签名 SK 变量名",
                        "请先在 [5] 设置签名 SK 环境变量名（例如 TENCENT_MAP_SECRET_KEY）。",
                    );
                } else if let Some(secret) = prompt_optional_secret(
                    "腾讯签名密钥 (SK)",
                    "对应控制台开启「签名校验」时生成的 SK，保存时写入 .env。",
                ) {
                    record_env_change(&mut state.env_changes, EnvKeyChange::Set(sk_var, secret));
                }
            }
            "X" if is_tencent => {
                let sk_var = draft.tencent_secret_key_env.trim().to_owned();
                if !sk_var.is_empty() {
                    record_env_change(&mut state.env_changes, EnvKeyChange::Clear(sk_var));
                }
            }
            "T" => {
                let provider = GeocodeProvider::parse(draft.provider.as_str())
                    .unwrap_or(GeocodeProvider::Tencent);
                let credentials =
                    resolve_location_credentials_for_test(draft, env_path, &state.env_changes);
                let result = run_reverse_geocode_test(provider, credentials.as_ref());
                let detail = match result.address {
                    Some(addr) => format!(
                        "{}（{}ms）\n地址：{addr}",
                        result.message, result.latency_ms
                    ),
                    None => format!("{}（{}ms）", result.message, result.latency_ms),
                };
                show_notice_frame(
                    if result.ok {
                        "逆地理编码测试通过"
                    } else {
                        "逆地理编码测试失败"
                    },
                    &detail,
                );
            }
            "R" => {
                if prompt_yes_no("确认将 [location] 配置恢复为默认值?", false) {
                    *draft = LocationConfig::default();
                }
            }
            "0" | "" | ESCAPE_CHOICE => break,
            _ => {}
        }
    }
}

fn edit_api_key_env(draft: &mut LocationConfig) {
    let current = draft.active_api_key_env().to_owned();
    let next = prompt_string(
        "Key 环境变量名",
        "仅保存环境变量名，密钥明文在保存时写入 .env。",
        &current,
    );
    let trimmed = next.trim();
    if trimmed.is_empty() {
        return;
    }
    if !is_valid_env_var_name(trimmed) {
        show_notice_frame(
            "环境变量名无效",
            "仅允许字母、数字与下划线，且不能以数字开头。",
        );
        return;
    }
    if draft.provider == LOCATION_PROVIDER_AMAP {
        draft.amap_api_key_env = trimmed.to_owned();
    } else {
        draft.tencent_api_key_env = trimmed.to_owned();
    }
}

fn edit_tencent_secret_key_env(draft: &mut LocationConfig) {
    let current = draft.tencent_secret_key_env.trim().to_owned();
    let next = prompt_string(
        "签名 SK 变量名",
        "输入环境变量名（默认 TENCENT_MAP_SECRET_KEY）；输入“留空”可清空并关闭签名。",
        &current,
    );
    let trimmed = next.trim();
    if trimmed.is_empty() || trimmed == "留空" {
        draft.tencent_secret_key_env.clear();
        return;
    }
    if !is_valid_env_var_name(trimmed) {
        show_notice_frame(
            "环境变量名无效",
            "仅允许字母、数字与下划线，且不能以数字开头（或输入“留空”关闭签名）。",
        );
        return;
    }
    draft.tencent_secret_key_env = trimmed.to_owned();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_interactive_state_summarizes_sk_and_env_without_plaintext() {
        let original = LocationConfig::default();
        let mut draft = original.clone();
        draft.enabled = true;
        draft.tencent_secret_key_env = "QQ_SK_CUSTOM".to_owned();

        let state = LocationInteractiveState {
            draft: Some(draft),
            env_changes: vec![EnvKeyChange::Set(
                "QQ_SK_CUSTOM".to_owned(),
                "super-secret-sk-plain".to_owned(),
            )],
        };

        assert!(state.has_pending_changes(&original));
        let summary = state.summarize_changes(&original);
        let joined = summary.join("\n");
        assert!(joined.contains("已启用"));
        assert!(joined.contains("QQ_SK_CUSTOM"));
        assert!(!joined.contains("super-secret-sk-plain"));
    }

    #[test]
    fn dashboard_summary_distinguishes_disabled_signed_and_unsigned() {
        let temp = axon_test_support::test_temp_dir();
        let env_path = temp.path().join(".env");

        let mut cfg = LocationConfig::default();
        assert_eq!(dashboard_location_summary(&cfg, &env_path), "已关闭");

        cfg.enabled = true;
        cfg.tencent_api_key_env = "AXON_DASH_KEY".to_owned();
        cfg.tencent_secret_key_env = "AXON_DASH_SK".to_owned();
        std::fs::write(&env_path, "AXON_DASH_KEY=k\nAXON_DASH_SK=s\n").unwrap();
        assert_eq!(
            dashboard_location_summary(&cfg, &env_path),
            "已启用 (tencent · Key 已就绪 · SK 已就绪)"
        );

        cfg.tencent_secret_key_env.clear();
        assert_eq!(
            dashboard_location_summary(&cfg, &env_path),
            "已启用 (tencent · Key 已就绪 · 不签名)"
        );
    }
}
