//! Gateway Key 审计流水：把一次签发或吊销追加进 JSONL，不写明文也不写摘要。
//!
//! 单独成篇的两个理由：审计是追加式旁路，读它的人不是 Key 存储；主库已经抵着单文件
//! 行数上限，把这一段挪出来既守住上限，也让「谁在什么时候动过哪把 Key」只有一份实现。
//!
//! 审计按大小轮转：主文件达到 4 MiB 后整体改名进 `gateway-keys-audit-archive/`，
//! 只保留最近 8 份归档。轮转依赖调用方持有的跨进程写锁（create/rename/revoke 均在锁内调用），
//! 每次追加后 `sync_data`，保证审计记录先于 Key 状态落盘。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use super::gateway_keys_primitives::{now_ms, open_append_private};
use super::{GatewayKeyError, GatewayKeyStore, KeyOrigin};

/// 单个审计文件的大小上限；达到即轮转。
const AUDIT_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// 保留的归档文件个数。
const AUDIT_ARCHIVE_KEEP: usize = 8;
/// 审计文件主名与后缀。
const AUDIT_FILE_STEM: &str = "gateway-keys-audit";
const AUDIT_FILE_SUFFIX: &str = ".jsonl";
/// 归档子目录名（位于审计文件同级的 logs 目录下）。
const AUDIT_ARCHIVE_DIR: &str = "gateway-keys-audit-archive";

impl GatewayKeyStore {
    /// 追加一行审计；不写明文也不写摘要。
    ///
    /// 调用方必须已持有 Key 存储的跨进程写锁：轮转的改名不能与另一进程的追加交错。
    pub(super) fn append_audit(
        &self,
        action: &str,
        id: &str,
        label: &str,
        origin: &KeyOrigin,
    ) -> Result<(), GatewayKeyError> {
        self.rotate_audit_if_needed()?;
        if let Some(parent) = self.audit_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                GatewayKeyError::Audit(format!("{}：{error}", parent.display()))
            })?;
        }
        let line = serde_json::json!({
            "time": chrono::Utc::now().to_rfc3339(),
            "timeMs": now_ms(),
            "action": action,
            "id": id,
            "label": label,
            "source": origin.source,
            "actor": origin.actor,
            // 对端地址尽力而为：拿不到就是 null，不猜、不填占位。
            "peer": origin.peer,
        });
        let mut text = serde_json::to_string(&line)
            .map_err(|_error| GatewayKeyError::Audit("序列化失败".to_owned()))?;
        text.push('\n');
        let mut file = open_append_private(&self.audit_path).map_err(|error| {
            GatewayKeyError::Audit(format!("{}：{error}", self.audit_path.display()))
        })?;
        file.write_all(text.as_bytes()).map_err(|error| {
            GatewayKeyError::Audit(format!("{}：{error}", self.audit_path.display()))
        })?;
        // 审计是安全记录：追加后立即同步到磁盘，断电时不让最后一条管理动作凭空消失。
        file.sync_data().map_err(|error| {
            GatewayKeyError::Audit(format!("{}：{error}", self.audit_path.display()))
        })?;
        Ok(())
    }

    /// 审计文件达到上限时整体改名进归档目录，并清理超出保留数的旧归档。
    fn rotate_audit_if_needed(&self) -> Result<(), GatewayKeyError> {
        let Ok(metadata) = fs::metadata(&self.audit_path) else {
            return Ok(());
        };
        if metadata.len() < AUDIT_MAX_BYTES {
            return Ok(());
        }
        let Some(parent) = self.audit_path.parent() else {
            return Ok(());
        };
        let archive_dir = parent.join(AUDIT_ARCHIVE_DIR);
        fs::create_dir_all(&archive_dir).map_err(|error| {
            GatewayKeyError::Audit(format!("{}：{error}", archive_dir.display()))
        })?;
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
        let archive = archive_dir.join(format!("{AUDIT_FILE_STEM}.{stamp}{AUDIT_FILE_SUFFIX}"));
        // 先改名再清理：改名失败时保留原文件继续追加，绝不丢已写出的审计行。
        fs::rename(&self.audit_path, &archive)
            .map_err(|error| GatewayKeyError::Audit(format!("轮转审计日志失败：{error}")))?;
        prune_audit_archives(&archive_dir);
        Ok(())
    }
}

/// 只保留按文件名（即时间戳）排序最新的 [`AUDIT_ARCHIVE_KEEP`] 份归档。
fn prune_audit_archives(archive_dir: &Path) {
    let Ok(entries) = fs::read_dir(archive_dir) else {
        return;
    };
    let mut archives: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with(AUDIT_FILE_STEM) && name.ends_with(AUDIT_FILE_SUFFIX)
                })
        })
        .collect();
    if archives.len() <= AUDIT_ARCHIVE_KEEP {
        return;
    }
    archives.sort();
    let remove_count = archives.len() - AUDIT_ARCHIVE_KEEP;
    for path in archives.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}
