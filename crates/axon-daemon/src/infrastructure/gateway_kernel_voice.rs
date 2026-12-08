//! GatewayContext 的语音前脑轻气泡写入转发入口。

use super::{GatewayContext, GatewayKernelError};

impl GatewayContext {
    /// 开启一轮语音前脑轻量对话并落库为已理解交互，返回分配的 `interaction_id`。
    pub fn open_voice_front_turn(
        &self,
        session_id: &axon_domain::DaemonSessionId,
        workspace_id: &str,
        reply_destination: &str,
        utterance: &str,
    ) -> Result<String, GatewayKernelError> {
        self.ensure_running()?;
        self.ingress
            .open_voice_front_turn(session_id, workspace_id, reply_destination, utterance)
    }

    /// 向活跃订阅者推送前脑语音回复的瞬态文本增量，不落盘。
    pub fn emit_voice_front_delta(
        &self,
        session_id: &axon_domain::DaemonSessionId,
        interaction_id: &str,
        delta: &str,
    ) {
        if self.ensure_running().is_ok() {
            self.ingress
                .emit_voice_front_delta(session_id, interaction_id, delta);
        }
    }

    /// 持久化前脑语音回复定稿并通知轮次收口与 `Understood` 状态。
    pub fn complete_voice_front_turn(
        &self,
        session_id: &axon_domain::DaemonSessionId,
        interaction_id: &str,
        final_text: &str,
    ) -> Result<(), GatewayKernelError> {
        self.ensure_running()?;
        self.ingress
            .complete_voice_front_turn(session_id, interaction_id, final_text)
    }

    /// 查询指定工作区的根目录路径；未就绪或不存在时返回 `None`。
    pub fn workspace_root(&self, workspace_id: &str) -> Option<String> {
        self.ensure_running().ok()?;
        self.ingress.workspace_root(workspace_id)
    }
}
