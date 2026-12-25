//! 两层物理目录与稳定作用域解析（去 branch 哈希、worktree 归并、Axon Home 桶特判）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use axon_domain::{AxonError, AxonResult};
use axon_process::non_interactive_command;
use sha2::{Digest, Sha256};

/// Personal 库目录名（相对用户 Axon 根目录）。
pub const PERSONAL_LIBRARY_DIR_NAME: &str = "memory";
/// Workspace 库在 `<主工作区根>/.axon/` 下的目录名。
pub const WORKSPACE_LIBRARY_DIR_NAME: &str = "memory";
/// Axon 主目录桶（`~/.axon` 内沉淀的经验/知识/流程）目录名。
pub const AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME: &str = "workspace-memory";
/// Axon 主目录桶固定 namespace 引用。
pub const AXON_HOME_MEMORY_NAMESPACE: &str = "workspace:axon-home";
/// Global 兼容 namespace（Personal 桶统一别名）。
pub const MEMORY_GLOBAL_NAMESPACE_REF: &str = "memory-scope:local";
/// 卡片固定个人命名空间前缀。
pub const MEMORY_PERSONAL_NAMESPACE_PREFIX: &str = "personal";

/// 基于 owner principal 构造 Personal Memory namespace。
#[must_use]
pub fn personal_memory_namespace(user_ref: &str) -> String {
    format!("{MEMORY_PERSONAL_NAMESPACE_PREFIX}:{user_ref}")
}

/// 记忆写入作用域（保持与既有 runtime / HTTP 兼容的 3 字段结构）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryWriteScope {
    /// 命名空间引用（Personal 为 `personal:<owner>`，Workspace 为 `workspace:<hash16>` 或 `workspace:axon-home`）。
    pub namespace_ref: String,
    /// 仓库引用。
    pub repo_ref: Option<String>,
    /// user 引用（仅 Personal 非空）。
    pub user_ref: Option<String>,
}

/// 工作地点对应的物理库位置与作用域。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMemoryLocation {
    /// 卡片库根目录（内含 `cards/`、`palace/`（仅个人库）与 `.index/`）。
    pub library_root: PathBuf,
    /// 稳定 namespace 引用。
    pub namespace_ref: String,
    /// 主工作区根（Axon Home 桶为 None）。
    pub workspace_root: Option<PathBuf>,
    /// 是否为 Axon Home 桶。
    pub is_axon_home_bucket: bool,
}

fn workspace_location_cache()
-> &'static Mutex<std::collections::HashMap<String, WorkspaceMemoryLocation>> {
    static CACHE: OnceLock<Mutex<std::collections::HashMap<String, WorkspaceMemoryLocation>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn remember_workspace_location(loc: &WorkspaceMemoryLocation) {
    if let Ok(mut cache) = workspace_location_cache().lock() {
        cache.insert(loc.namespace_ref.clone(), loc.clone());
    }
}

/// 查询本进程已解析过的 namespace 对应工作区库位置。
#[must_use]
pub fn registered_workspace_location_for_namespace(
    namespace_ref: &str,
) -> Option<WorkspaceMemoryLocation> {
    workspace_location_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(namespace_ref).cloned())
}

/// 解析 Personal 库根目录：`<axon_root>/memory`。
#[must_use]
pub fn personal_library_root(axon_root: &Path) -> PathBuf {
    axon_root.join(PERSONAL_LIBRARY_DIR_NAME)
}

/// 构造 Personal scope。
#[must_use]
pub fn personal_memory_scope(user_ref: &str) -> MemoryWriteScope {
    if user_ref.trim().is_empty() {
        return MemoryWriteScope {
            namespace_ref: String::new(),
            repo_ref: None,
            user_ref: None,
        };
    }
    MemoryWriteScope {
        namespace_ref: personal_memory_namespace(user_ref),
        repo_ref: None,
        user_ref: Some(user_ref.trim().to_owned()),
    }
}

/// 解析工作地点对应的 Workspace 库（非 Personal 库）：
/// 1. 规范化路径；若在 `axon_root` 树内，返回 `axon_root/workspace-memory`（Axon 主目录桶）。
/// 2. 若在 git 仓库内，用 `git rev-parse --git-common-dir` 找到主 git 工作区根，返回 `<主根>/.axon/memory`。
/// 3. 非 git 目录则取 canonical 目录本身为工作区根，返回 `<目录>/.axon/memory`。
pub fn resolve_workspace_location(
    cwd: &Path,
    axon_root: &Path,
) -> AxonResult<WorkspaceMemoryLocation> {
    let canonical_cwd = canonical_dir(cwd)?;
    let canonical_axon_root = canonical_path_lossy(axon_root);
    let personal_root = canonical_path_lossy(&personal_library_root(&canonical_axon_root));
    let loc = if canonical_cwd.starts_with(&canonical_axon_root) {
        WorkspaceMemoryLocation {
            library_root: canonical_axon_root.join(AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME),
            namespace_ref: AXON_HOME_MEMORY_NAMESPACE.to_owned(),
            workspace_root: None,
            is_axon_home_bucket: true,
        }
    } else {
        let main_root =
            git_common_worktree_root(&canonical_cwd).unwrap_or_else(|| canonical_cwd.clone());
        let library_root = main_root.join(".axon").join(WORKSPACE_LIBRARY_DIR_NAME);
        if normalize_path_key(&library_root) == normalize_path_key(&personal_root) {
            WorkspaceMemoryLocation {
                library_root: canonical_axon_root.join(AXON_HOME_WORKSPACE_LIBRARY_DIR_NAME),
                namespace_ref: AXON_HOME_MEMORY_NAMESPACE.to_owned(),
                workspace_root: None,
                is_axon_home_bucket: true,
            }
        } else {
            let namespace_ref = workspace_namespace_for_root(&main_root);
            WorkspaceMemoryLocation {
                library_root,
                namespace_ref,
                workspace_root: Some(main_root),
                is_axon_home_bucket: false,
            }
        }
    };
    remember_workspace_location(&loc);
    Ok(loc)
}

/// 由主工作区根计算稳定 namespace（不含 branch，不含临时 worktree 路径）。
#[must_use]
pub fn workspace_namespace_for_root(root: &Path) -> String {
    let norm = normalize_path_key(root);
    let digest = Sha256::digest(norm.as_bytes());
    format!("workspace:{}", hex::encode(&digest[..8]))
}

/// 从指定工作区派生写入 scope（统一走稳定主工作区根解析）。
#[must_use]
pub fn memory_scope_refs(cwd: &Path) -> MemoryWriteScope {
    let axon_root = default_axon_root_for_cwd(cwd);
    memory_scope_refs_in_axon_root(cwd, &axon_root)
}

/// 显式指定 axon_root 派生 workspace scope（供配置隔离与测试使用）。
#[must_use]
pub fn memory_scope_refs_in_axon_root(cwd: &Path, axon_root: &Path) -> MemoryWriteScope {
    match resolve_workspace_location(cwd, axon_root) {
        Ok(location) => MemoryWriteScope {
            namespace_ref: location.namespace_ref,
            repo_ref: None,
            user_ref: None,
        },
        Err(_) => {
            let fallback = canonical_path_lossy(cwd);
            MemoryWriteScope {
                namespace_ref: format!(
                    "workspace:{}",
                    &sha256_hex_str(&fallback.to_string_lossy())[..16]
                ),
                repo_ref: None,
                user_ref: None,
            }
        }
    }
}

/// 使用调用方指定的 namespace 覆盖（保持与旧调用兼容）。
#[must_use]
pub fn memory_scope_refs_with_namespace(cwd: &Path, namespace_ref: &str) -> MemoryWriteScope {
    let mut scope = memory_scope_refs(cwd);
    if !namespace_ref.trim().is_empty() {
        scope.namespace_ref = normalize_namespace_ref(namespace_ref);
    }
    scope
}

/// 规范化外部传入的 namespace：保留 `personal:<owner>` 与全局兼容别名，workspace 前缀幂等归一。
#[must_use]
pub fn normalize_namespace_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("personal:") || trimmed == MEMORY_GLOBAL_NAMESPACE_REF {
        return trimmed.to_owned();
    }
    let stripped = trimmed
        .strip_prefix("workspace:")
        .unwrap_or(trimmed)
        .trim_start_matches("workspace:");
    if stripped.is_empty() {
        "workspace:local".to_owned()
    } else if stripped == "axon-home" {
        AXON_HOME_MEMORY_NAMESPACE.to_owned()
    } else {
        format!("workspace:{stripped}")
    }
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    if let Some(text) = path.to_str() {
        if let Some(stripped) = text
            .strip_prefix(r"\\?\UNC\")
            .or_else(|| text.strip_prefix("//?/UNC/"))
        {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = text
            .strip_prefix(r"\\?\")
            .or_else(|| text.strip_prefix("//?/"))
        {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

fn canonical_dir(path: &Path) -> AxonResult<PathBuf> {
    let cleaned = strip_verbatim_prefix(path);
    cleaned
        .canonicalize()
        .map(canonical_path_clean)
        .map_err(|error| {
            AxonError::invalid_input(format!("工作目录不可访问 {}: {error}", path.display()))
        })
}

fn canonical_path_lossy(path: &Path) -> PathBuf {
    let cleaned = strip_verbatim_prefix(path);
    cleaned
        .canonicalize()
        .map(canonical_path_clean)
        .unwrap_or(cleaned)
}

fn canonical_path_clean(path: PathBuf) -> PathBuf {
    strip_verbatim_prefix(&path)
}

pub(crate) fn normalize_path_key(path: &Path) -> String {
    let text = canonical_path_clean(canonical_path_lossy(path))
        .to_string_lossy()
        .replace('\\', "/");
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

type GitCommonCacheKey = (PathBuf, u128, u64);
type GitCommonCache =
    std::sync::RwLock<std::collections::HashMap<GitCommonCacheKey, Option<PathBuf>>>;

fn git_common_cache() -> &'static GitCommonCache {
    static CACHE: OnceLock<GitCommonCache> = OnceLock::new();
    CACHE.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()))
}

fn find_git_marker(cwd: &Path) -> Option<(PathBuf, bool)> {
    let mut current = Some(cwd);
    while let Some(dir) = current {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some((dir.to_path_buf(), true));
        }
        if dot_git.is_file() {
            return Some((dir.to_path_buf(), false));
        }
        current = dir.parent();
    }
    None
}

fn git_common_worktree_root(cwd: &Path) -> Option<PathBuf> {
    let (repo_dir, is_dir) = find_git_marker(cwd)?;
    if is_dir {
        return Some(canonical_path_clean(repo_dir));
    }
    let dot_git = repo_dir.join(".git");
    let meta = std::fs::metadata(&dot_git).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let key = (dot_git, mtime_ns, meta.len());
    if let Ok(cache) = git_common_cache().read()
        && let Some(hit) = cache.get(&key)
    {
        return hit.clone();
    }
    let resolved = git_common_worktree_root_via_git(&repo_dir);
    if let Ok(mut cache) = git_common_cache().write() {
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(key, resolved.clone());
    }
    resolved
}

fn git_common_worktree_root_via_git(cwd: &Path) -> Option<PathBuf> {
    let output = non_interactive_command("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        // 兼容较老 git 不支持 --path-format：退回相对路径拼接。
        let fallback = non_interactive_command("git")
            .args(["rev-parse", "--git-common-dir"])
            .current_dir(cwd)
            .output()
            .ok()?;
        if !fallback.status.success() {
            return None;
        }
        let raw = String::from_utf8(fallback.stdout).ok()?.trim().to_owned();
        let git_common = if Path::new(&raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            cwd.join(raw)
        };
        return git_common
            .parent()
            .map(|p| canonical_path_clean(p.to_path_buf()));
    }
    let raw = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    if raw.is_empty() {
        return None;
    }
    let git_common = PathBuf::from(raw);
    git_common
        .parent()
        .map(canonical_path_lossy)
        .or(Some(cwd.to_path_buf()))
}

fn default_axon_root_for_cwd(_cwd: &Path) -> PathBuf {
    axon_config::user_home_dir()
        .map(|home| home.join(".axon"))
        .unwrap_or_else(|_| PathBuf::from(".axon"))
}

fn sha256_hex_str(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_scope_uses_owner_prefix() {
        assert_eq!(
            personal_memory_scope("owner-1").namespace_ref,
            "personal:owner-1"
        );
        assert!(personal_memory_scope(" ").user_ref.is_none());
    }

    #[test]
    fn workspace_namespace_ignores_branch_and_subdirectory() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("sub/dir")).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        run_git(&repo, &["config", "user.email", "a@b.c"]);
        run_git(&repo, &["config", "user.name", "A"]);
        std::fs::write(repo.join("a.txt"), "hi").unwrap();
        run_git(&repo, &["add", "a.txt"]);
        run_git(&repo, &["commit", "-qm", "init"]);

        let s1 = memory_scope_refs(&repo);
        let s2 = memory_scope_refs(&repo.join("sub/dir"));
        run_git(&repo, &["checkout", "-q", "-b", "feature-x"]);
        let s3 = memory_scope_refs(&repo);
        assert_eq!(s1.namespace_ref, s2.namespace_ref);
        assert_eq!(s1.namespace_ref, s3.namespace_ref);
        assert!(s1.namespace_ref.starts_with("workspace:"));
    }

    #[test]
    fn axon_home_tree_maps_to_workspace_memory_bucket() {
        let dir = tempfile::tempdir().unwrap();
        let axon_root = dir.path().join(".axon");
        let cwd = axon_root.join("skills").join("demo");
        std::fs::create_dir_all(&cwd).unwrap();
        let loc = resolve_workspace_location(&cwd, &axon_root).unwrap();
        assert!(loc.is_axon_home_bucket);
        assert_eq!(loc.namespace_ref, AXON_HOME_MEMORY_NAMESPACE);
        assert!(loc.library_root.ends_with("workspace-memory"));
    }

    #[test]
    fn user_home_dir_does_not_collide_with_personal_library() {
        let dir = tempfile::tempdir().unwrap();
        let home_dir = dir.path();
        let axon_root = home_dir.join(".axon");
        std::fs::create_dir_all(&axon_root).unwrap();
        let loc = resolve_workspace_location(home_dir, &axon_root).unwrap();
        assert!(loc.is_axon_home_bucket);
        assert_eq!(loc.namespace_ref, AXON_HOME_MEMORY_NAMESPACE);
        assert!(loc.library_root.ends_with("workspace-memory"));
        assert_ne!(
            normalize_path_key(&loc.library_root),
            normalize_path_key(&personal_library_root(&axon_root))
        );
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let status = non_interactive_command("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }
}
