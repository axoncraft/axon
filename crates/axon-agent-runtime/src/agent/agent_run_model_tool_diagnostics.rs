//! apply_patch 执行后的 LSP diagnostics 投影。

use std::collections::BTreeMap;

pub(crate) fn apply_patch_diagnostics_summary(lsp: &serde_json::Value) -> serde_json::Value {
    let diagnostics = lsp
        .get("documents")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|document| {
            let path = document
                .get("workspacePath")
                .or_else(|| document.get("filePath"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            document
                .get("diagnostics")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .map(move |diagnostic| {
                    serde_json::json!({
                        "path": path,
                        "severity": diagnostic.get("severity").cloned().unwrap_or(serde_json::Value::Null),
                        "source": diagnostic.get("source").cloned().unwrap_or(serde_json::Value::Null),
                        "code": diagnostic.get("code").cloned().unwrap_or(serde_json::Value::Null),
                        "message": diagnostic.get("message").cloned().unwrap_or(serde_json::Value::Null),
                        "range": diagnostic.get("range").cloned().unwrap_or(serde_json::Value::Null),
                    })
                })
        })
        .collect::<Vec<_>>();
    serde_json::json!(diagnostics)
}

pub(crate) fn apply_patch_diagnostics_clusters(
    diagnostics_summary: &serde_json::Value,
) -> serde_json::Value {
    let mut clusters = BTreeMap::<String, DiagnosticCluster>::new();
    let mut total = 0usize;
    for diagnostic in diagnostics_summary.as_array().into_iter().flatten() {
        total = total.saturating_add(1);
        let cluster_key = diagnostic_cluster_key(diagnostic);
        clusters
            .entry(cluster_key)
            .and_modify(|cluster| cluster.count = cluster.count.saturating_add(1))
            .or_insert_with(|| DiagnosticCluster::from_diagnostic(diagnostic));
    }
    let mut clusters = clusters.into_values().collect::<Vec<_>>();
    clusters.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.source.cmp(&right.source))
            .then(left.code.cmp(&right.code))
    });
    let original_cluster_count = clusters.len();
    let output = clusters
        .into_iter()
        .map(|cluster| {
            serde_json::json!({
                "path": cluster.path,
                "source": cluster.source,
                "code": cluster.code,
                "severity": cluster.severity,
                "count": cluster.count,
                "representative": cluster.representative,
                "fixHint": cluster.fix_hint,
                "truncation": {
                    "originalCount": total,
                    "retainedClusters": original_cluster_count,
                    "truncatedClusters": 0,
                }
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!(output)
}

const POST_APPLY_DIAGNOSTICS_MAX_ERRORS: usize = 5;

/// 严重度为 error（或未标注严重度）的诊断簇。
fn is_error_cluster(diagnostic: &serde_json::Value) -> bool {
    diagnostic
        .get("severity")
        .and_then(serde_json::Value::as_i64)
        .is_none_or(|severity| severity == 1)
}

/// 编辑落盘后供模型修复的 error 诊断：只保留前 `POST_APPLY_DIAGNOSTICS_MAX_ERRORS` 个簇。
pub(crate) fn post_apply_diagnostics_errors(
    diagnostics_clusters: &serde_json::Value,
) -> serde_json::Value {
    let errors = diagnostics_clusters
        .as_array()
        .into_iter()
        .flatten()
        .filter(|diagnostic| is_error_cluster(diagnostic))
        .take(POST_APPLY_DIAGNOSTICS_MAX_ERRORS)
        .cloned()
        .collect::<Vec<_>>();
    serde_json::json!(errors)
}

/// 截断概览：让模型知道前 5 个 error 簇之外还剩多少，而不必携带全部诊断。
pub(crate) fn post_apply_diagnostics_overview(
    diagnostics_clusters: &serde_json::Value,
) -> serde_json::Value {
    let clusters = diagnostics_clusters
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let error_clusters = clusters
        .iter()
        .filter(|diagnostic| is_error_cluster(diagnostic))
        .collect::<Vec<_>>();
    let error_diagnostics = error_clusters
        .iter()
        .filter_map(|cluster| cluster.get("count").and_then(serde_json::Value::as_u64))
        .sum::<u64>();
    let shown = error_clusters.len().min(POST_APPLY_DIAGNOSTICS_MAX_ERRORS);
    serde_json::json!({
        "errorClusters": error_clusters.len(),
        "errorDiagnostics": error_diagnostics,
        "shownErrorClusters": shown,
        "truncatedErrorClusters": error_clusters.len() - shown,
        "otherSeverityClusters": clusters.len() - error_clusters.len(),
    })
}

fn diagnostic_cluster_key(diagnostic: &serde_json::Value) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        json_string(diagnostic, "path"),
        json_string(diagnostic, "source"),
        json_string(diagnostic, "code")
    )
}

fn json_string(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiagnosticCluster {
    path: String,
    source: String,
    code: String,
    severity: serde_json::Value,
    count: usize,
    representative: serde_json::Value,
    fix_hint: String,
}

impl DiagnosticCluster {
    fn from_diagnostic(diagnostic: &serde_json::Value) -> Self {
        let source = json_string(diagnostic, "source");
        let code = json_string(diagnostic, "code");
        Self {
            path: json_string(diagnostic, "path"),
            source: source.clone(),
            code: code.clone(),
            severity: diagnostic
                .get("severity")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            count: 1,
            representative: diagnostic.clone(),
            fix_hint: diagnostic_fix_hint(&source, &code),
        }
    }
}

fn diagnostic_fix_hint(source: &str, code: &str) -> String {
    match (source, code) {
        ("rust-analyzer", "E0425") => {
            "检查名称是否拼写正确，或补充对应作用域内的定义/import。".to_owned()
        }
        ("rust-analyzer", _) => {
            "优先按 rust-analyzer 诊断位置修复类型、名称或借用关系。".to_owned()
        }
        ("typescript" | "tsserver", _) => {
            "优先检查 TypeScript 类型、导入路径和声明是否与调用点一致。".to_owned()
        }
        ("pyright", _) => "优先检查 Python 类型标注、导入和可选值处理。".to_owned(),
        _ => "优先修复代表项所在文件，再复查同类 diagnostics 是否一起收敛。".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::apply_patch_diagnostics_clusters;
    use serde_json::json;

    #[test]
    fn diagnostics_clusters_preserve_more_than_five_groups() {
        let diagnostics = json!(
            (0..7)
                .map(|index| {
                    json!({
                        "path": format!("src/file_{index}.rs"),
                        "source": "rust-analyzer",
                        "code": format!("E{index:04}"),
                        "severity": 1,
                        "message": format!("diagnostic {index}"),
                        "range": null
                    })
                })
                .collect::<Vec<_>>()
        );

        let clusters = apply_patch_diagnostics_clusters(&diagnostics);
        let clusters = clusters.as_array().expect("diagnostics clusters");

        assert_eq!(clusters.len(), 7);
        assert_eq!(clusters[0]["truncation"]["retainedClusters"], 7);
        assert_eq!(clusters[0]["truncation"]["truncatedClusters"], 0);
    }

    #[test]
    fn post_apply_diagnostics_errors_caps_at_five_clusters() {
        let input = json!([
            { "severity": 2, "message": "warning ignored" },
            { "severity": 1, "message": "err-1" },
            { "severity": 1, "message": "err-2" },
            { "severity": 1, "message": "err-3" },
            { "severity": 1, "message": "err-4" },
            { "severity": 1, "message": "err-5" },
            { "severity": 1, "message": "err-6" },
            { "severity": 1, "message": "err-7" }
        ]);
        let errors = super::post_apply_diagnostics_errors(&input);
        let items = errors.as_array().expect("errors array");
        assert_eq!(items.len(), 5);
        assert_eq!(items[0]["message"], "err-1");
        assert_eq!(items[4]["message"], "err-5");
    }

    #[test]
    fn post_apply_diagnostics_overview_reports_truncated_error_clusters() {
        let input = json!([
            { "severity": 2, "count": 9 },
            { "severity": 1, "count": 2 },
            { "severity": 1, "count": 1 },
            { "severity": 1, "count": 1 },
            { "severity": 1, "count": 4 },
            { "severity": 1, "count": 1 },
            { "severity": 1, "count": 3 },
            { "severity": 1, "count": 1 }
        ]);

        let overview = super::post_apply_diagnostics_overview(&input);

        assert_eq!(overview["errorClusters"], 7);
        assert_eq!(overview["errorDiagnostics"], 13);
        assert_eq!(overview["shownErrorClusters"], 5);
        assert_eq!(overview["truncatedErrorClusters"], 2);
        assert_eq!(overview["otherSeverityClusters"], 1);
    }

    #[test]
    fn post_apply_diagnostics_overview_is_zeroed_without_diagnostics() {
        let overview = super::post_apply_diagnostics_overview(&json!([]));

        assert_eq!(overview["errorClusters"], 0);
        assert_eq!(overview["truncatedErrorClusters"], 0);
        assert_eq!(overview["otherSeverityClusters"], 0);
    }
}
