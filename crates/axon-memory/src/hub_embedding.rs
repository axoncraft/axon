//! `MemoryHub` 的异步 embedding 调度与后台 WAL 工作队列。

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::embedding::embed_document_text;
use crate::hub::MemoryHub;
use crate::library::LibraryRuntime;

impl MemoryHub {
    pub(crate) fn enqueue_card_embedding(
        self: &Arc<Self>,
        lib_ref: Arc<LibraryRuntime>,
        card_id: u64,
        uri: String,
        text: String,
    ) {
        if let Ok(mut inflight) = self.inflight_embeddings.lock()
            && !inflight.insert(uri.clone())
        {
            return;
        }
        let hub = Arc::clone(self);
        let config_path_hint = self.resolved_config_path();
        self.enqueue_embedding_task(move || {
            struct InflightGuard {
                hub: Arc<MemoryHub>,
                uri: String,
            }
            impl Drop for InflightGuard {
                fn drop(&mut self) {
                    if let Ok(mut set) = self.hub.inflight_embeddings.lock() {
                        set.remove(&self.uri);
                    }
                }
            }
            let _guard = InflightGuard {
                hub: Arc::clone(&hub),
                uri: uri.clone(),
            };
            let Ok(loaded) = axon_config::ConfigLoader::load_from_path(&config_path_hint) else {
                lib_ref.update_embedding_status(card_id, crate::CardEmbeddingStatus::Failed);
                return;
            };
            let backoffs_ms = [0_u64, 200, 600];
            let mut last_err = String::new();
            for (attempt, delay) in backoffs_ms.iter().enumerate() {
                if *delay > 0 {
                    std::thread::sleep(Duration::from_millis(*delay));
                }
                match embed_document_text(&loaded.config, &text, Duration::from_secs(5)) {
                    Ok(vec) => {
                        hub.vectors.put(&uri, vec);
                        lib_ref.update_embedding_status(card_id, crate::CardEmbeddingStatus::Ready);
                        return;
                    }
                    Err(err) => {
                        last_err = format!("attempt {}: {err}", attempt + 1);
                    }
                }
            }
            lib_ref.update_embedding_status(card_id, crate::CardEmbeddingStatus::Failed);
            lib_ref.record_diagnostic(
                format!("card:{card_id}"),
                format!("异步向量计算失败: {last_err}"),
            );
        });
    }

    /// 启动或周期维护时扫描活跃但缺失有效向量的卡片并异步回补（单轮上限 64 张）。
    pub fn backfill_pending_embeddings(self: &Arc<Self>, config_path: &std::path::Path) -> usize {
        if !self.embedding_enabled {
            return 0;
        }
        self.set_config_path(config_path);
        const MAX_BACKFILL_PER_PASS: usize = 64;
        let mut queued = 0_usize;
        for lib in self.all_libraries_including_registered() {
            if queued >= MAX_BACKFILL_PER_PASS {
                break;
            }
            let pending: Vec<(u64, String, String)> = {
                let snap = lib.read_snapshot();
                let sidecar = lib.sidecar.load_full();
                snap.cards_by_path
                    .values()
                    .filter(|entry| {
                        let card = &entry.0;
                        let status = entry.1;
                        if card.archived || snap.is_superseded(card) {
                            return false;
                        }
                        if self.vectors.get(&card.uri).is_some() {
                            return false;
                        }
                        let sidecar_has = sidecar.as_ref().is_some_and(|s| {
                            s.row_for_uri(&card.uri).is_some_and(|row| {
                                s.hot_flags(row) & axon_memory_mmap::layout::FLAG_HAS_VECTOR != 0
                            })
                        });
                        !sidecar_has
                            || matches!(
                                status,
                                crate::CardEmbeddingStatus::Queued
                                    | crate::CardEmbeddingStatus::Failed
                            )
                    })
                    .take(MAX_BACKFILL_PER_PASS - queued)
                    .map(|entry| {
                        let card = &entry.0;
                        let text =
                            format!("{}\n{}\n{}", card.title, card.summary, card.trigger_cue);
                        (card.card_id, card.uri.clone(), text)
                    })
                    .collect()
            };
            for (card_id, uri, text) in pending {
                self.enqueue_card_embedding(Arc::clone(&lib), card_id, uri, text);
                queued += 1;
            }
        }
        queued
    }

    /// 后台独立 WAL 写入队列（与 HTTP embedding 线程彻底解耦，合并批量落盘）。
    pub fn enqueue_wal_task<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        static TX: OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
        let sender = TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
            std::thread::Builder::new()
                .name("axon-mem-wal-worker".to_owned())
                .spawn(move || {
                    while let Ok(task) = rx.recv() {
                        task();
                        for extra in rx.try_iter() {
                            extra();
                        }
                    }
                })
                .ok();
            tx
        });
        let _ = sender.send(Box::new(job));
    }

    /// 纯内存快路径：查找卡片所属库根目录（0 磁盘 IO，仅供 WAL 后台分组使用）。
    #[must_use]
    pub fn find_library_root_for_card_fast(&self, card_id: u64) -> Option<PathBuf> {
        if let Ok(guard) = self.registry.read() {
            for lib in guard.libs.values() {
                if lib.read_snapshot().by_id.contains_key(&card_id) {
                    return Some(lib.library_root.clone());
                }
            }
        }
        None
    }

    /// 后台异步 embedding 任务调度（进程内单线程队列）。
    pub fn enqueue_embedding_task<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        static TX: OnceLock<std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
        let sender = TX.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
            std::thread::Builder::new()
                .name("axon-mem-embed-worker".to_owned())
                .spawn(move || {
                    while let Ok(task) = rx.recv() {
                        task();
                    }
                })
                .ok();
            tx
        });
        let _ = sender.send(Box::new(job));
    }
}
