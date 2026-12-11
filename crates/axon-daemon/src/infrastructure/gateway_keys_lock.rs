//! 多 Key 存储的跨进程写入锁。
//!
//! 存储文件同时被守护进程与 CLI 进程改写，两边各自持有一份内存快照；没有跨进程互斥时，
//! 一方的旧快照会把另一方刚写入的签发/吊销整体覆盖（吊销被写回可用态是最坏后果）。
//! 本模块只负责「同一时刻只有一个进程能执行 重载→修改→落盘」，进程内互斥仍由
//! `GatewayKeyStore` 的读写锁承担。
//!
//! 锁文件与存储文件同目录（`<store>.lock`），不承载任何秘密。

use std::fs::{self, File, OpenOptions};
use std::path::Path;

use super::GatewayKeyError;

/// 跨进程写入锁的守卫；Drop 时释放文件锁。
pub(super) struct KeyStoreLockGuard {
    file: File,
}

impl Drop for KeyStoreLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// 阻塞获取跨进程写入锁：管理动作（签发/改名/吊销）必须在锁内完成整段变更。
pub(super) fn acquire(path: &Path) -> Result<KeyStoreLockGuard, GatewayKeyError> {
    let lock_path = path.with_extension("lock");
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| GatewayKeyError::Storage(format!("{}：{error}", parent.display())))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| GatewayKeyError::Storage(format!("{}：{error}", lock_path.display())))?;
    file.lock()
        .map_err(|error| GatewayKeyError::Storage(format!("{}：{error}", lock_path.display())))?;
    Ok(KeyStoreLockGuard { file })
}

/// 非阻塞版本：拿不到锁立刻放弃，供鉴权路径的批量回写使用，绝不把读请求堵在锁上。
pub(super) fn try_acquire(path: &Path) -> Option<KeyStoreLockGuard> {
    let lock_path = path.with_extension("lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .ok()?;
    match file.try_lock() {
        Ok(()) => Some(KeyStoreLockGuard { file }),
        Err(_) => None,
    }
}
