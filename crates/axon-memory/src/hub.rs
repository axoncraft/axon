//! `MemoryHub`：跨 Personal 与多个 Workspace 物理库的进程级编排与路由中心。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use axon_config::AxonConfig;
use axon_domain::{AxonError, AxonResult, MemoryKind};

use crate::card::types::{CardWriteDraft, CardWriteOutcome, MemoryCardRecord, is_personal_kind};
use crate::embedding::embed_document_text;
use crate::library::LibraryRuntime;
use crate::retrieval::MemoryHybridScope;
use crate::scope::{
    AXON_HOME_MEMORY_NAMESPACE, WorkspaceMemoryLocation, memory_scope_refs_in_axon_root,
    personal_library_root, personal_memory_namespace, registered_workspace_location_for_namespace,
    resolve_workspace_location,
};

#[path = "hub_search.rs"]
pub(crate) mod hub_search;

/// 默认 embedding 维度。
pub const MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION: usize = 1_536;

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
    pub(crate) registry: Mutex<LibraryRegistry>,
    pub(crate) vectors: Arc<crate::embedding::MemoryVectorStore>,
    /// 反向发现的工作区库路径。
    pub(crate) known_workspace_roots: RwLock<HashSet<PathBuf>>,
    pub(crate) catalog_sync_ms: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for MemoryHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryHub")
            .field("axon_root", &self.axon_root)
            .field("embedding_enabled", &self.embedding_enabled)
            .finish_non_exhaustive()
    }
}

/// 兼容旧 `MemoryOrchestrator` 名称的别名（底层已是新 `MemoryHub`）。
pub type MemoryOrchestrator = MemoryHub;

impl MemoryHub {
    /// 为指定 Axon 根目录构造（供测试与显式上下文使用）。
    pub fn for_axon_root(
        axon_root: PathBuf,
        embedding_enabled: bool,
        dimension: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            axon_root,
            embedding_enabled,
            dimension,
            registry: Mutex::new(LibraryRegistry::default()),
            vectors: Arc::new(crate::embedding::MemoryVectorStore::default()),
            known_workspace_roots: RwLock::new(HashSet::new()),
            catalog_sync_ms: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// 从配置路径构造。
    pub fn from_config_path(config_path: &Path, config: &AxonConfig) -> Result<Arc<Self>, String> {
        let axon_root = resolve_memory_axon_root(config_path)
            .map_err(|_| "无法解析用户级 Axon 目录".to_owned())?;
        let dimension = if config.memory.embedding.enabled {
            config.memory.embedding.dimension
        } else {
            MEMORY_CONFIG_DEFAULT_EMBEDDING_DIMENSION
        };
        Ok(Self::for_axon_root(
            axon_root,
            config.memory.embedding.enabled,
            dimension,
        ))
    }

    /// 进程级共享 Hub 缓存（同一 axon_root 只扫描一次磁盘）。
    pub fn shared_for_config(config_path: &Path, config: &AxonConfig) -> Result<Arc<Self>, String> {
        type HubCache = HashMap<(PathBuf, bool), Arc<MemoryHub>>;
        static CACHE: OnceLock<Mutex<HubCache>> = OnceLock::new();
        let probe = Self::from_config_path(config_path, config)?;
        let key = (probe.axon_root.clone(), probe.embedding_enabled);
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = cache
            .lock()
            .map_err(|_| "memory hub cache poisoned".to_owned())?;
        if let Some(existing) = guard.get(&key) {
            return Ok(Arc::clone(existing));
        }
        guard.insert(key, Arc::clone(&probe));
        Ok(probe)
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
        let mut guard = self
            .registry
            .lock()
            .map_err(|_| AxonError::memory_persistence("library registry lock poisoned"))?;
        guard.get_or_open(root, is_personal)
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
            .lock()
            .map_err(|_| AxonError::memory_persistence("library registry lock poisoned"))?;
        for lib in guard.libs.values() {
            if lib.is_personal {
                continue;
            }
            if namespace_ref == AXON_HOME_MEMORY_NAMESPACE
                && lib.library_root
                    == self
                        .axon_root
                        .join(crate::scope::AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME)
            {
                return Ok(Some(Arc::clone(lib)));
            }
            let snap = lib.snapshot();
            if snap
                .cards_by_path
                .values()
                .any(|(c, _)| c.namespace_ref == namespace_ref)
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
                    .find_map(|(c, _)| c.workspace_root.clone())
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
        if self.embedding_enabled && outcome.embedding_status != crate::CardEmbeddingStatus::Ready {
            let hub = Arc::clone(self);
            let lib_ref = Arc::clone(&lib);
            let card_id = outcome.card.card_id;
            let uri = outcome.card.uri.clone();
            let text = format!(
                "{}\n{}\n{}",
                outcome.card.title, outcome.card.summary, outcome.card.trigger_cue
            );
            let config_path_hint = self.axon_root.join("config.toml");
            self.enqueue_embedding_task(move || {
                let loaded = axon_config::ConfigLoader::load_from_path(&config_path_hint).ok();
                if let Some(loaded) = loaded {
                    match embed_document_text(&loaded.config, &text, Duration::from_secs(12)) {
                        Ok(vec) => {
                            hub.vectors.put(&uri, vec);
                            lib_ref.update_embedding_status(
                                card_id,
                                crate::CardEmbeddingStatus::Ready,
                            );
                        }
                        Err(_) => {
                            lib_ref.update_embedding_status(
                                card_id,
                                crate::CardEmbeddingStatus::Failed,
                            );
                        }
                    }
                } else {
                    lib_ref.update_embedding_status(card_id, crate::CardEmbeddingStatus::Failed);
                }
            });
        }
        Ok(outcome)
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

    /// 按 card_id 在所有已加载库中查找。
    #[must_use]
    pub fn find_card_anywhere(
        &self,
        card_id: u64,
        now_ms: u64,
    ) -> Option<(Arc<LibraryRuntime>, MemoryCardRecord)> {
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

    /// 按 uri 在所有已加载库中查找。
    #[must_use]
    pub fn find_card_by_uri_anywhere(
        &self,
        uri: &str,
        now_ms: u64,
    ) -> Option<(Arc<LibraryRuntime>, MemoryCardRecord)> {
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

    /// 遗忘（移入 `.trash/`）。
    pub fn forget_card(&self, card_id: u64, now_ms: u64) -> AxonResult<()> {
        let (lib, _) = self
            .find_card_anywhere(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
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

    /// 原地修订卡片（保持同 card_id）。
    pub fn revise_card(
        &self,
        card_id: u64,
        draft: &CardWriteDraft,
        now_ms: u64,
    ) -> AxonResult<MemoryCardRecord> {
        let (lib, _) = self
            .find_card_anywhere(card_id, now_ms)
            .ok_or_else(|| AxonError::memory_persistence(format!("未找到记忆卡片: {card_id}")))?;
        lib.revise_card(card_id, draft, now_ms)?;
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
    let stripped = trimmed
        .strip_prefix("workspace:")
        .unwrap_or(trimmed)
        .trim_start_matches("workspace:");
    if stripped == "axon-home" || stripped.is_empty() {
        AXON_HOME_MEMORY_NAMESPACE.to_owned()
    } else {
        format!("workspace:{stripped}")
    }
}

/// 兼容旧导出：`init_memory_orchestrator`。
pub fn init_memory_orchestrator(
    config_path: &Path,
    config: &AxonConfig,
) -> Result<Arc<MemoryHub>, String> {
    MemoryHub::shared_for_config(config_path, config)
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
