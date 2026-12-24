use axon_agent_runtime::ProviderToolCall;

use super::RunCancelToken;
use crate::tool_orchestrator::{
    ToolExecutionRequest, ToolKind, ToolOrchestratorContext, ToolReceipt, failed_tool_receipt,
    mark_tool_cancelled_by_user,
};

/// 可被用户单独终止的工具：前台 shell（write_stdin 续接不计）与检索。
fn tool_cancel_scope(
    context: &ToolOrchestratorContext,
    execution_request: &ToolExecutionRequest,
) -> Option<RunCancelToken> {
    let turn_token = context.run_cancel_token.as_ref()?;
    let cancelable = match execution_request.kind {
        ToolKind::Search => true,
        ToolKind::Shell => execution_request.tool_call.dispatch_name() != "builtin.write_stdin",
        _ => false,
    };
    cancelable.then(|| turn_token.tool_token(&execution_request.part_id))
}

/// 单次工具调用专属上下文：注入该调用的子取消令牌，父令牌与其它调用不受影响。
pub(super) fn context_with_tool_cancel(
    context: &ToolOrchestratorContext,
    execution_request: &ToolExecutionRequest,
) -> ToolOrchestratorContext {
    let mut scoped = context.clone();
    scoped.active_tool_cancel = tool_cancel_scope(context, execution_request);
    scoped
}

/// 排队等待期间已被手动终止的调用不再启动：直接给出用户终止回执。
pub(super) fn cancelled_tool_before_start(
    tool_call: &ProviderToolCall,
    context: &ToolOrchestratorContext,
) -> Option<ToolReceipt> {
    let token = context.active_tool_cancel.as_ref()?;
    if !token.is_cancelled() {
        return None;
    }
    let mut receipt = failed_tool_receipt(tool_call, "工具调用尚未开始即被取消，未执行。");
    if token.is_cancelled_by_user() {
        mark_tool_cancelled_by_user(&mut receipt, "该工具调用");
    }
    Some(receipt)
}
