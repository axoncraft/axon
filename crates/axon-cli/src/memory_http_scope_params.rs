//! 记忆 HTTP 路由的作用域与查询参数解析、统一错误类型。

use axon_domain::MemoryId;
use axon_memory::{MemoryArchiveStatus, MemoryTimelineCursor};

use super::memory_http_adapter_row::WriteBodyError;
use super::{MemoryHttpAdapter, MemoryScopeError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ScopeChoice {
    All,
    Personal,
    Workspace,
    Namespace(String),
}

impl ScopeChoice {
    pub(super) fn visibility<'a>(&'a self, owner: &'a str) -> axon_memory::MemoryVisibility<'a> {
        match self {
            Self::All | Self::Namespace(_) => axon_memory::MemoryVisibility::OwnerScoped(owner),
            Self::Personal => axon_memory::MemoryVisibility::Personal(owner),
            Self::Workspace => axon_memory::MemoryVisibility::Workspace,
        }
    }

    pub(super) fn namespace_ref(&self) -> Option<&str> {
        match self {
            Self::Namespace(namespace) => Some(namespace),
            _ => None,
        }
    }

    pub(super) fn search_scopes(
        &self,
        adapter: &MemoryHttpAdapter,
        owner: &str,
    ) -> Vec<axon_memory::MemoryHybridScope> {
        match self {
            Self::Personal => vec![axon_memory::MemoryHybridScope {
                user_ref: Some(owner.to_owned()),
                namespace_ref: format!("personal:{owner}"),
            }],
            Self::Workspace => adapter
                .hub()
                .map(|hub| {
                    hub.workspace_namespaces()
                        .into_iter()
                        .map(|namespace_ref| axon_memory::MemoryHybridScope {
                            user_ref: None,
                            namespace_ref,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Self::Namespace(ns) => vec![axon_memory::MemoryHybridScope {
                user_ref: None,
                namespace_ref: ns.clone(),
            }],
            Self::All => {
                let mut scopes = vec![axon_memory::MemoryHybridScope {
                    user_ref: Some(owner.to_owned()),
                    namespace_ref: format!("personal:{owner}"),
                }];
                if let Ok(hub) = adapter.hub() {
                    for namespace_ref in hub.workspace_namespaces() {
                        scopes.push(axon_memory::MemoryHybridScope {
                            user_ref: None,
                            namespace_ref,
                        });
                    }
                }
                scopes
            }
        }
    }

    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::All | Self::Namespace(_) => "all",
            Self::Personal => "personal",
            Self::Workspace => "workspace",
        }
    }
}

pub(super) fn parse_scope_choice(query: Option<&str>) -> Result<ScopeChoice, MemoryHttpError> {
    let raw = query_value(query, "scope").unwrap_or_else(|| "all".to_owned());
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "all" || trimmed.is_empty() {
        return Ok(ScopeChoice::All);
    }
    if lower == "personal" {
        return Ok(ScopeChoice::Personal);
    }
    if lower == "workspace" {
        return Ok(ScopeChoice::Workspace);
    }
    if lower.starts_with("workspace:") {
        return Ok(ScopeChoice::Namespace(
            axon_memory::normalize_namespace_ref(&trimmed[10..]),
        ));
    }
    Err(MemoryHttpError::bad_request(
        "scope 必须是 all、personal、workspace 或 workspace:<namespace>",
    ))
}

pub(super) fn now_ms() -> u64 {
    axon_time::unix_now_ms()
}

pub(super) fn parse_memory_id(value: &str) -> Result<MemoryId, MemoryHttpError> {
    value
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .map(MemoryId)
        .ok_or_else(|| MemoryHttpError::bad_request("memoryId 无效"))
}

pub(super) fn parse_status(query: Option<&str>) -> Result<MemoryArchiveStatus, MemoryHttpError> {
    match query_value(query, "status") {
        None => Ok(MemoryArchiveStatus::Active),
        Some(value) => MemoryArchiveStatus::from_code(&value)
            .ok_or_else(|| MemoryHttpError::bad_request("status 必须是 active、archived 或 all")),
    }
}

pub(super) fn parse_cursor(
    query: Option<&str>,
) -> Result<Option<MemoryTimelineCursor>, MemoryHttpError> {
    let updated = query_value(query, "cursorUpdatedAtMs");
    let id = query_value(query, "cursorMemoryId");
    match (updated, id) {
        (None, None) => Ok(None),
        (Some(updated), Some(id)) => Ok(Some(MemoryTimelineCursor {
            updated_at_ms: updated
                .parse()
                .map_err(|_| MemoryHttpError::bad_request("cursorUpdatedAtMs 无效"))?,
            memory_id: id
                .parse()
                .map_err(|_| MemoryHttpError::bad_request("cursorMemoryId 无效"))?,
        })),
        _ => Err(MemoryHttpError::bad_request(
            "分页游标必须同时提供更新时间和 memoryId",
        )),
    }
}

pub(super) fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    url::form_urlencoded::parse(query?.as_bytes())
        .find_map(|(name, value)| (name == key).then(|| value.into_owned()))
}

pub(crate) struct MemoryHttpError {
    pub(super) status: u16,
    pub(super) message: String,
}

impl MemoryHttpError {
    pub(super) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }
    pub(super) fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: 404,
            message: message.into(),
        }
    }
    pub(super) fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            message: message.into(),
        }
    }
    pub(super) fn from_scope(error: MemoryScopeError) -> Self {
        match error {
            MemoryScopeError::BadRequest(message) => Self::bad_request(message),
            MemoryScopeError::Internal(message) => Self::internal(message),
        }
    }
    pub(super) fn from_parse(error: WriteBodyError) -> Self {
        Self::bad_request(error.0)
    }
}
