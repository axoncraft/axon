//! Daemon 后台记忆周期维护（每 6 小时执行一次 `.trash/` 清理、自然归档、向量回补与侧车压实）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axon_config::ConfigLoader;
use axon_memory::MemoryHub;
use axon_session::WorkspaceStore;

/// 记忆后台维护周期（1 小时）。
pub(crate) const MEMORY_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(3_600);

static MAINTENANCE_INFLIGHT: AtomicBool = AtomicBool::new(false);

/// 启动时异步同步已注册工作区并回补遗留 `Queued`/`Failed` 向量。
pub(crate) fn startup_sync_memory(config_path: PathBuf) {
    std::thread::Builder::new()
        .name("axon-mem-startup-sync".to_owned())
        .spawn(move || {
            let Ok(loaded) = ConfigLoader::load_from_path(&config_path) else {
                return;
            };
            let Ok(hub) = MemoryHub::shared_for_config(&config_path, &loaded.config) else {
                return;
            };
            register_known_workspaces(&hub);
            let queued = hub.backfill_pending_embeddings(&config_path);
            if queued > 0 {
                axon_logger::debug(&format!("记忆启动向量回补已入队: queued={queued}"));
            }
        })
        .ok();
}

/// 若距上次运行已满 6 小时，则在独立后台线程触发一次维护与压实（防重入、不阻塞主 tick）。
pub(crate) fn maintain_memory_if_due(config_path: &Path, last_run: &mut Instant) {
    if last_run.elapsed() < MEMORY_MAINTENANCE_INTERVAL {
        return;
    }
    if MAINTENANCE_INFLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    *last_run = Instant::now();
    let cfg_path = config_path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("axon-mem-maintenance".to_owned())
        .spawn(move || {
            struct Guard;
            impl Drop for Guard {
                fn drop(&mut self) {
                    MAINTENANCE_INFLIGHT.store(false, Ordering::Release);
                }
            }
            let _guard = Guard;
            let Ok(loaded) = ConfigLoader::load_from_path(&cfg_path) else {
                return;
            };
            let Ok(hub) = MemoryHub::shared_for_config(&cfg_path, &loaded.config) else {
                return;
            };
            register_known_workspaces(&hub);
            match hub.run_background_maintenance_report(axon_time::unix_now_ms()) {
                Ok(maintenance) => {
                    let backfilled = hub.backfill_pending_embeddings(&cfg_path);
                    let compacted = hub.compact_all_libraries();
                    if maintenance.trash_cleaned > 0
                        || maintenance.auto_archived > 0
                        || maintenance.auto_merged_clusters > 0
                        || maintenance.graph_links_added > 0
                        || maintenance.graph_links_repointed > 0
                        || maintenance.graph_dangling_pruned > 0
                        || maintenance.coactivation_promoted > 0
                        || backfilled > 0
                        || compacted > 0
                    {
                        axon_logger::debug(&format!(
                            "记忆后台维护完成: trash_cleaned={}, auto_archived={}, auto_merged_clusters={}, auto_merged_cards={}, graph_added={}, graph_repointed={}, graph_pruned={}, coact_promoted={}, backfilled={backfilled}, compacted={compacted}",
                            maintenance.trash_cleaned,
                            maintenance.auto_archived,
                            maintenance.auto_merged_clusters,
                            maintenance.auto_merged_cards,
                            maintenance.graph_links_added,
                            maintenance.graph_links_repointed,
                            maintenance.graph_dangling_pruned,
                            maintenance.coactivation_promoted
                        ));
                    }
                }
                Err(error) => {
                    axon_logger::debug(&format!("记忆后台维护失败: {error}"));
                }
            }
        });
    if spawned.is_err() {
        MAINTENANCE_INFLIGHT.store(false, Ordering::Release);
    }
}

pub(crate) fn register_known_workspaces(hub: &MemoryHub) {
    if let Ok(workspaces) =
        crate::workbench_http_adapter::runtime_store(&hub.axon_root).list_workspaces()
    {
        let roots: Vec<PathBuf> = workspaces
            .into_iter()
            .filter_map(|ws| {
                let trimmed = ws.workspace_root.trim();
                (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
            })
            .collect();
        hub.register_workspace_roots(&roots);
    }
}
