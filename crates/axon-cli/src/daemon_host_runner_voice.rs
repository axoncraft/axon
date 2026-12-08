//! Daemon 组合根的语音双脑装配辅助。
//!
//! 从 `daemon_host_runner` 拆出，保证核心宿主启动入口简洁且不触及文件行数红线。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axon_config::AxonConfig;
use axon_daemon::{GatewayKernel, VoiceFrontBrain, VoiceRuntimeHandle, VoiceSessionControl};
use axon_session::UserQuestionStore;

use crate::daemon_commands::daemon_host_runner::SERVICE_STOP_WAKEUP_POLL_MS;
use crate::run_commands::run_steer::ActivePrimaryTurnRegistry;
use crate::user_question::UserQuestionAnswerService;
use crate::voice_front_brain_adapter::{CliVoiceFrontBrain, CliVoiceSessionControl};

/// 装配后的语音前脑、会话控制与联动热更新回调。
pub(super) struct DaemonVoiceWiring {
    pub(super) front_brain: Arc<dyn VoiceFrontBrain>,
    pub(super) session_control: Arc<dyn VoiceSessionControl>,
    pub(super) on_voice_changed: Arc<dyn Fn() + Send + Sync>,
}

/// 构建语音双脑依赖，并将前脑配置重载与后台连接/前缀预热串联进启动及热更新回调。
#[must_use]
pub(super) fn assemble_daemon_voice_wiring(
    config_path: PathBuf,
    initial_config: AxonConfig,
    voice_runtime_handle: VoiceRuntimeHandle,
    base_on_voice_changed: Arc<dyn Fn() + Send + Sync>,
    active_primary_turns: ActivePrimaryTurnRegistry,
    question_store: Arc<dyn UserQuestionStore>,
    answer_service: UserQuestionAnswerService,
) -> DaemonVoiceWiring {
    let front_brain = Arc::new(CliVoiceFrontBrain::new(config_path, initial_config.clone()));
    let session_control = Arc::new(CliVoiceSessionControl::new(
        active_primary_turns,
        question_store,
        answer_service,
    ));
    if voice_runtime_handle.snapshot().asr().is_some() {
        spawn_prewarm(Arc::clone(&front_brain), voice_runtime_handle.clone());
    }
    let reload_front_brain = Arc::clone(&front_brain);
    let reload_voice_handle = voice_runtime_handle;
    let on_voice_changed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        base_on_voice_changed();
        reload_front_brain.reload();
        if reload_voice_handle.snapshot().asr().is_some() {
            spawn_prewarm(Arc::clone(&reload_front_brain), reload_voice_handle.clone());
        }
    });
    DaemonVoiceWiring {
        front_brain,
        session_control,
        on_voice_changed,
    }
}

fn spawn_prewarm(front_brain: Arc<CliVoiceFrontBrain>, voice_handle: VoiceRuntimeHandle) {
    std::thread::spawn(move || {
        let snap = voice_handle.snapshot();
        let persona = snap.persona_instructions();
        let tone_tags = snap.default_tone_tags().to_vec();
        front_brain.prewarm(&persona, &tone_tags);
    });
}

/// 独立监视服务停机请求，并在置位后触发 DaemonHost 与 GatewayKernel 排空。
pub(super) fn start_gateway_shutdown_watcher(
    endpoint: &str,
    host: crate::daemon_commands::daemon_host_runner::CliDaemonHost,
    gateway_kernel: Arc<GatewayKernel>,
    stop_requested: Arc<AtomicBool>,
) {
    let endpoint = endpoint.to_owned();
    std::thread::spawn(move || {
        while !stop_requested.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(SERVICE_STOP_WAKEUP_POLL_MS));
        }
        let _ = host.request_drain();
        let _ = gateway_kernel.begin_drain();
        let _ = axon_daemon::infrastructure::ipc::JsonlIpcClient::connect(&endpoint);
    });
}
