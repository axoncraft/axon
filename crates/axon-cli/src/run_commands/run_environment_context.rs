//! 本轮动态环境上下文的组装与字段提取。
//!
//! 会话车道标识与全局通知会话只作为事实字段注入，不在提示词里写死任何命令用法：
//! 用法由技能与文档解释，命令面变化时这里不需要跟着改。
//!
//! 子代理模型目录与思考强度档位同样只作为事实注入：把它们放进环境上下文，
//! 模型才可能在 `spawn_agent` 上显式选型；清单与工具实际接受的值域由同一个
//! 来源生成，避免通告一套、执行另一套。

use axon_client_identity::ClientChannel;
use chrono::Local;
use std::time::{SystemTime, UNIX_EPOCH};

/// 组装本轮动态环境上下文。
///
/// 会话车道标识与全局通知会话只作为**事实字段**注入，不在提示词里写死任何命令用法：
/// 用法由技能与文档解释，命令面变化时这里不需要跟着改。
///
/// `delegatable_models` 为空表示本轮不注入模型目录：子代理身份不能创建子代理，
/// 因此不需要这份选型事实。
pub(super) fn cli_environment_context(
    transport_context: Option<&serde_json::Value>,
    notification_chat_id: Option<&str>,
    delegatable_models: &[String],
) -> axon_agent_runtime::EnvironmentContext {
    let field = |key: &str| {
        transport_context
            .and_then(|value| value.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let now = SystemTime::now();
    let utc_now_ms = now.duration_since(UNIX_EPOCH).map_or(0, |duration| {
        duration.as_millis().try_into().unwrap_or(u64::MAX)
    });
    let local_now: chrono::DateTime<Local> = now.into();
    let timezone_name = local_now.format("%Z").to_string();

    // 移动端判定只看本轮来源：同一条会话被 App 续聊时，这一轮就该按手机屏幕约束。
    let origin_channel = field("originChannel").or_else(|| field("channel"));
    let app_mode = ClientChannel::parse(origin_channel.as_deref()) == ClientChannel::App;
    axon_agent_runtime::EnvironmentContext {
        utc_now_ms,
        local_time: Some(local_now.format("%Y-%m-%d %H:%M:%S").to_string()),
        timezone_name: (!timezone_name.trim().is_empty()).then_some(timezone_name),
        local_offset_minutes: Some(local_now.offset().local_minus_utc() / 60),
        platform: std::env::consts::OS.to_owned(),
        architecture: std::env::consts::ARCH.to_owned(),
        /*
         * 本轮来源渠道：`originChannel` 是 daemon 按「客户端优先、没有客户端退回来源渠道」
         * 算出的轮次事实，与 `turn_metrics.origin_channel` 同一个口径。旧载荷没有该键时
         * 退回车道渠道，行为与改造前一致。
         */
        origin_channel,
        /*
         * 会话车道标识：与客户端订阅、查询与作答校验用的是同一个串。
         *
         * 唯一来源是投递信封的 `primarySessionId`，即 daemon 按「工作区、受众、渠道、
         * 投递目标」四元组规范化后派生的车道键（`session_id_for_route`）。缺这个字段
         * 就不注入：模型宁可不指名，也不该拿猜出来的串去写记录。
         */
        session_id: field("primarySessionId"),
        session_destination: field("destination"),
        session_workspace: field("workspaceId"),
        notification_chat_id: notification_chat_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        delegatable_models: delegatable_models.to_vec(),
        reasoning_effort_tiers: axon_config::REASONING_EFFORT_VALUES
            .iter()
            .map(|value| (*value).to_owned())
            .collect(),
        voice_mode: transport_context
            .and_then(|value| value.get("voice"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
        app_mode,
        client_location: field("resolvedClientLocation"),
        daemon_location: field("resolvedDaemonLocation"),
    }
}

#[cfg(test)]
mod tests {
    use super::cli_environment_context;

    #[test]
    fn transport_voice_flag_drives_voice_mode_in_environment_context() {
        let off = cli_environment_context(None, None, &[]);
        assert!(!off.voice_mode);

        let on_ctx = serde_json::json!({ "voice": true, "channel": "desktop" });
        let on = cli_environment_context(Some(&on_ctx), None, &[]);
        assert!(on.voice_mode);
        assert!(on.render().contains("voice_mode: true"));
    }

    #[test]
    fn app_origin_channel_drives_app_mode_in_environment_context() {
        let ctx = serde_json::json!({ "originChannel": "app", "channel": "desktop" });
        let context = cli_environment_context(Some(&ctx), None, &[]);
        assert!(context.app_mode);
        assert!(context.render().contains("app_mode: true"));
    }

    #[test]
    fn desktop_origin_keeps_app_mode_off_even_on_app_lane() {
        let ctx = serde_json::json!({ "originChannel": "desktop", "channel": "app" });
        let context = cli_environment_context(Some(&ctx), None, &[]);
        assert!(!context.app_mode, "判定看本轮来源，不看车道渠道");
    }

    #[test]
    fn resolved_locations_are_projected_into_environment_context() {
        let ctx = serde_json::json!({
            "resolvedClientLocation": "上海市静安区南京西路街道",
            "resolvedDaemonLocation": "上海市浦东新区陆家嘴街道",
        });
        let context = cli_environment_context(Some(&ctx), None, &[]);
        let rendered = context.render();
        assert!(rendered.contains("client_location: 上海市静安区南京西路街道"));
        assert!(rendered.contains("daemon_location: 上海市浦东新区陆家嘴街道"));
        assert!(!rendered.contains("shell:"));
        assert!(!rendered.contains("terminal:"));
    }
}
