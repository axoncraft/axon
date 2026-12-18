use axon_config::ConfigValueKind;

pub(super) fn key_detail(key: &str) -> Option<&'static str> {
    agent_key_detail(key)
        .or_else(|| channel_balancer_key_detail(key))
        .or_else(|| memory_key_detail(key))
        .or_else(|| remote_key_detail(key))
        .or_else(|| voice_key_detail(key))
        .or_else(|| location_key_detail(key))
        .or_else(|| tui_key_detail(key))
}

fn agent_key_detail(key: &str) -> Option<&'static str> {
    match key {
        "agent.default_model" => Some("主 Agent 固定使用的模型别名或模型 ID。"),
        "agent.fast_model" => Some("delegate_to_fast 使用的快速模型别名或模型 ID。"),
        "agent.reasoning_effort" => {
            Some("主 Agent default_model 的 reasoning effort；委托工具不读取该值。")
        }
        "agent.max_subagent_threads" => Some("每个 run session 允许创建的最大子代理线程数。"),
        "agent.max_subagent_active_turns" => {
            Some("每个 run session 允许同时运行的子代理 turn 数，不能超过线程数。")
        }
        "agent.primary_turn_max_concurrency" => Some("多会话同时运行的主 turn 并发上限，默认 8。"),
        "agent.post_turn_compact_threshold_percent" => {
            Some("回复完成后上下文占比超过此值就自动压缩；填 0 关闭。")
        }
        _ => None,
    }
}

fn channel_balancer_key_detail(key: &str) -> Option<&'static str> {
    match key {
        "channel_balancer.failure_threshold" => Some("单个通道连续失败达到此次数后进入熔断。"),
        "channel_balancer.cooldown_ms" => Some("熔断后暂停尝试该通道的冷却时长，单位为毫秒。"),
        "channel_balancer.affinity_ttl_ms" => Some("同一任务保持通道亲和关系的时长，单位为毫秒。"),
        _ => None,
    }
}

fn memory_key_detail(key: &str) -> Option<&'static str> {
    match key {
        "memory.embedding.enabled" => Some("启用长期记忆的 embedding 写入与语义检索。"),
        "memory.embedding.model" => {
            Some("长期记忆使用的 embedding 模型，必须引用已配置 embedding 模型。")
        }
        _ => None,
    }
}

fn remote_key_detail(key: &str) -> Option<&'static str> {
    match key {
        "remote.gateway.http_bind" => {
            Some("本机与局域网服务监听地址，例如 127.0.0.1:3143 或 0.0.0.0:3143。")
        }
        "remote.tunnel.enabled" => {
            Some("开启后可通过中继加密访问本机服务，无需公网地址或路由器端口转发。")
        }
        "remote.tunnel.relay_urls" => Some(
            "中继服务器地址列表，支持每行一个或用逗号分隔，例如 wss://relay.example.com/relay/v1/ws。",
        ),
        "remote.push.enabled" => Some("开启后手机端离开应用时可通过系统通知接收新回复与提问提醒。"),
        "remote.push.relay_url" => Some(
            "苹果与安卓系统推送所需的转发服务地址，例如 https://push-relay.example.com；其他推送方式可留空。",
        ),
        "remote.push.default_privacy_mode" => {
            Some("通知预览内容模式：redacted（隐藏正文，仅提示状态）或 summary（附带简短摘要）。")
        }
        _ => None,
    }
}

fn voice_key_detail(key: &str) -> Option<&'static str> {
    match key {
        "voice.front_model" => {
            Some("语音双脑前台快答模型别名或模型 ID；留空自动回退 agent.default_model。")
        }
        _ => None,
    }
}

fn location_key_detail(key: &str) -> Option<&'static str> {
    match key {
        "location.enabled" => Some("开启后仅在发消息时附带位置，默认关闭。"),
        "location.provider" => Some("用于把定位坐标解析为街道地址的地图服务。"),
        "location.amap_api_key_env" => Some("存放高德开放平台密钥的环境变量名。"),
        "location.tencent_api_key_env" => Some("存放腾讯位置服务密钥的环境变量名。"),
        "location.tencent_secret_key_env" => Some(
            "存放腾讯位置服务签名密钥（SK）的环境变量名；控制台为 Key 选择签名校验时必填，留空则请求不签名。",
        ),
        _ => None,
    }
}

fn tui_key_detail(_key: &str) -> Option<&'static str> {
    None
}

pub(super) fn input_hint(key: &str, kind: ConfigValueKind, has_options: bool) -> &'static str {
    if has_options {
        return "输入序号或直接输入可选值；回车保留当前值。";
    }
    match key {
        "agent.default_model" | "agent.fast_model" | "voice.front_model" => {
            "输入模型别名或模型 ID；通常使用 setup 中配置的模型别名。"
        }
        _ => match kind {
            ConfigValueKind::Bool => "输入 true 或 false；也可输入序号；回车保留当前值。",
            ConfigValueKind::Unsigned => "输入非负整数；请按说明中的单位填写；回车保留当前值。",
            ConfigValueKind::String => "输入文本值；需要清空时输入“留空”；回车保留当前值。",
            ConfigValueKind::StringList => "输入列表项，用英文逗号分隔；需要清空时输入“留空”。",
        },
    }
}

pub(super) fn option_detail(context: &str, value: &str) -> Option<&'static str> {
    match value {
        "跳过" => return Some("保留当前模块配置，本轮不修改"),
        "重新配置" => return Some("重新填写该模块配置，并覆盖对应字段"),
        "保留当前值" => return Some("不修改当前字段"),
        "留空" => return Some("清空可选字段或跳过可选写入"),
        _ => {}
    }
    match (context, value) {
        (_, "true") => Some("启用"),
        (_, "false") => Some("关闭"),
        ("Provider 协议" | "语音协议", "openai") => Some("OpenAI 协议（默认 Responses API）"),
        ("Provider 协议" | "语音协议", "openai-chatcompletions") => {
            Some("OpenAI Chat Completions 协议")
        }
        ("Provider 协议" | "语音协议", "anthropic") => Some("Anthropic Claude Messages 协议"),
        ("Provider 协议" | "语音供应商", "dashscope") => {
            Some("阿里百炼协议（支持语音识别 ASR、语音合成 TTS 与多模态能力）")
        }
        ("Provider 协议" | "语音供应商", "volcengine-ark-multimodal") => {
            Some("火山引擎方舟协议（支持豆包流式识别 ASR 与豆包语音合成 TTS）")
        }
        ("语音能力", "asr") => Some("语音识别（ASR，语音转文本）"),
        ("语音能力", "tts") => Some("语音合成（TTS，文本转语音）"),
        ("传输方式", "http") => Some("通过 HTTP 请求调用 provider，适合绝大多数模型服务"),
        ("传输方式", "websocket") => {
            Some("通过 WebSocket 长连接调用 provider，仅在供应商明确要求时使用")
        }
        ("推理强度" | "agent.reasoning_effort", "none") => Some("关闭 OpenAI 模型推理"),
        ("推理强度" | "agent.reasoning_effort", "minimal") => {
            Some("OpenAI 最小推理预算，延迟优先")
        }
        ("推理强度" | "agent.reasoning_effort", "low") => Some("较低推理预算，速度优先"),
        ("推理强度" | "agent.reasoning_effort", "medium") => Some("均衡推理预算"),
        ("推理强度" | "agent.reasoning_effort", "high") => Some("较高推理预算，适合复杂任务"),
        ("推理强度" | "agent.reasoning_effort", "xhigh") => {
            Some("扩展推理预算，仅在模型支持时使用")
        }
        ("推理强度" | "agent.reasoning_effort", "max") => {
            Some("Anthropic 最大推理预算，仅在模型支持时使用")
        }
        ("关闭思考", "默认") => Some("大多数模型用这个"),
        ("关闭思考", "DeepSeek、豆包") => Some("这两家关闭思考要单独选"),
        ("remote.push.default_privacy_mode", "redacted") => {
            Some("默认脱敏：只提示事件状态，不向系统推送通道发送对话或问题内容")
        }
        ("remote.push.default_privacy_mode", "summary") => {
            Some("简短摘要：附带截断后的结果或提问摘要，适合私人设备")
        }
        ("location.provider", "tencent") => Some("腾讯位置服务"),
        ("location.provider", "amap") => Some("高德开放平台"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axon_config::config_key_specs;

    #[test]
    fn every_setup_config_key_has_detail() {
        for spec in config_key_specs()
            .iter()
            .filter(|spec| !spec.setup_module.is_empty())
        {
            assert!(
                key_detail(spec.key).is_some(),
                "{} 缺少 setup 中文说明",
                spec.key
            );
        }
    }

    #[test]
    fn every_setup_config_option_has_detail() {
        for spec in config_key_specs()
            .iter()
            .filter(|spec| !spec.setup_module.is_empty())
        {
            for option in spec.options {
                assert!(
                    option_detail(spec.key, option).is_some(),
                    "{}={} 缺少可选值中文说明",
                    spec.key,
                    option
                );
            }
        }
    }
}
