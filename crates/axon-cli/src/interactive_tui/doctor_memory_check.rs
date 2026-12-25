//! `axon doctor --check memory` 的真实库健康检查。

use super::{DOCTOR_CHECK_MEMORY, DoctorCheck, registered_command_names};
use axon_memory::{MemoryArchiveStatus, MemoryHub, MemoryVisibility};

pub(super) fn doctor_memory_check() -> DoctorCheck {
    let names = registered_command_names();
    if !names.contains(&"memory".to_owned()) {
        return DoctorCheck::failed(DOCTOR_CHECK_MEMORY, "memory 命令注册表不可用");
    }
    let config_path = match crate::setup_commands::resolved_setup_config_path(None) {
        Ok(path) => path,
        Err(error) => {
            return DoctorCheck::failed(DOCTOR_CHECK_MEMORY, format!("无法解析配置路径：{error}"));
        }
    };
    let loaded = match axon_config::ConfigLoader::load_from_path(&config_path) {
        Ok(loaded) => loaded,
        Err(error) => {
            return DoctorCheck::failed(DOCTOR_CHECK_MEMORY, format!("加载配置失败：{error:?}"));
        }
    };
    let hub = match MemoryHub::shared_for_config(&config_path, &loaded.config) {
        Ok(hub) => hub,
        Err(error) => {
            return DoctorCheck::failed(DOCTOR_CHECK_MEMORY, format!("打开记忆库失败：{error}"));
        }
    };
    let (checked, broken) = hub.verify_sidecars();
    let diagnostics = hub.all_diagnostics();
    let summary = hub.aggregate_summary(MemoryArchiveStatus::All, None, MemoryVisibility::All);
    let emb = if hub.embedding_enabled {
        "hybrid"
    } else {
        "text_fallback"
    };
    let msg = format!(
        "卡片 active={} archived={} · 侧车 checked={} broken={} · 诊断={} · 模式={emb}",
        summary.active,
        summary.archived,
        checked,
        broken,
        diagnostics.len()
    );
    if broken > 0 {
        DoctorCheck::failed(DOCTOR_CHECK_MEMORY, msg)
    } else {
        DoctorCheck::ok(DOCTOR_CHECK_MEMORY, msg)
    }
}
