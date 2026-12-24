//! `notify` 外部编辑器变更监听：只标记 dirty 目录并防抖重读，杜绝半截 YAML 覆盖已召回旧版。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axon_domain::AxonResult;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::card::types::CardDiagnostic;

use super::super::card::codec::read_card_file;
use super::super::card::types::MemoryCard;
use super::fs_atomic::is_visible_card_path;

const DEBOUNCE_MS: u64 = 250;

/// 目录防抖状态。
#[derive(Default)]
struct DebounceState {
    dirty_dirs: HashMap<PathBuf, Instant>,
}

/// 单库外改同步器：监听 `cards/` 目录，防抖 250ms 后重读 dirty 子目录，把结果交给回调。
pub struct ExternalCardWatcher {
    _watcher: RecommendedWatcher,
    state: Arc<Mutex<DebounceState>>,
}

impl std::fmt::Debug for ExternalCardWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalCardWatcher")
            .finish_non_exhaustive()
    }
}

impl ExternalCardWatcher {
    /// 启动监听并注册防抖回调（回调收到本库重读后的变更卡片/移除路径列表）。
    pub fn start<F>(library_root: &Path, apply_changes: F) -> AxonResult<Self>
    where
        F: Fn(
                Vec<(PathBuf, MemoryCard, crate::card::types::CardEmbeddingStatus)>,
                Vec<PathBuf>,
                Vec<CardDiagnostic>,
            ) + Send
            + 'static,
    {
        let cards_root = library_root.join("cards");
        std::fs::create_dir_all(&cards_root).map_err(|error| {
            axon_domain::AxonError::memory_persistence(format!("create cards dir: {error}"))
        })?;

        let cards_root_for_event = cards_root.clone();
        let dirty_for_event = Arc::new(Mutex::new(DebounceState::default()));
        let dirty_clone = Arc::clone(&dirty_for_event);

        let mut watcher = RecommendedWatcher::new(
            move |event: notify::Result<notify::Event>| {
                let Ok(event) = event else { return };
                if !matches!(
                    event.kind,
                    EventKind::Create(_)
                        | EventKind::Modify(_)
                        | EventKind::Remove(_)
                        | EventKind::Any
                ) {
                    return;
                }
                if let Ok(mut guard) = dirty_clone.lock() {
                    let now = Instant::now();
                    for path in &event.paths {
                        if !path.extension().is_some_and(|ext| ext == "md")
                            && path != &cards_root_for_event
                        {
                            continue;
                        }
                        if let Some(parent) = path.parent() {
                            guard.dirty_dirs.insert(parent.to_path_buf(), now);
                        }
                    }
                }
            },
            notify::Config::default(),
        )
        .map_err(|error| {
            axon_domain::AxonError::memory_persistence(format!("notify init failed: {error}"))
        })?;

        watcher
            .watch(&cards_root, RecursiveMode::Recursive)
            .map_err(|error| {
                axon_domain::AxonError::memory_persistence(format!("notify watch failed: {error}"))
            })?;

        let library_root_buf = library_root.to_path_buf();
        let state_for_worker = Arc::clone(&dirty_for_event);
        let weak_state = Arc::downgrade(&state_for_worker) as Weak<Mutex<DebounceState>>;
        let root_for_worker = library_root_buf.clone();

        std::thread::Builder::new()
            .name(format!("mem-watch-{}", short_root_label(library_root)))
            .spawn(move || {
                debounce_loop(&weak_state, &root_for_worker, apply_changes);
            })
            .map_err(|error| {
                axon_domain::AxonError::memory_persistence(format!(
                    "spawn watcher thread failed: {error}"
                ))
            })?;

        Ok(Self {
            _watcher: watcher,
            state: state_for_worker,
        })
    }

    /// 当前待处理 dirty 目录数（监控指标用）。
    #[must_use]
    pub fn pending_dirty_dirs(&self) -> usize {
        self.state.lock().map_or(0, |s| s.dirty_dirs.len())
    }
}

fn debounce_loop<F>(weak_state: &Weak<Mutex<DebounceState>>, library_root: &Path, apply_changes: F)
where
    F: Fn(
        Vec<(PathBuf, MemoryCard, crate::card::types::CardEmbeddingStatus)>,
        Vec<PathBuf>,
        Vec<CardDiagnostic>,
    ),
{
    loop {
        std::thread::sleep(Duration::from_millis(80));
        let Some(state) = weak_state.upgrade() else {
            break;
        };
        // 若 ExternalCardWatcher 被 drop（state 强引用归零后 weak 升级失败），线程自动退出；
        // 但这里持有的是 dirty_for_event 的 Weak，由 watcher 内部 Arc 保活。额外检测 watcher 存活靠 Weak 升级：
        // 当 watcher drop 时 Arc 引用计数归零，循环退出。
        let now = Instant::now();
        let due_dirs: Vec<PathBuf> = {
            let Ok(mut guard) = state.lock() else {
                continue;
            };
            let ready: Vec<PathBuf> = guard
                .dirty_dirs
                .iter()
                .filter(|(_, ts)| now.duration_since(**ts).as_millis() >= DEBOUNCE_MS as u128)
                .map(|(dir, _)| dir.clone())
                .collect();
            for dir in &ready {
                guard.dirty_dirs.remove(dir);
            }
            ready
        };
        if due_dirs.is_empty() {
            drop(state);
            continue;
        }
        drop(state);

        let mut upserts = Vec::new();
        let removed: Vec<std::path::PathBuf> = Vec::new();
        let mut diagnostics = Vec::new();
        for dir in &due_dirs {
            if !dir.starts_with(library_root.join("cards")) {
                continue;
            }
            // 对本目录下所有 .md 重新解析；解析失败的文件保留内存中旧版（不放进 removed），仅上报 diagnostic。
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !is_visible_card_path(&path) {
                        continue;
                    }
                    match read_card_file(&path, library_root) {
                        Ok((card, status)) => upserts.push((path, card, status)),
                        Err(error) => diagnostics.push(CardDiagnostic {
                            relative_path: path
                                .strip_prefix(library_root)
                                .unwrap_or(&path)
                                .to_string_lossy()
                                .replace('\\', "/"),
                            message: error.to_string(),
                        }),
                    }
                }
            }
        }
        if !upserts.is_empty()
            || !removed.is_empty()
            || !diagnostics.is_empty()
            || !due_dirs.is_empty()
        {
            apply_changes(upserts, Vec::new(), diagnostics);
        }
        let _ = removed;
    }
}

fn short_root_label(root: &Path) -> String {
    root.file_name()
        .map(|s| s.to_string_lossy().chars().take(8).collect())
        .unwrap_or_else(|| "mem".to_owned())
}
