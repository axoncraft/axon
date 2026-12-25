//! 记忆管理 Gateway 的作用域解析（统一使用新 v2 namespace 规则）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axon_agent_runtime::{MemoryToolScope, memory_scope_refs_with_namespace};
use axon_domain::MemoryKind;
use axon_session::WorkspaceStore;

/// 记忆管理作用域错误：区分客户端提交错误与服务端内部失败。
pub(crate) enum MemoryScopeError {
    /// 客户端提交不合法。
    BadRequest(String),
    /// 服务端内部失败。
    Internal(String),
}

/// Personal 类型判定。
#[must_use]
pub(crate) const fn is_personal_kind(kind: MemoryKind) -> bool {
    matches!(kind, MemoryKind::Profile | MemoryKind::Preference)
}

/// 解析当前登录 owner ID 字符串（不触发 owner.json 写入之外的全局状态）。
pub(crate) fn owner_id_for_root(axon_root: &Path) -> Result<String, MemoryScopeError> {
    crate::runtime_principal_context::load_or_provision_owner_id(axon_root)
        .map(|id| id.as_str().to_owned())
        .map_err(MemoryScopeError::Internal)
}

/// 解析 Personal scope。
pub(crate) fn personal_scope(axon_root: &Path) -> Result<MemoryToolScope, MemoryScopeError> {
    let owner = crate::runtime_principal_context::load_or_provision_owner_id(axon_root)
        .map_err(MemoryScopeError::Internal)?;
    Ok(MemoryToolScope::Personal { owner_id: owner })
}

/// 解析工作目录对应的 Workspace scope（`axon_root` 用于识别 Axon Home 桶）。
pub(crate) fn workspace_scope_for_root(
    axon_root: &Path,
    workspace_path: &str,
) -> Result<MemoryToolScope, MemoryScopeError> {
    let trimmed = workspace_path.trim();
    if trimmed.is_empty() {
        return Err(MemoryScopeError::BadRequest(
            "仓库记忆必须提供文件夹目录".to_owned(),
        ));
    }
    let cwd = PathBuf::from(trimmed);
    if !cwd.is_absolute() {
        return Err(MemoryScopeError::BadRequest(
            "文件夹目录必须是绝对路径".to_owned(),
        ));
    }
    if !cwd.is_dir() {
        return Err(MemoryScopeError::BadRequest(format!(
            "文件夹目录不可访问：{}",
            cwd.display()
        )));
    }
    let ws = axon_memory::memory_scope_refs_in_axon_root(&cwd, axon_root);
    Ok(MemoryToolScope::Workspace {
        scope: memory_scope_refs_with_namespace(&cwd, &ws.namespace_ref),
    })
}

/// 由类型与可选文件夹目录派生写入 scope。
pub(crate) fn scope_for_request(
    axon_root: &Path,
    _config_path: &Path,
    kind: MemoryKind,
    workspace_path: Option<&str>,
) -> Result<MemoryToolScope, MemoryScopeError> {
    if is_personal_kind(kind) {
        if workspace_path.is_some_and(|value| !value.trim().is_empty()) {
            return Err(MemoryScopeError::BadRequest(
                "profile 与 preference 属于 Personal 记忆，不能提供文件夹目录".to_owned(),
            ));
        }
        return personal_scope(axon_root);
    }
    workspace_scope_for_root(axon_root, workspace_path.unwrap_or_default())
}

/// 已注册 Workspace 的显示名索引：新 namespace -> 可读标签，并补充主目录桶。
pub(crate) fn workspace_labels(axon_root: &Path) -> BTreeMap<String, String> {
    let mut labels = crate::workbench_http_adapter::runtime_store(axon_root)
        .list_workspaces()
        .map(|store| {
            store
                .into_iter()
                .map(|workspace| {
                    let root = PathBuf::from(&workspace.workspace_root);
                    let ws_ns = axon_memory::resolve_workspace_location(&root, axon_root)
                        .map(|loc| loc.namespace_ref)
                        .unwrap_or_else(|_| workspace.memory_namespace.clone());
                    (
                        ws_ns,
                        format!("{}（{}）", workspace.display_name, workspace.workspace_root),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    labels.insert(
        axon_memory::AXON_HOME_MEMORY_NAMESPACE.to_owned(),
        format!("Axon 主目录（{}）", axon_root.display()),
    );
    labels
}
