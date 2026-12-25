//! `notify` 外部编辑器变更监听：只标记 dirty 目录并防抖重读，杜绝半截 YAML 覆盖已召回旧版。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use axon_domain::AxonResult;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

const DEBOUNCE_MS: u64 = 250;

/// 目录防抖状态。
#[derive(Default)]
struct DebounceState {
    dirty_dirs: HashMap<PathBuf, Instant>,
    palace_dirty: bool,
}

/// 单库外改同步器：监听 `cards/` 与 `palace/` 目录，Condvar 事件驱动防抖 250ms（空闲 0 唤醒）。
pub struct ExternalCardWatcher {
    _watcher: RecommendedWatcher,
    state: Arc<(Mutex<DebounceState>, Condvar)>,
}

impl std::fmt::Debug for ExternalCardWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalCardWatcher")
            .finish_non_exhaustive()
    }
}

impl ExternalCardWatcher {
    /// 启动监听并注册防抖回调（参数 `palace_dirty` 表示 `palace/` 目录发生变更）。
    pub fn start<F>(library_root: &Path, on_dirty: F) -> AxonResult<Self>
    where
        F: Fn(bool) + Send + 'static,
    {
        let cards_root = library_root.join("cards");
        let palace_root = library_root.join("palace");
        std::fs::create_dir_all(&cards_root).map_err(|error| {
            axon_domain::AxonError::memory_persistence(format!("create cards dir: {error}"))
        })?;

        let cards_root_for_event = cards_root.clone();
        let palace_root_for_event = palace_root.clone();
        let dirty_for_event = Arc::new((Mutex::new(DebounceState::default()), Condvar::new()));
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
                let (lock, cvar) = &*dirty_clone;
                let mut touched = false;
                if let Ok(mut guard) = lock.lock() {
                    let now = Instant::now();
                    for path in &event.paths {
                        if !path.extension().is_some_and(|ext| ext == "md")
                            && path != &cards_root_for_event
                            && path != &palace_root_for_event
                        {
                            continue;
                        }
                        if path.starts_with(&palace_root_for_event) {
                            guard.palace_dirty = true;
                        }
                        if let Some(parent) = path.parent() {
                            guard.dirty_dirs.insert(parent.to_path_buf(), now);
                            touched = true;
                        }
                    }
                }
                if touched {
                    cvar.notify_one();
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
        if palace_root.is_dir() {
            let _ = watcher.watch(&palace_root, RecursiveMode::Recursive);
        }

        let library_root_buf = library_root.to_path_buf();
        let state_for_worker = Arc::clone(&dirty_for_event);
        let weak_state = Arc::downgrade(&state_for_worker);
        let root_for_worker = library_root_buf.clone();

        std::thread::Builder::new()
            .name(format!("mem-watch-{}", short_root_label(library_root)))
            .spawn(move || {
                debounce_loop(&weak_state, &root_for_worker, on_dirty);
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
        self.state.0.lock().map_or(0, |s| s.dirty_dirs.len())
    }
}

impl Drop for ExternalCardWatcher {
    fn drop(&mut self) {
        self.state.1.notify_all();
    }
}

fn debounce_loop<F>(
    weak_state: &Weak<(Mutex<DebounceState>, Condvar)>,
    _library_root: &Path,
    on_dirty: F,
) where
    F: Fn(bool),
{
    loop {
        let Some(state) = weak_state.upgrade() else {
            break;
        };
        let (due_count, palace_dirty) = {
            let (lock, cvar) = &*state;
            let Ok(mut guard) = lock.lock() else {
                continue;
            };
            while guard.dirty_dirs.is_empty() {
                if weak_state.strong_count() == 1 {
                    return;
                }
                guard = match cvar.wait_timeout(guard, Duration::from_millis(500)) {
                    Ok((g, _)) => g,
                    Err(p) => p.into_inner().0,
                };
            }
            let now = Instant::now();
            let earliest_wait = guard
                .dirty_dirs
                .values()
                .map(|ts| {
                    Duration::from_millis(DEBOUNCE_MS).saturating_sub(now.duration_since(*ts))
                })
                .min()
                .unwrap_or(Duration::ZERO);
            if !earliest_wait.is_zero() {
                guard = match cvar.wait_timeout(guard, earliest_wait) {
                    Ok((g, _)) => g,
                    Err(p) => p.into_inner().0,
                };
            }
            let now = Instant::now();
            let ready: Vec<PathBuf> = guard
                .dirty_dirs
                .iter()
                .filter(|(_, ts)| now.duration_since(**ts).as_millis() >= DEBOUNCE_MS as u128)
                .map(|(dir, _)| dir.clone())
                .collect();
            for dir in &ready {
                guard.dirty_dirs.remove(dir);
            }
            let p_dirty = if !ready.is_empty() && guard.palace_dirty {
                guard.palace_dirty = false;
                true
            } else {
                false
            };
            (ready.len(), p_dirty)
        };
        drop(state);
        if due_count > 0 || palace_dirty {
            on_dirty(palace_dirty);
        }
    }
}

fn short_root_label(root: &Path) -> String {
    root.file_name()
        .map(|s| s.to_string_lossy().chars().take(8).collect())
        .unwrap_or_else(|| "mem".to_owned())
}
