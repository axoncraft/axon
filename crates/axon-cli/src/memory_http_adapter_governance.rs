//! 记忆管理的治理写路径：遗忘（移回收站）、归档、取消归档、永久删除。

use serde_json::{Value, json};

use super::{MemoryHttpAdapter, MemoryHttpError, now_ms, parse_memory_id};

impl MemoryHttpAdapter {
    pub(super) fn forget(&self, id: &str) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        self.ensure_card_visible(memory_id)?;
        self.hub()?
            .forget_card(memory_id.0, now_ms())
            .map_err(|error| MemoryHttpError::internal(format!("遗忘失败：{error}")))?;
        Ok(json!({ "status": "memory_forgotten", "memoryId": memory_id.0.to_string() }))
    }

    pub(super) fn remove(&self, id: &str) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        self.ensure_card_visible(memory_id)?;
        self.hub()?
            .delete_card(memory_id.0)
            .map_err(|error| MemoryHttpError::internal(format!("永久删除失败：{error}")))?;
        Ok(json!({ "status": "memory_deleted", "memoryId": memory_id.0.to_string() }))
    }

    pub(super) fn archive(&self, id: &str) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        self.ensure_card_visible(memory_id)?;
        let rec = self
            .hub()?
            .archive_card(memory_id.0, now_ms())
            .map_err(|error| MemoryHttpError::internal(format!("归档失败：{error}")))?;
        Ok(json!({
            "status": "memory_archived",
            "memoryId": memory_id.0.to_string(),
            "archivedAtMs": rec.archived_at_ms,
        }))
    }

    pub(super) fn unarchive(&self, id: &str) -> Result<Value, MemoryHttpError> {
        let memory_id = parse_memory_id(id)?;
        self.ensure_card_visible(memory_id)?;
        self.hub()?
            .unarchive_card(memory_id.0, now_ms())
            .map_err(|error| MemoryHttpError::internal(format!("取消归档失败：{error}")))?;
        Ok(json!({ "status": "memory_unarchived", "memoryId": memory_id.0.to_string() }))
    }
}
