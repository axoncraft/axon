//! `MemoryHub`：跨 Personal 与多个 Workspace 物理库的进程级编排与路由中心。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use axon_config::AxonConfig;
use axon_domain::{AxonError, AxonResult, MemoryKind};

use crate::card::types::{CardWriteDraft, CardWriteOutcome, MemoryCardRecord, is_personal_kind};
use crate::library::LibraryRuntime;
use crate::retrieval::MemoryHybridScope;
use crate::scope::{
    AXON_HOME_MEMORY_NAMESPACE, WorkspaceMemoryLocation, memory_scope_refs_in_axon_root,
    personal_library_root, personal_memory_namespace, registered_workspace_location_for_namespace,
    resolve_workspace_location,
};

#[path = "hub_embedding.rs"]
pub(crate) mod hub_embedding;
#[path = "hub_search.rs"]
pub(crate) mod hub_search;

/// 默认 embedding 维度（未配置模型维度时的回落值）。
pub const MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION: usize = 1024;

/// 列表归档过滤状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryArchiveStatus {
    /// 未归档且未被替代。
    Active,
    /// 已归档或已被替代。
    Archived,
    /// 全部卡片（含归档与已替代）。
    All,
}

impl MemoryArchiveStatus {
    /// 代码字符串。
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::All => "all",
        }
    }

    /// 解析代码。
    #[must_use]
    pub fn from_code(value: &str) -> Option<Self> {
        match value.trim() {
            "active" => Some(Self::Active),
            "archived" => Some(Self::Archived),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// 可见范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryVisibility<'a> {
    /// 全部可见（CLI 运维视角）。
    All,
    /// 仅 Workspace 卡。
    Workspace,
    /// 仅指定 owner 的 Personal 卡。
    Personal(&'a str),
    /// 所有 Workspace 卡 + 指定 owner 的 Personal 卡。
    OwnerScoped(&'a str),
}

/// 检索运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryRetrievalMode {
    /// 关键词 + 向量混合。
    Hybrid,
    /// 纯文本降级。
    TextFallback,
    /// 核心降级。
    CoreFallback,
}

/// 分页游标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryTimelineCursor {
    /// 上一页最后一条更新时间。
    pub updated_at_ms: u64,
    /// 上一页最后一条卡片 ID。
    pub memory_id: u64,
}

/// 按类型统计数量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryKindCount {
    /// 类型。
    pub memory_kind: MemoryKind,
    /// 数量。
    pub count: usize,
}

/// 作用域聚合项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryScopeFacet {
    /// namespace 引用。
    pub namespace_ref: String,
    /// `personal` 或 `workspace`。
    pub scope_kind: &'static str,
    /// 数量。
    pub record_count: usize,
}

/// Hub 内部已知的库句柄注册表。
#[derive(Default)]
pub(crate) struct LibraryRegistry {
    pub(crate) libs: HashMap<PathBuf, Arc<LibraryRuntime>>,
}

impl LibraryRegistry {
    pub(crate) fn get_or_open(
        &mut self,
        root: PathBuf,
        is_personal: bool,
    ) -> AxonResult<Arc<LibraryRuntime>> {
        if let Some(lib) = self.libs.get(&root) {
            return Ok(Arc::clone(lib));
        }
        let lib = LibraryRuntime::open(root.clone(), is_personal)?;
        self.libs.insert(root, Arc::clone(&lib));
        Ok(lib)
    }
}

/// 长期记忆核心中枢。
pub struct MemoryHub {
    /// 用户 Axon 根目录。
    pub axon_root: PathBuf,
    /// 是否启用远端 embedding。
    pub embedding_enabled: bool,
    /// 默认维度。
    pub dimension: usize,
    /// 当前向量模型指纹（`<model>:<dim>` 或 `"disabled"`）。
    pub model_fingerprint: String,
    pub(crate) registry: RwLock<LibraryRegistry>,
    pub(crate) vectors: Arc<crate::embedding::MemoryVectorStore>,
    /// 反向发现的工作区库路径。
    pub(crate) known_workspace_roots: RwLock<HashSet<PathBuf>>,
    pub(crate) catalog_sync_ms: std::sync::atomic::AtomicU64,
    pub(crate) catalog_file_stamp: std::sync::Mutex<Option<crate::library_refresh::FileStamp>>,
    pub(crate) config_path: RwLock<Option<PathBuf>>,
    pub(crate) inflight_embeddings: std::sync::Mutex<HashSet<String>>,
}

impl std::fmt::Debug for MemoryHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryHub")
            .field("axon_root", &self.axon_root)
            .field("embedding_enabled", &self.embedding_enabled)
            .finish_non_exhaustive()
    }
}

impl MemoryHub {
    /// 为指定 Axon 根目录构造（供测试与显式上下文使用）。
    pub fn for_axon_root(
        axon_root: PathBuf,
        embedding_enabled: bool,
        dimension: usize,
    ) -> Arc<Self> {
        let fingerprint = if embedding_enabled {
            format!("dim:{dimension}")
        } else {
            "disabled".to_owned()
        };
        Self::for_axon_root_with_fingerprint(axon_root, embedding_enabled, dimension, fingerprint)
    }

    /// 带显式模型指纹构造。
    pub fn for_axon_root_with_fingerprint(
        axon_root: PathBuf,
        embedding_enabled: bool,
        dimension: usize,
        model_fingerprint: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            axon_root,
            embedding_enabled,
            dimension,
            model_fingerprint,
            registry: RwLock::new(LibraryRegistry::default()),
            vectors: Arc::new(crate::embedding::MemoryVectorStore::default()),
            known_workspace_roots: RwLock::new(HashSet::new()),
            catalog_sync_ms: std::sync::atomic::AtomicU64::new(0),
            catalog_file_stamp: std::sync::Mutex::new(None),
            config_path: RwLock::new(None),
            inflight_embeddings: std::sync::Mutex::new(HashSet::new()),
        })
    }

    /// 进程级按 `axon_root` 共享 Hub（CLI 与 HTTP 适配器共用同一份实例）。
    pub fn shared_for_axon_root(
        axon_root: PathBuf,
        embedding_enabled: bool,
        dimension: usize,
        model_fingerprint: String,
    ) -> Arc<Self> {
        type HubCache = HashMap<(PathBuf, bool, String), Arc<MemoryHub>>;
        static CACHE: OnceLock<RwLock<HubCache>> = OnceLock::new();
        let canonical = axon_root
            .canonicalize()
            .unwrap_or_else(|_| axon_root.clone());
        let key = (canonical, embedding_enabled, model_fingerprint.clone());
        let cache = CACHE.get_or_init(|| RwLock::new(HashMap::new()));
        if let Ok(guard) = cache.read()
            && let Some(existing) = guard.get(&key)
        {
            return Arc::clone(existing);
        }
        let mut guard = cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.get(&key) {
            return Arc::clone(existing);
        }
        let hub = Self::for_axon_root_with_fingerprint(
            axon_root,
            embedding_enabled,
            dimension,
            model_fingerprint,
        );
        guard.insert(key, Arc::clone(&hub));
        hub
    }

    /// 从配置路径构造。
    pub fn from_config_path(config_path: &Path, config: &AxonConfig) -> Result<Arc<Self>, String> {
        let axon_root = resolve_memory_axon_root(config_path)
            .map_err(|_| "无法解析用户级 Axon 目录".to_owned())?;
        let dimension = crate::memory_embedding_dimension(config);
        let fingerprint = if config.memory.embedding.enabled {
            format!("{}:{}", config.memory.embedding.model.trim(), dimension)
        } else {
            "disabled".to_owned()
        };
        let hub = Self::for_axon_root_with_fingerprint(
            axon_root,
            config.memory.embedding.enabled,
            dimension,
            fingerprint,
        );
        hub.set_config_path(config_path);
        Ok(hub)
    }

    /// 进程级共享 Hub 缓存（同一 axon_root 只扫描一次磁盘）。
    pub fn shared_for_config(config_path: &Path, config: &AxonConfig) -> Result<Arc<Self>, String> {
        let axon_root = resolve_memory_axon_root(config_path)
            .map_err(|_| "无法解析用户级 Axon 目录".to_owned())?;
        let dimension = crate::memory_embedding_dimension(config);
        let fingerprint = if config.memory.embedding.enabled {
            format!("{}:{}", config.memory.embedding.model.trim(), dimension)
        } else {
            "disabled".to_owned()
        };
        let hub = Self::shared_for_axon_root(
            axon_root,
            config.memory.embedding.enabled,
            dimension,
            fingerprint,
        );
        hub.set_config_path(config_path);
        Ok(hub)
    }

    /// 更新本 Hub 关联的真实配置文件路径（供异步向量回补读取）。
    pub fn set_config_path(&self, path: &Path) {
        if let Ok(mut guard) = self.config_path.write() {
            *guard = Some(path.to_path_buf());
        }
    }

    pub(crate) fn resolved_config_path(&self) -> PathBuf {
        self.config_path
            .read()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_else(|| self.axon_root.join("config.toml"))
    }

    /// 向量存储访问器。
    #[must_use]
    pub fn vector_store(&self) -> &crate::embedding::MemoryVectorStore {
        &self.vectors
    }

    /// 记忆路径描述（`memory_dir` 为个人卡片库根，`db_path` 为兼容别名指向库目录）。
    #[must_use]
    pub fn config(&self) -> crate::MemoryConfigPaths {
        crate::MemoryConfigPaths {
            axon_root: self.axon_root.clone(),
            memory_dir: personal_library_root(&self.axon_root),
            db_path: personal_library_root(&self.axon_root),
        }
    }

    /// 检索模式（开启 embedding 为 Hybrid，否则 TextFallback）。
    #[must_use]
    pub fn retrieval_mode(&self) -> MemoryRetrievalMode {
        if self.embedding_enabled {
            MemoryRetrievalMode::Hybrid
        } else {
            MemoryRetrievalMode::TextFallback
        }
    }

    /// Personal 库（懒打开并常驻）。
    pub fn personal_library(&self) -> AxonResult<Arc<LibraryRuntime>> {
        let root = personal_library_root(&self.axon_root);
        self.get_or_open_lib(root, true)
    }

    pub(crate) fn get_or_open_lib(
        &self,
        root: PathBuf,
        is_personal: bool,
    ) -> AxonResult<Arc<LibraryRuntime>> {
        let root = crate::library_card_ops::normalize_library_root(&root);
        let effective_personal = is_personal
            || crate::scope::normalize_path_key(&root)
                == crate::scope::normalize_path_key(&personal_library_root(&self.axon_root));
        if let Ok(guard) = self.registry.read()
            && let Some(lib) = guard.libs.get(&root)
        {
            return Ok(Arc::clone(lib));
        }
        let mut guard = self
            .registry
            .write()
            .map_err(|_| AxonError::memory_persistence("library registry lock poisoned"))?;
        let lib = guard.get_or_open(root, effective_personal)?;
        lib.attach_vector_store(Arc::clone(&self.vectors));
        lib.set_model_fingerprint(&self.model_fingerprint);
        Ok(lib)
    }

    /// 解析工作地点对应的工作区库。
    pub fn workspace_library_for_cwd(
        &self,
        cwd: &Path,
    ) -> AxonResult<(Arc<LibraryRuntime>, WorkspaceMemoryLocation)> {
        let loc = resolve_workspace_location(cwd, &self.axon_root)?;
        let lib = self.get_or_open_lib(loc.library_root.clone(), false)?;
        self.persist_workspace_catalog_entry(&loc);
        self.remember_ws_root(loc.library_root.clone());
        Ok((lib, loc))
    }

    pub(crate) fn remember_ws_root(&self, root: PathBuf) {
        if let Ok(mut known) = self.known_workspace_roots.write() {
            known.insert(root);
        }
    }

    pub(crate) fn find_open_lib_by_namespace(
        &self,
        namespace_ref: &str,
    ) -> AxonResult<Option<Arc<LibraryRuntime>>> {
        self.ensure_catalog_synced(false);
        let guard = self
            .registry
            .read()
            .map_err(|_| AxonError::memory_persistence("library registry lock poisoned"))?;
        for lib in guard.libs.values() {
            if lib.is_personal {
                continue;
            }
            if namespace_ref == AXON_HOME_MEMORY_NAMESPACE
                && crate::scope::normalize_path_key(&lib.library_root)
                    == crate::scope::normalize_path_key(
                        &self
                            .axon_root
                            .join(crate::scope::AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME),
                    )
            {
                return Ok(Some(Arc::clone(lib)));
            }
            let snap = lib.snapshot();
            if snap
                .cards_by_path
                .values()
                .any(|entry| entry.0.namespace_ref == namespace_ref)
            {
                return Ok(Some(Arc::clone(lib)));
            }
        }
        Ok(None)
    }

    fn resolve_library_for_write(
        self: &Arc<Self>,
        kind: MemoryKind,
        scope: &MemoryHybridScope,
        cwd_hint: Option<&Path>,
        workspace_root_hint: Option<&Path>,
    ) -> AxonResult<ResolvedWriteTarget> {
        if is_personal_kind(kind) {
            let lib = self.personal_library()?;
            let owner = scope
                .user_ref
                .clone()
                .or_else(|| {
                    scope
                        .namespace_ref
                        .strip_prefix("personal:")
                        .map(str::to_owned)
                })
                .ok_or_else(|| AxonError::invalid_input("Personal 记忆缺少 owner"))?;
            let ns = personal_memory_namespace(&owner);
            return Ok(ResolvedWriteTarget {
                lib,
                namespace_ref: ns,
                user_ref: Some(owner),
                workspace_root: None,
            });
        }

        let location = if let Some(root) = workspace_root_hint {
            resolve_workspace_location(root, &self.axon_root)?
        } else if let Some(cwd) = cwd_hint {
            resolve_workspace_location(cwd, &self.axon_root)?
        } else {
            let ns = normalize_ns(&scope.namespace_ref);
            if ns == AXON_HOME_MEMORY_NAMESPACE {
                resolve_workspace_location(&self.axon_root, &self.axon_root)?
            } else if let Some(known_loc) = registered_workspace_location_for_namespace(&ns) {
                known_loc
            } else if let Some(lib) = self.find_open_lib_by_namespace(&ns)? {
                let root = lib
                    .snapshot()
                    .cards_by_path
                    .values()
                    .find_map(|entry| entry.0.workspace_root.clone())
                    .unwrap_or_else(|| lib.library_root.clone());
                WorkspaceMemoryLocation {
                    library_root: lib.library_root.clone(),
                    namespace_ref: ns.clone(),
                    workspace_root: Some(root),
                    is_axon_home_bucket: false,
                }
            } else {
                return Err(AxonError::invalid_input(
                    "仓库记忆必须提供文件夹目录（workspacePath）",
                ));
            }
        };

        let lib = self.get_or_open_lib(location.library_root.clone(), false)?;
        self.persist_workspace_catalog_entry(&location);
        self.remember_ws_root(location.library_root.clone());
        let ns = location.namespace_ref.clone();
        Ok(ResolvedWriteTarget {
            lib,
            namespace_ref: ns,
            user_ref: None,
            workspace_root: location.workspace_root,
        })
    }

    /// 单卡片写入（异步投 embedding 队列，写完 `.md` 与内存表后立即返回）。
    pub fn write_card_for_scope(
        self: &Arc<Self>,
        kind: MemoryKind,
        scope: &MemoryHybridScope,
        draft: CardWriteDraft,
        now_ms: u64,
        cwd_hint: Option<&Path>,
        workspace_root_hint: Option<&Path>,
    ) -> AxonResult<CardWriteOutcome> {
        let target = self.resolve_library_for_write(kind, scope, cwd_hint, workspace_root_hint)?;
        let outcome = target.lib.write_card(
            draft,
            now_ms,
            target.user_ref,
            &target.namespace_ref,
            target.workspace_root,
            self.embedding_enabled,
        )?;
        let lib = target.lib;
        let mut outcome = outcome;
        if self.embedding_enabled && outcome.embedding_status != crate::CardEmbeddingStatus::Ready {
            let text = format!(
                "{}\n{}\n{}",
                outcome.card.title, outcome.card.summary, outcome.card.trigger_cue
            );
            self.enqueue_card_embedding(
                Arc::clone(&lib),
                outcome.card.card_id,
                outcome.card.uri.clone(),
                text,
            );
        }
        if !outcome.merged_existing
            && self.embedding_enabled
            && let Some(new_vec) = self.vectors.get(&outcome.card.uri)
            && !new_vec.is_empty()
        {
            outcome.similar_existing =
                lib.find_similar_existing_card(&outcome.card, &new_vec, &self.vectors, 0.96);
        }
        Ok(outcome)
    }

    /// 按 card_id 在所有已加载库中查找（先纯内存快路径，未命中再触发目录同步）。
    #[must_use]
    pub fn find_card_anywhere(
        &self,
        card_id: u64,
        now_ms: u64,
    ) -> Option<(Arc<LibraryRuntime>, MemoryCardRecord)> {
        if let Ok(guard) = self.registry.read() {
            for lib in guard.libs.values() {
                if let Some(rec) = lib.record_by_id_fast(card_id, now_ms) {
                    return Some((Arc::clone(lib), rec));
                }
            }
        }
        self.ensure_catalog_synced(false);
        for force in [false, true] {
            if force {
                self.ensure_catalog_synced(true);
            }
            for lib in self.all_libraries_including_registered() {
                if let Some(rec) = lib.record_by_id(card_id, now_ms) {
                    return Some((lib, rec));
                }
            }
        }
        None
    }

    /// 按 uri 在所有已加载库中查找（先纯内存快路径，未命中再触发目录同步）。
    #[must_use]
    pub fn find_card_by_uri_anywhere(
        &self,
        uri: &str,
        now_ms: u64,
    ) -> Option<(Arc<LibraryRuntime>, MemoryCardRecord)> {
        if let Ok(guard) = self.registry.read() {
            for lib in guard.libs.values() {
                if let Some(rec) = lib.record_by_uri_fast(uri, now_ms) {
                    return Some((Arc::clone(lib), rec));
                }
            }
        }
        self.ensure_catalog_synced(false);
        for force in [false, true] {
            if force {
                self.ensure_catalog_synced(true);
            }
            for lib in self.all_libraries_including_registered() {
                if let Some(rec) = lib.record_by_uri(uri, now_ms) {
                    return Some((lib, rec));
                }
            }
        }
        None
    }

    /// 归档。
    pub fn archive_card(&self, card_id: u64, now_ms: u64) -> AxonResult<MemoryCardRecord> {
        let (lib, _) = self
            .find_card_anywhere(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
        lib.set_archived(card_id, true, now_ms)?;
        lib.record_by_id(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence("归档后读取失败"))
    }

    /// 取消归档。
    pub fn unarchive_card(&self, card_id: u64, now_ms: u64) -> AxonResult<MemoryCardRecord> {
        let (lib, _) = self
            .find_card_anywhere(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
        lib.set_archived(card_id, false, now_ms)?;
        lib.record_by_id(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence("取消归档后读取失败"))
    }

    /// 遗忘（移入 `.trash/`，并同步清理内存向量）。
    pub fn forget_card(&self, card_id: u64, now_ms: u64) -> AxonResult<()> {
        let (lib, rec) = self
            .find_card_anywhere(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
        self.vectors.remove(&rec.uri);
        lib.forget_card(card_id, now_ms)
    }

    /// 永久删除卡片文件。
    pub fn delete_card(&self, card_id: u64) -> AxonResult<()> {
        let (lib, rec) = self
            .find_card_anywhere(card_id, crate::now_unix_ms())
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
        self.vectors.remove(&rec.uri);
        lib.delete_card(card_id)
    }

    /// 原地修订卡片（保持同 card_id；失效旧向量并异步重算，带退避重试与真实配置路径）。
    pub fn revise_card(
        self: &Arc<Self>,
        card_id: u64,
        draft: &CardWriteDraft,
        now_ms: u64,
    ) -> AxonResult<MemoryCardRecord> {
        let (lib, _) = self
            .find_card_anywhere(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
        let updated = lib.revise_card(card_id, draft, now_ms)?;
        self.vectors.remove(&updated.uri);
        if self.embedding_enabled {
            lib.update_embedding_status(card_id, crate::CardEmbeddingStatus::Queued);
            let text = format!(
                "{}\n{}\n{}",
                updated.title, updated.summary, updated.trigger_cue
            );
            self.enqueue_card_embedding(Arc::clone(&lib), card_id, updated.uri.clone(), text);
        }
        lib.record_by_id(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence("修订后读取失败"))
    }

    /// 旧 helper 兼容：从 `personal:<owner>` 提取 owner。
    #[must_use]
    pub fn legacy_personal_scope_from_ns(namespace_ref: &str) -> Option<String> {
        namespace_ref.strip_prefix("personal:").map(str::to_owned)
    }
}

/// 解析长期记忆所属的用户级 `axon_root`（与全仓 `runtime_axon_root_path` 同一口径：
/// 显式 `--config` 路径落在 `~/.axon` 外时取配置所在目录，否则取 `AXON_RUNTIME_ROOT` 或 `~/.axon`）。
pub fn resolve_memory_axon_root(config_path: &Path) -> Result<PathBuf, String> {
    axon_config::runtime_axon_root_path(config_path)
        .map_err(|error| format!("解析 axon_root 失败: {error}"))
}

pub(crate) fn normalize_ns(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return AXON_HOME_MEMORY_NAMESPACE.to_owned();
    }
    crate::scope::normalize_namespace_ref(trimmed)
}

/// 兼容旧导出：`memory_scope_refs` 指定 axon_root 的桥接。
pub fn scope_refs_for_cwd(cwd: &Path, axon_root: &Path) -> crate::scope::MemoryWriteScope {
    memory_scope_refs_in_axon_root(cwd, axon_root)
}

struct ResolvedWriteTarget {
    lib: Arc<LibraryRuntime>,
    namespace_ref: String,
    user_ref: Option<String>,
    workspace_root: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_paths_share_single_library_runtime() {
        let temp = axon_test_support::test_temp_dir();
        let axon_root = temp.path().join("root");
        let library_root = axon_root.join(crate::scope::AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME);
        std::fs::create_dir_all(&library_root).expect("创建测试库目录");
        let hub = MemoryHub::for_axon_root(
            axon_root,
            false,
            crate::MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION,
        );
        let direct = hub
            .get_or_open_lib(library_root.clone(), false)
            .expect("直接路径打开库");
        let alias = library_root.join("cards").join("..");
        let aliased = hub.get_or_open_lib(alias, false).expect("别名路径打开库");
        assert!(
            Arc::ptr_eq(&direct, &aliased),
            "同一物理库的别名路径必须复用同一 LibraryRuntime 实例"
        );
        let registry = hub.registry.read().expect("registry 锁不应中毒");
        assert_eq!(registry.libs.len(), 1, "注册表不应出现同库重复实例");
    }

    #[test]
    fn normalize_library_root_stays_stable_for_missing_tail() {
        let temp = axon_test_support::test_temp_dir();
        let anchor = temp.path().join("anchor");
        std::fs::create_dir_all(&anchor).expect("创建锚点目录");
        let alias = anchor.join("..").join("pending").join("workspace-memory");
        let before = crate::library_card_ops::normalize_library_root(&alias);
        std::fs::create_dir_all(temp.path().join("pending").join("workspace-memory"))
            .expect("创建目标目录");
        let after = crate::library_card_ops::normalize_library_root(&alias);
        assert_eq!(before, after, "目录创建前后归一化路径必须一致");
        assert!(
            !before.to_string_lossy().contains(".."),
            "缺失尾部也必须完成规范化: {}",
            before.display()
        );
    }
}
