//! `MemoryHub` 已注册 Workspace 卡片库发现与挂载。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::hub::MemoryHub;
use crate::library::LibraryRuntime;
use crate::library_refresh::file_stamp_of;
use crate::scope::{
    AXON_HOME_MEMORY_NAMESPACE, AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME, WorkspaceMemoryLocation,
    normalize_path_key, personal_library_root, resolve_workspace_location,
};
use crate::storage::fs_atomic::{FileWriteLock, atomic_write_bytes};

/// 已注册工作区库发现扫描最小间隔（毫秒）。
const CATALOG_SYNC_INTERVAL_MS: u64 = 2_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceCatalogEntry {
    namespace_ref: String,
    library_root: String,
    workspace_root: Option<String>,
}

fn catalog_file_path(axon_root: &std::path::Path) -> std::path::PathBuf {
    axon_root.join(".index").join("workspaces.json")
}

fn read_catalog_entries(axon_root: &std::path::Path) -> Vec<WorkspaceCatalogEntry> {
    let Ok(raw) = std::fs::read_to_string(catalog_file_path(axon_root)) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<WorkspaceCatalogEntry>>(&raw).unwrap_or_default()
}

impl MemoryHub {
    /// 按周期同步已登记的 Workspace 卡片库（只挂载已存在 `cards/` 的库）。
    pub fn sync_registered_workspace_libraries(&self) -> Vec<Arc<LibraryRuntime>> {
        self.ensure_catalog_synced(false);
        self.all_non_personal_libraries()
    }

    fn collides_with_personal_library(&self, candidate: &std::path::Path) -> bool {
        normalize_path_key(candidate) == normalize_path_key(&personal_library_root(&self.axon_root))
    }

    /// 显式注册由调用方控制面提供的已注册工作区根目录（仅对存在 `cards/` 的库挂载并登记）。
    pub fn register_workspace_roots(&self, roots: &[PathBuf]) {
        for ws_root in roots {
            let Ok(location) = resolve_workspace_location(ws_root, &self.axon_root) else {
                continue;
            };
            if location.is_axon_home_bucket
                || self.collides_with_personal_library(&location.library_root)
            {
                continue;
            }
            if location.library_root.join("cards").is_dir() {
                let _ = self.get_or_open_lib(location.library_root.clone(), false);
                self.persist_workspace_catalog_entry(&location);
                self.remember_ws_root(location.library_root);
            }
        }
    }

    pub(crate) fn ensure_catalog_synced(&self, force: bool) {
        let now = crate::now_unix_ms();
        let last = self.catalog_sync_ms.load(Ordering::Acquire);
        if !force {
            if now.saturating_sub(last) < CATALOG_SYNC_INTERVAL_MS {
                return;
            }
            if self
                .catalog_sync_ms
                .compare_exchange(last, now, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return;
            }
        } else {
            self.catalog_sync_ms.store(now, Ordering::Release);
        }

        let catalog_path = catalog_file_path(&self.axon_root);
        let stamp = file_stamp_of(&catalog_path);
        if !force
            && let Ok(guard) = self.catalog_file_stamp.lock()
            && *guard == stamp
        {
            return;
        }
        if let Ok(mut guard) = self.catalog_file_stamp.lock() {
            *guard = stamp;
        }
        for entry in read_catalog_entries(&self.axon_root) {
            let lib_root = PathBuf::from(&entry.library_root);
            if self.collides_with_personal_library(&lib_root) {
                continue;
            }
            if lib_root.join("cards").is_dir() {
                let _ = self.get_or_open_lib(lib_root, false);
            }
        }
    }

    /// 持久化登记一个 Workspace 卡片库位置，供后续进程（含未共享内存缓存的 CLI/daemon）发现。
    pub(crate) fn persist_workspace_catalog_entry(&self, loc: &WorkspaceMemoryLocation) {
        if loc.is_axon_home_bucket || self.collides_with_personal_library(&loc.library_root) {
            return;
        }
        let index_dir = self.axon_root.join(".index");
        let Ok(_lock) = FileWriteLock::acquire(&index_dir, "workspace-catalog") else {
            return;
        };
        let mut entries = read_catalog_entries(&self.axon_root);
        let root_str = loc.library_root.to_string_lossy().into_owned();
        if let Some(existing) = entries.iter_mut().find(|e| e.library_root == root_str) {
            if existing.namespace_ref == loc.namespace_ref {
                return;
            }
            existing.namespace_ref = loc.namespace_ref.clone();
        } else {
            entries.push(WorkspaceCatalogEntry {
                namespace_ref: loc.namespace_ref.clone(),
                library_root: root_str,
                workspace_root: loc
                    .workspace_root
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
            });
        }
        entries.sort_by(|a, b| a.library_root.cmp(&b.library_root));
        if let Ok(bytes) = serde_json::to_vec_pretty(&entries) {
            let _ = atomic_write_bytes(&catalog_file_path(&self.axon_root), &bytes);
        }
    }

    /// 当前所有非 Personal 库（含已挂载的 Axon Home 桶库，按路径去重）。
    pub fn all_non_personal_libraries(&self) -> Vec<Arc<LibraryRuntime>> {
        let mut out: Vec<Arc<LibraryRuntime>> = Vec::new();
        if let Ok(guard) = self.registry.read() {
            for lib in guard.libs.values() {
                if !lib.is_personal
                    && !out
                        .iter()
                        .any(|existing| existing.library_root == lib.library_root)
                {
                    out.push(Arc::clone(lib));
                }
            }
        }
        out
    }

    /// 按 namespace 找到对应的工作区库（自动挂载已注册或本进程解析过的库位置）。
    pub fn workspace_libraries_for_namespace(
        &self,
        namespace_ref: &str,
    ) -> Vec<Arc<LibraryRuntime>> {
        self.ensure_catalog_synced(false);
        let trimmed = namespace_ref.trim();
        let norm = if trimmed.starts_with("workspace:") || trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            crate::hub::normalize_ns(trimmed)
        };
        if norm == AXON_HOME_MEMORY_NAMESPACE || trimmed.is_empty() {
            let home_lib = self
                .workspace_library_for_cwd(&self.axon_root)
                .ok()
                .map(|(l, _)| l);
            if let Some(lib) = home_lib
                && !self.has_non_personal_lib(&lib.library_root)
            {
                return vec![lib];
            }
        }
        if let Some(loc) = crate::scope::registered_workspace_location_for_namespace(trimmed)
            .or_else(|| crate::scope::registered_workspace_location_for_namespace(&norm))
            && loc.library_root.join("cards").is_dir()
        {
            let _ = self.get_or_open_lib(loc.library_root, false);
        }

        let mut matched = Vec::new();
        for lib in self.all_non_personal_libraries() {
            if norm == AXON_HOME_MEMORY_NAMESPACE
                && normalize_path_key(&lib.library_root)
                    == normalize_path_key(
                        &self.axon_root.join(AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME),
                    )
            {
                matched.push(lib);
                continue;
            }
            let snap = lib.read_snapshot();
            if snap
                .cards_by_path
                .values()
                .any(|entry| entry.0.namespace_ref == trimmed || entry.0.namespace_ref == norm)
            {
                matched.push(lib);
            }
        }
        matched
    }

    fn has_non_personal_lib(&self, root: &std::path::Path) -> bool {
        let target = normalize_path_key(root);
        self.all_non_personal_libraries()
            .iter()
            .any(|lib| normalize_path_key(&lib.library_root) == target)
    }
}
