use std::path::PathBuf;

use axon_domain::MemoryKind;
use axon_memory::MemoryHybridScope;
use clap::Args;
use serde_json::json;

use crate::{CliRunResult, OutputFormat, management_commands::cli_error};

use super::render::render_value;
use super::{MemoryCliContext, now_ms};

/// `axon memory write` 参数（落盘 `.md` 卡片，立即可搜）。
#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct MemoryWriteCommand {
    /// 记忆类型：profile / preference / experience / knowledge / procedure。
    #[arg(long)]
    pub kind: String,
    /// 一句话结论摘要。
    #[arg(long)]
    pub summary: String,
    /// 支撑证据原文（必填，落盘到 `## 证据` 段）。
    #[arg(long)]
    pub evidence: String,
    /// 可选短标题。
    #[arg(long)]
    pub title: Option<String>,
    /// 可选触发场景线索。
    #[arg(long)]
    pub trigger_cue: Option<String>,
    /// 可选反模式/禁用做法（执行本卡结论时应避免的误区，≤120 字）。
    #[arg(long)]
    pub anti_pattern: Option<String>,
    /// 标签（逗号分隔）。
    #[arg(long)]
    pub tags: Option<String>,
    /// 可选补充正文。
    #[arg(long)]
    pub body: Option<String>,
    /// 作用域命名空间（Personal 传 `personal:<owner>`，Workspace 传 `workspace:<hash>`，缺省按类型与 `--workspace-path` 推导）。
    #[arg(long)]
    pub namespace: Option<String>,
    /// 工作区路径（写工作区经验/知识/流程卡时指定归属仓库目录）。
    #[arg(long)]
    pub workspace_path: Option<PathBuf>,
    /// 要替代的旧卡 ID（逗号分隔，旧卡立即退出召回）。
    #[arg(long)]
    pub supersedes: Option<String>,
    /// 设为 Palace 强锚点卡片。
    #[arg(long)]
    pub palace_anchor: bool,
    /// 依赖卡片 URI 列表（逗号分隔）。
    #[arg(long)]
    pub depends_on: Option<String>,
    /// 因果来源卡片 URI 列表（逗号分隔）。
    #[arg(long)]
    pub caused_by: Option<String>,
    /// 派生来源卡片 URI 列表（逗号分隔）。
    #[arg(long)]
    pub derived_from: Option<String>,
    /// 附带本地多模态媒体文件（复制进 `media/YYYY-MM/` 并写入正文引用）。
    #[arg(long)]
    pub media: Option<PathBuf>,
    /// 记忆宫殿巡检路线锚点列表（逗号分隔，如 `route:code-review#step2`）。
    #[arg(long)]
    pub palace_loci: Option<String>,
}

pub(super) fn run_memory_write(
    format: OutputFormat,
    context: &MemoryCliContext,
    command: &MemoryWriteCommand,
) -> CliRunResult {
    let Some(kind) = MemoryKind::from_code(command.kind.trim()) else {
        return cli_error("kind 必须是 profile/preference/experience/knowledge/procedure 之一");
    };
    if command.summary.trim().is_empty() || command.evidence.trim().is_empty() {
        return cli_error("summary 与 evidence 均不能为空");
    }
    if axon_memory::contains_secret_material(&command.summary)
        || axon_memory::contains_secret_material(&command.evidence)
        || command
            .body
            .as_deref()
            .is_some_and(axon_memory::contains_secret_material)
    {
        return cli_error("检测到疑似明文密钥或私钥，已拒绝落盘到长期记忆卡片");
    }
    let is_personal = axon_memory::is_personal_kind(kind);
    let owner = crate::memory_http_scope::owner_id_for_root(&context.orchestrator.axon_root)
        .unwrap_or_else(|_| "local".to_owned());
    let workspace_ns = command
        .workspace_path
        .as_deref()
        .and_then(|p| {
            axon_memory::resolve_workspace_location(p, &context.orchestrator.axon_root).ok()
        })
        .map(|loc| loc.namespace_ref)
        .unwrap_or_else(|| axon_memory::AXON_HOME_MEMORY_NAMESPACE.to_owned());
    let (namespace_ref, user_ref) = match command
        .namespace
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) if raw.starts_with("personal:") => {
            let owner_part = raw.strip_prefix("personal:").unwrap_or(owner.as_str());
            (
                axon_memory::personal_memory_namespace(owner_part),
                Some(owner_part.to_owned()),
            )
        }
        Some(raw) if is_personal => (
            axon_memory::personal_memory_namespace(raw),
            Some(raw.to_owned()),
        ),
        Some(raw) => (axon_memory::normalize_namespace_ref(raw), None),
        None if is_personal => (
            axon_memory::personal_memory_namespace(&owner),
            Some(owner.clone()),
        ),
        None => (workspace_ns, None),
    };
    let mut tags = command
        .tags
        .as_deref()
        .map(|s| {
            s.split([',', '，', ' '])
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let supersedes_ids = command
        .supersedes
        .as_deref()
        .map(|s| {
            s.split(',')
                .filter_map(|part| part.trim().parse::<u64>().ok())
                .filter(|id| *id > 0)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let allow_anti_pattern_override = !supersedes_ids.is_empty();
    let parse_csv = |opt: &Option<String>| -> Vec<String> {
        opt.as_deref()
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let depends_on = parse_csv(&command.depends_on);
    let caused_by = parse_csv(&command.caused_by);
    let derived_from = parse_csv(&command.derived_from);
    let palace_loci = parse_csv(&command.palace_loci);
    let now = now_ms();
    let mut body = command.body.clone();
    let mut media_rel: Option<String> = None;
    let mut modality: Option<String> = None;
    if let Some(media_src) = command.media.as_deref() {
        let target_lib = if is_personal {
            context.orchestrator.personal_library()
        } else {
            let ws_path = command
                .workspace_path
                .as_deref()
                .unwrap_or(&context.orchestrator.axon_root);
            context
                .orchestrator
                .workspace_library_for_cwd(ws_path)
                .map(|(lib, _)| lib)
        };
        let lib = match target_lib {
            Ok(lib) => lib,
            Err(error) => return cli_error(format!("解析媒体目标库失败: {error}")),
        };
        let ext = media_src
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("bin");
        let catalog_note = std::fs::read(media_src).ok().map(|bytes| {
            let info = axon_memory::storage::media_store::catalog_media_bytes(&bytes, ext);
            modality = Some(info.modality.to_owned());
            for kw in info.keywords {
                if !tags.iter().any(|t| t == &kw) {
                    tags.push(kw);
                }
            }
            info.summary_line
        });
        match axon_memory::storage::media_store::ingest_media_file(
            &lib.library_root,
            media_src,
            now,
        ) {
            Ok(rel) => {
                let md_ref = match catalog_note {
                    Some(note) => format!("<!-- media-catalog: {note} -->\n![media](../../{rel})"),
                    None => format!("![media](../../{rel})"),
                };
                body = Some(match body {
                    Some(existing) if !existing.trim().is_empty() => {
                        format!("{existing}\n\n{md_ref}")
                    }
                    _ => md_ref,
                });
                media_rel = Some(rel);
            }
            Err(error) => return cli_error(format!("写入媒体文件失败: {error}")),
        }
    }
    let draft = axon_memory::CardWriteDraft {
        kind,
        summary: command.summary.trim().to_owned(),
        evidence: command.evidence.trim().to_owned(),
        title: command.title.clone(),
        trigger_cue: command.trigger_cue.clone(),
        anti_pattern: command.anti_pattern.clone(),
        tags,
        body,
        supersedes_ids,
        confidence_bp: 8_500,
        importance_bp: 8_000,
        source_session: None,
        palace_anchor: command.palace_anchor,
        palace_loci,
        modality,
        depends_on,
        derived_from,
        caused_by,
    };
    let cwd = command.workspace_path.as_deref();
    let scope = MemoryHybridScope {
        user_ref,
        namespace_ref,
    };
    if !allow_anti_pattern_override {
        match context.orchestrator.find_anti_pattern_conflict(
            kind,
            &scope,
            command.title.as_deref().unwrap_or(""),
            command.summary.trim(),
            cwd,
            cwd,
        ) {
            Ok(Some(conflict)) => {
                return cli_error(format!(
                    "命中已有反模式约束（antiPatternBp={}，memoryId={}，uri={}，anti_pattern：{}）：请避免重复记录该反模式；若确需改判，请使用 --supersedes 或原地修订。",
                    conflict.similarity_bp,
                    conflict.card_id,
                    conflict.uri,
                    conflict.anti_pattern.chars().take(80).collect::<String>()
                ));
            }
            Ok(None) => {}
            Err(error) => return cli_error(error.to_string()),
        }
        match context.orchestrator.find_polarity_contradiction(
            kind,
            &scope,
            command.title.as_deref().unwrap_or(""),
            command.summary.trim(),
            None,
            cwd,
            cwd,
        ) {
            Ok(Some(conflict)) => {
                return cli_error(format!(
                    "检测到极性逻辑矛盾（topicBp={}，memoryId={}，uri={}，既有规则：{}）：请用 --supersedes 替代旧卡或原地修订。",
                    conflict.topic_bp,
                    conflict.card_id,
                    conflict.uri,
                    conflict.summary.chars().take(80).collect::<String>()
                ));
            }
            Ok(None) => {}
            Err(error) => return cli_error(error.to_string()),
        }
    }
    match context
        .orchestrator
        .write_card_for_scope(kind, &scope, draft, now_ms(), cwd, cwd)
    {
        Ok(outcome) => {
            let auto_links_added = if !outcome.merged_existing {
                context
                    .orchestrator
                    .auto_link_card_by_id(outcome.card.card_id, &[], now)
                    .unwrap_or(0)
            } else {
                0
            };
            render_value(
                format,
                &json!({
                        "status": "memory_written",
                        "memoryId": outcome.card.card_id.to_string(),
                        "uri": outcome.card.uri,
                        "cardPath": outcome.card.relative_path,
                        "autoLinksAdded": auto_links_added,
                    "libraryRoot": outcome.card.library_root,
                    "mergedExisting": outcome.merged_existing,
                    "antiPattern": outcome.card.anti_pattern,
                    "supersededIds": outcome.superseded_ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
                    "embeddingStatus": outcome.embedding_status.as_str(),
                    "mediaPath": media_rel,
                    "modality": outcome.card.modality,
                }),
            )
        }
        Err(error) => cli_error(error.to_string()),
    }
}
