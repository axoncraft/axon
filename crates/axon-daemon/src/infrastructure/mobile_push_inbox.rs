//! 移动端离线通知持久化全局信箱。
//!
//! 跨全部会话收集可提醒事件（`turn_completed`、`userQuestion` 与测试通知），
//! 按严格单调递增 `seq` 写入有界环形文件队列（最多 200 条、TTL 24 小时），
//! 并通过内存广播通道向活跃的 `/api/v1/mobile/push/ws` 实时推送。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use super::gateway_auth::{enforce_private_permissions, now_ms, write_private_file};

/// 信箱文件相对运行态根目录的默认路径。
pub const DEFAULT_MOBILE_PUSH_INBOX_RELATIVE_PATH: &str = "data/gateway/mobile-push-inbox.json";
/// 单个信箱最多保留的未过期条目数。
pub const MAX_INBOX_ITEMS: usize = 200;
/// 单条通知在信箱内的最大保留时长（24 小时，毫秒）。
pub const INBOX_ITEM_TTL_MS: u64 = 24 * 60 * 60 * 1000;

const INBOX_VERSION: u32 = 1;
const BROADCAST_CAPACITY: usize = 128;

/// 对外投递的移动端通知条目纯载荷（不含内部权限归属字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MobilePushInboxItem {
    /// 全局严格单调递增序号。
    pub seq: u64,
    /// 全局幂等通知标识（用于端侧去重）。
    pub notice_id: String,
    /// 事件类别（`turn_completed`、`question_pending`、`test` 等）。
    pub kind: String,
    /// 通知标题。
    pub title: String,
    /// 按服务端隐私策略裁剪后的正文。
    pub body: String,
    /// 客户端直达深链（`axon://session/<id>...`）。
    pub deep_link: String,
    /// 实际生效的隐私模式（`redacted` 或 `summary`）。
    pub privacy_mode: String,
    /// 关联会话 ID。
    pub session_id: String,
    /// 入箱时间戳（Unix 毫秒）。
    pub created_at_ms: u64,
}

/// 信箱落盘与广播使用的完整记录（包含服务端 Key 隔离归属）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMobilePushInboxRecord {
    /// 对外可见的通知条目。
    pub item: MobilePushInboxItem,
    /// 目标归属 Key ID；`None` 表示普通事件（全部合法 Key 可见），`Some` 仅归属 Key 与超管可见。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_owner_key_id: Option<String>,
}

/// 写入通知信箱的草稿载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MobilePushInboxDraft {
    /// 全局幂等通知标识。
    pub notice_id: String,
    /// 事件类别。
    pub kind: String,
    /// 通知标题。
    pub title: String,
    /// 裁剪后的通知正文。
    pub body: String,
    /// 深链地址。
    pub deep_link: String,
    /// 隐私模式名称。
    pub privacy_mode: String,
    /// 会话 ID。
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxDocument {
    version: u32,
    next_seq: u64,
    items: Vec<StoredMobilePushInboxRecord>,
}

impl Default for InboxDocument {
    fn default() -> Self {
        Self {
            version: INBOX_VERSION,
            next_seq: 1,
            items: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct InboxState {
    next_seq: u64,
    items: Vec<StoredMobilePushInboxRecord>,
}

/// 进程内共享的持久化移动端通知信箱。
#[derive(Debug)]
pub struct MobilePushInbox {
    path: PathBuf,
    state: Mutex<InboxState>,
    tx: broadcast::Sender<StoredMobilePushInboxRecord>,
}

impl MobilePushInbox {
    /// 按运行态根目录打开默认通知信箱。
    ///
    /// # Errors
    ///
    /// 已有信箱文件无法读取或 JSON 解析失败时返回中文说明。
    pub fn open(runtime_root: &Path) -> Result<Self, String> {
        Self::open_path(runtime_root.join(DEFAULT_MOBILE_PUSH_INBOX_RELATIVE_PATH))
    }

    /// 从指定路径打开或初始化通知信箱，启动时自动清理已过期条目且不回退 `seq`。
    ///
    /// # Errors
    ///
    /// 已有文件无法读取或格式损坏时返回中文说明。
    pub fn open_path(path: PathBuf) -> Result<Self, String> {
        let now = now_ms();
        let doc = if path.exists() {
            enforce_private_permissions(&path);
            let raw = fs::read_to_string(&path).map_err(|error| {
                axon_logger::warning(&format!(
                    "[mobile-push-inbox] 读取通知信箱失败（{}）：{error}",
                    path.display()
                ));
                "读取移动端通知信箱文件失败".to_owned()
            })?;
            serde_json::from_str::<InboxDocument>(&raw).map_err(|error| {
                axon_logger::warning(&format!(
                    "[mobile-push-inbox] 解析通知信箱失败（{}）：{error}",
                    path.display()
                ));
                "解析移动端通知信箱文件失败".to_owned()
            })?
        } else {
            InboxDocument::default()
        };

        let max_item_seq = doc
            .items
            .iter()
            .map(|record| record.item.seq)
            .max()
            .unwrap_or(0);
        let next_seq = doc.next_seq.max(max_item_seq.saturating_add(1)).max(1);
        let mut items = doc.items;
        prune_expired_and_cap(&mut items, now);
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);
        Ok(Self {
            path,
            state: Mutex::new(InboxState { next_seq, items }),
            tx,
        })
    }

    /// 返回持久化文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 返回当前已分配的最大序号（空信箱初始返回 `0`）。
    #[must_use]
    pub fn latest_seq(&self) -> u64 {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.next_seq.saturating_sub(1)
    }

    /// 订阅后续新入箱的实时广播通知。
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<StoredMobilePushInboxRecord> {
        self.tx.subscribe()
    }

    /// 判定单条信箱记录是否对指定身份可见（`actor_key_id = None` 表示超管）。
    #[must_use]
    pub fn is_visible_to(record: &StoredMobilePushInboxRecord, actor_key_id: Option<&str>) -> bool {
        match actor_key_id {
            None => true,
            Some(actor) => match record.target_owner_key_id.as_deref() {
                None => true,
                Some(owner) => owner == actor,
            },
        }
    }

    /// 向信箱写入一条新通知并广播；相同 `noticeId` 在有效期内幂等返回已有条目。
    ///
    /// # Errors
    ///
    /// `noticeId` 为空或落盘写入失败时返回中文错误。
    pub fn push(
        &self,
        draft: MobilePushInboxDraft,
        target_owner_key_id: Option<String>,
    ) -> Result<MobilePushInboxItem, String> {
        self.push_at_ms(draft, target_owner_key_id, now_ms())
    }

    pub(crate) fn push_at_ms(
        &self,
        draft: MobilePushInboxDraft,
        target_owner_key_id: Option<String>,
        now: u64,
    ) -> Result<MobilePushInboxItem, String> {
        let notice_id = draft.notice_id.trim().to_owned();
        if notice_id.is_empty() {
            return Err("noticeId 不能为空".to_owned());
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut next_items = guard.items.clone();
        prune_expired_and_cap(&mut next_items, now);

        if let Some(existing) = next_items
            .iter()
            .find(|record| record.item.notice_id == notice_id)
        {
            let existing_item = existing.item.clone();
            guard.items = next_items;
            return Ok(existing_item);
        }

        let seq = guard.next_seq.max(1);
        let next_seq = seq.saturating_add(1);
        let item = MobilePushInboxItem {
            seq,
            notice_id,
            kind: draft.kind,
            title: draft.title,
            body: draft.body,
            deep_link: draft.deep_link,
            privacy_mode: draft.privacy_mode,
            session_id: draft.session_id,
            created_at_ms: now,
        };
        let record = StoredMobilePushInboxRecord {
            item: item.clone(),
            target_owner_key_id,
        };
        next_items.push(record.clone());
        prune_expired_and_cap(&mut next_items, now);

        save_locked(&self.path, next_seq, &next_items)?;
        guard.next_seq = next_seq;
        guard.items = next_items;
        drop(guard);

        let _ = self.tx.send(record);
        Ok(item)
    }

    /// 列出序号大于 `after_seq`、未过期且对当前身份可见的通知条目，同时返回当前 `latest_seq`。
    #[must_use]
    pub fn list_after(
        &self,
        after_seq: u64,
        limit: usize,
        actor_key_id: Option<&str>,
    ) -> (u64, Vec<MobilePushInboxItem>) {
        self.list_after_at_ms(after_seq, limit, actor_key_id, now_ms())
    }

    pub(crate) fn list_after_at_ms(
        &self,
        after_seq: u64,
        limit: usize,
        actor_key_id: Option<&str>,
        now: u64,
    ) -> (u64, Vec<MobilePushInboxItem>) {
        let clamped_limit = limit.clamp(1, MAX_INBOX_ITEMS);
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let latest_seq = guard.next_seq.saturating_sub(1);
        let items = guard
            .items
            .iter()
            .filter(|record| !is_expired(record, now))
            .filter(|record| record.item.seq > after_seq)
            .filter(|record| Self::is_visible_to(record, actor_key_id))
            .take(clamped_limit)
            .map(|record| record.item.clone())
            .collect();
        (latest_seq, items)
    }
}

fn is_expired(record: &StoredMobilePushInboxRecord, now: u64) -> bool {
    now.saturating_sub(record.item.created_at_ms) > INBOX_ITEM_TTL_MS
}

fn prune_expired_and_cap(items: &mut Vec<StoredMobilePushInboxRecord>, now: u64) {
    items.retain(|record| !is_expired(record, now));
    if items.len() > MAX_INBOX_ITEMS {
        let drop_count = items.len() - MAX_INBOX_ITEMS;
        items.drain(0..drop_count);
    }
}

fn save_locked(
    path: &Path,
    next_seq: u64,
    items: &[StoredMobilePushInboxRecord],
) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            axon_logger::warning(&format!(
                "[mobile-push-inbox] 创建信箱目录失败（{}）：{error}",
                parent.display()
            ));
            "创建移动端通知信箱目录失败".to_owned()
        })?;
    }
    let doc = InboxDocument {
        version: INBOX_VERSION,
        next_seq,
        items: items.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&doc).map_err(|error| {
        axon_logger::warning(&format!("[mobile-push-inbox] 序列化通知信箱失败：{error}"));
        "序列化移动端通知信箱失败".to_owned()
    })?;
    let tmp_name = format!(
        "{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("mobile-push-inbox.json"),
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let tmp_path = path.with_file_name(tmp_name);
    write_private_file(&tmp_path, &bytes).map_err(|error| {
        let _ = fs::remove_file(&tmp_path);
        axon_logger::warning(&format!(
            "[mobile-push-inbox] 写入信箱临时文件失败（{}）：{error}",
            tmp_path.display()
        ));
        "写入移动端通知信箱临时文件失败".to_owned()
    })?;
    if let Err(rename_error) = fs::rename(&tmp_path, path) {
        if let Err(fallback_error) = write_private_file(path, &bytes) {
            let _ = fs::remove_file(&tmp_path);
            axon_logger::warning(&format!(
                "[mobile-push-inbox] 替换信箱文件失败（{}）：rename={rename_error}, fallback={fallback_error}",
                path.display()
            ));
            return Err("保存移动端通知信箱文件失败".to_owned());
        }
        let _ = fs::remove_file(&tmp_path);
    }
    enforce_private_permissions(path);
    Ok(())
}

#[cfg(test)]
#[path = "mobile_push_inbox_tests.rs"]
mod tests;
