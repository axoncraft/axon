//! Cron 认领租约心跳：任务体执行期间定期续租，防长时间执行被误重领。

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use super::CronRepository;

const CRON_HEARTBEAT_MS: u64 = 30_000;

pub(in crate::cron_commands) struct CronClaimHeartbeat {
    repository: CronRepository,
    claim_id: String,
    claim_lost: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl CronClaimHeartbeat {
    pub(super) fn start(repository: CronRepository, claim_id: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let claim_lost = Arc::new(AtomicBool::new(false));
        let worker_claim_lost = Arc::clone(&claim_lost);
        let worker_repository = repository.clone();
        let worker_claim_id = claim_id.clone();
        let (wake, receiver) = mpsc::channel();
        let thread = thread::spawn(move || {
            while !worker_stop.load(Ordering::SeqCst) {
                if receiver
                    .recv_timeout(Duration::from_millis(CRON_HEARTBEAT_MS))
                    .is_ok()
                {
                    break;
                }
                match worker_repository.renew_claim(&worker_claim_id, axon_time::unix_now_ms()) {
                    Ok(true) => {}
                    Ok(false) => {
                        worker_claim_lost.store(true, Ordering::SeqCst);
                        axon_logger::warning(&format!(
                            "cron heartbeat 停止：claim 已失效：{worker_claim_id}"
                        ));
                        break;
                    }
                    Err(error) => axon_logger::warning(&format!(
                        "cron heartbeat 续租失败，将在下一周期重试：{error}"
                    )),
                }
            }
        });
        Self {
            repository,
            claim_id,
            claim_lost,
            stop,
            wake,
            thread: Some(thread),
        }
    }

    pub(in crate::cron_commands) fn finish(mut self) -> Result<(), String> {
        self.stop_worker()?;
        if self.claim_lost.load(Ordering::SeqCst) {
            return Err(format!("cron job claim 已失效：{}", self.claim_id));
        }
        self.repository
            .heartbeat(&self.claim_id, axon_time::unix_now_ms())
    }

    fn stop_worker(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.wake.send(());
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        thread
            .join()
            .map_err(|_| "cron heartbeat worker panic，无法确认 claim 状态".to_owned())
    }
}

impl Drop for CronClaimHeartbeat {
    fn drop(&mut self) {
        if let Err(error) = self.stop_worker() {
            axon_logger::error(&error);
        }
    }
}
