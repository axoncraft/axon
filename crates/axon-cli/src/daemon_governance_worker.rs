//! 进程内常驻 post-run governance 消费器：避免 Daemon 场景每轮派生短命 OS 子进程冷启 `MemoryHub`。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

const GOVERNANCE_IDLE_POLL_MS: u64 = 5_000;

struct ResidentGovernanceSignal {
    wake: (Mutex<bool>, Condvar),
}

static RESIDENT_SIGNAL: OnceLock<Arc<ResidentGovernanceSignal>> = OnceLock::new();

/// 在 Daemon 宿主启动时注册进程内常驻治理消费线程。
pub(crate) fn start_resident_governance_worker(config_path: PathBuf, running: Arc<AtomicBool>) {
    let signal = RESIDENT_SIGNAL.get_or_init(|| {
        Arc::new(ResidentGovernanceSignal {
            wake: (Mutex::new(false), Condvar::new()),
        })
    });
    let worker_signal = Arc::clone(signal);
    let _ = thread::Builder::new()
        .name("axon-daemon-governance".to_owned())
        .spawn(move || {
            while running.load(Ordering::Acquire) {
                let (lock, cvar) = &worker_signal.wake;
                if let Ok(mut pending) = lock.lock() {
                    if !*pending {
                        pending = match cvar
                            .wait_timeout(pending, Duration::from_millis(GOVERNANCE_IDLE_POLL_MS))
                        {
                            Ok((g, _)) => g,
                            Err(p) => p.into_inner().0,
                        };
                    }
                    *pending = false;
                }
                if !running.load(Ordering::Acquire) {
                    break;
                }
                if let Err(err) = crate::run_commands::run_governance_worker(&config_path) {
                    axon_logger::debug(&format!("daemon governance worker error: {err}"));
                }
            }
        });
}

/// 若当前进程运行在 Daemon 宿主内且已注册常驻治理线程，则直接唤醒返回 `true`。
#[must_use]
pub(crate) fn notify_resident_governance_worker() -> bool {
    let Some(signal) = RESIDENT_SIGNAL.get() else {
        return false;
    };
    let (lock, cvar) = &signal.wake;
    if let Ok(mut pending) = lock.lock() {
        *pending = true;
        cvar.notify_one();
        return true;
    }
    false
}
