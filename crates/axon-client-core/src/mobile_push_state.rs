//! 移动端通知游标与跨通道去重状态持久化。
//!
//! 按连接档案 ID（`profile_id`）独立保存已确认的最大服务端通知序号（`lastAckedSeq`）
//! 与最近 512 条已投递通知唯一标识（`deliveredNoticeIds`），确保多主机切换不串台、
//! 前台与后台重连不漏推也不重弹。

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// 持久化文件名（落在客户端自有根目录 `client_root` 下）。
pub const PUSH_STATE_FILE_NAME: &str = "mobile-push-state.json";

/// 每个连接档案保留的已投递 `noticeId` 去重环形窗口上限。
pub const MAX_DELIVERED_NOTICE_IDS_PER_PROFILE: usize = 512;

/// 单个连接档案对应的推送游标与去重状态。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfilePushCursorState {
    /// 已确认消费的最大服务端单调通知序号。
    pub last_acked_seq: u64,
    /// 最近已消费的通知唯一标识（按投递顺序从旧到新排列，上限 512 条）。
    pub delivered_notice_ids: Vec<String>,
}

/// `mobile-push-state.json` 文件根结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MobilePushCursorFile {
    /// 状态文件结构版本号，当前固定为 `1`。
    pub version: u32,
    /// 各连接档案 ID 对应的推送游标状态。
    pub profiles: BTreeMap<String, ProfilePushCursorState>,
}

impl Default for MobilePushCursorFile {
    fn default() -> Self {
        Self {
            version: 1,
            profiles: BTreeMap::new(),
        }
    }
}

/// 线程安全且落盘持久化的移动端通知游标存储器。
pub struct MobilePushCursorStore {
    path: PathBuf,
    file: Mutex<MobilePushCursorFile>,
}

impl MobilePushCursorStore {
    /// 从指定路径加载（不存在或损坏时回退为空状态）。
    #[must_use]
    pub fn open(path: PathBuf) -> Self {
        let file = load_cursor_file(&path);
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    /// 进程内共享的单例游标存储器，默认落在 `client_root/mobile-push-state.json`。
    #[must_use]
    pub fn shared() -> &'static Self {
        static STORE: OnceLock<MobilePushCursorStore> = OnceLock::new();
        STORE.get_or_init(|| {
            let path = crate::connection::store::client_root().join(PUSH_STATE_FILE_NAME);
            Self::open(path)
        })
    }

    /// 返回当前持久化文件路径。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读取指定档案当前已确认的最大通知序号；无记录返回 `0`。
    #[must_use]
    pub fn last_acked_seq(&self, profile_id: &str) -> u64 {
        let key = profile_id.trim();
        if key.is_empty() {
            return 0;
        }
        let guard = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .profiles
            .get(key)
            .map_or(0, |entry| entry.last_acked_seq)
    }

    /// 判断指定档案是否已经投递过该 `noticeId`。
    #[must_use]
    pub fn has_delivered(&self, profile_id: &str, notice_id: &str) -> bool {
        let key = profile_id.trim();
        let notice = notice_id.trim();
        if key.is_empty() || notice.is_empty() {
            return false;
        }
        let guard = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .profiles
            .get(key)
            .is_some_and(|entry| entry.delivered_notice_ids.iter().any(|id| id == notice))
    }

    /// 记录一条已消费通知，必要时推进 `lastAckedSeq` 并落盘。
    ///
    /// - 首次见到非空 `notice_id` 时将其记入窗口、落盘并返回 `true`；
    /// - 若 `notice_id` 已在窗口内则视为重复投递，仅在 `seq` 有推进时刷新落盘并返回 `false`。
    pub fn record_consumed(&self, profile_id: &str, seq: Option<u64>, notice_id: &str) -> bool {
        let key = profile_id.trim();
        if key.is_empty() {
            return false;
        }
        let notice = notice_id.trim();

        let mut guard = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.profiles.entry(key.to_owned()).or_default();
        let mut changed = false;

        if let Some(next_seq) = seq
            && next_seq > entry.last_acked_seq
        {
            entry.last_acked_seq = next_seq;
            changed = true;
        }

        let is_new =
            if notice.is_empty() || entry.delivered_notice_ids.iter().any(|id| id == notice) {
                false
            } else {
                let mut ring: VecDeque<String> = entry.delivered_notice_ids.drain(..).collect();
                while ring.len() >= MAX_DELIVERED_NOTICE_IDS_PER_PROFILE {
                    let _ = ring.pop_front();
                }
                ring.push_back(notice.to_owned());
                entry.delivered_notice_ids = ring.into_iter().collect();
                changed = true;
                true
            };

        if changed {
            persist_cursor_file(&self.path, &guard);
        }
        is_new
    }

    /// 当服务端返回更高的 `latestSeq` 时推进游标并落盘。
    pub fn advance_seq(&self, profile_id: &str, seq: u64) {
        let key = profile_id.trim();
        if key.is_empty() || seq == 0 {
            return;
        }
        let mut guard = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let should_persist = {
            let entry = guard.profiles.entry(key.to_owned()).or_default();
            if seq > entry.last_acked_seq {
                entry.last_acked_seq = seq;
                true
            } else {
                false
            }
        };
        if should_persist {
            persist_cursor_file(&self.path, &guard);
        }
    }

    /// 清理指定档案的推送游标状态（删除档案时调用）。
    pub fn clear_profile(&self, profile_id: &str) {
        let key = profile_id.trim();
        if key.is_empty() {
            return;
        }
        let mut guard = self
            .file
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.profiles.remove(key).is_some() {
            persist_cursor_file(&self.path, &guard);
        }
    }
}

fn load_cursor_file(path: &Path) -> MobilePushCursorFile {
    let Ok(raw) = fs::read_to_string(path) else {
        return MobilePushCursorFile::default();
    };
    let clean = raw.trim_start_matches('\u{feff}');
    match serde_json::from_str::<MobilePushCursorFile>(clean) {
        Ok(mut parsed) => {
            if parsed.version == 0 {
                parsed.version = 1;
            }
            for entry in parsed.profiles.values_mut() {
                if entry.delivered_notice_ids.len() > MAX_DELIVERED_NOTICE_IDS_PER_PROFILE {
                    let drop_count =
                        entry.delivered_notice_ids.len() - MAX_DELIVERED_NOTICE_IDS_PER_PROFILE;
                    entry.delivered_notice_ids.drain(..drop_count);
                }
            }
            parsed
        }
        Err(error) => {
            eprintln!("WARNING: 解析移动端推送游标文件失败（已回退空态）：{error}");
            backup_corrupt_file(path);
            MobilePushCursorFile::default()
        }
    }
}

fn backup_corrupt_file(path: &Path) {
    if !path.exists() {
        return;
    }
    let base = format!("{}.corrupt", path.display());
    let mut candidate = PathBuf::from(&base);
    let mut idx = 2_u32;
    while candidate.exists() {
        candidate = PathBuf::from(format!("{base}.{idx}"));
        idx += 1;
    }
    let _ = fs::copy(path, candidate);
}

fn persist_cursor_file(path: &Path, file: &MobilePushCursorFile) {
    let Some(parent) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
        return;
    };
    if let Err(error) = fs::create_dir_all(parent) {
        eprintln!("WARNING: 创建移动端推送游标目录失败：{error}");
        return;
    }
    let Ok(text) = serde_json::to_string_pretty(file) else {
        return;
    };
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(PUSH_STATE_FILE_NAME),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);
    if let Err(error) = fs::write(&tmp_path, text.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        eprintln!("WARNING: 写入移动端推送游标临时文件失败：{error}");
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }
    if let Err(rename_error) = fs::rename(&tmp_path, path) {
        if let Err(fallback_error) = fs::write(path, text.as_bytes()) {
            let _ = fs::remove_file(&tmp_path);
            eprintln!(
                "WARNING: 替换移动端推送游标失败：rename={rename_error}, fallback={fallback_error}"
            );
            return;
        }
        let _ = fs::remove_file(&tmp_path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(test)]
#[path = "mobile_push_state_tests.rs"]
mod tests;
