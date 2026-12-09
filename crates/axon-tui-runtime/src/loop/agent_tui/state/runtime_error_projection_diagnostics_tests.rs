//! Wire 运行时错误的诊断字段投影测试。

use super::wire_runtime_error_output;
use crate::r#loop::agent_tui::run_output::AgentTuiRunLine;

#[test]
fn wire_runtime_error_keeps_provider_native_and_program_diagnostics() {
    let mut failure = axon_domain::RuntimeFailure::new(
        "provider_transport",
        "invalid_parameter",
        "Image too small",
        axon_domain::RUNTIME_FAILURE_TIMESTAMP_UNKNOWN,
    );
    failure.provider_error_type = Some("invalid_request_error".to_owned());
    failure.provider_error_param = Some("messages.0.content".to_owned());
    failure.provider_protocol = Some("anthropic".to_owned());
    failure.failure_kind = Some("invalid_request".to_owned());
    failure.missing_field = Some("messages".to_owned());
    failure.call_index = Some(3);

    let output = wire_runtime_error_output(&failure, "wire-event-9");
    let AgentTuiRunLine::Error(error) = &output.lines()[0] else {
        panic!("wire runtime error 应投影为结构化 Error line");
    };

    assert_eq!(error.error_param.as_deref(), Some("messages.0.content"));
    for detail in [
        "供应商错误类型 invalid_request_error",
        "失败细分 invalid_request",
        "缺失字段 messages",
        "协议 anthropic",
        "工具调用索引 3",
    ] {
        assert!(
            error.details.iter().any(|value| value == detail),
            "缺少诊断详情 {detail}: {:?}",
            error.details
        );
    }
}
