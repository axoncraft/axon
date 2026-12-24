use crate::{SearchToolExecutionStatus, SearchToolFile};

pub(super) fn search_error_type(status: SearchToolExecutionStatus) -> Option<&'static str> {
    match status {
        SearchToolExecutionStatus::Completed => None,
        SearchToolExecutionStatus::Blocked => Some("blocked"),
        SearchToolExecutionStatus::Cancelled => Some("cancelled"),
    }
}

pub(super) fn search_status_name(status: SearchToolExecutionStatus) -> &'static str {
    match status {
        SearchToolExecutionStatus::Completed => "completed",
        SearchToolExecutionStatus::Blocked => "blocked",
        SearchToolExecutionStatus::Cancelled => "cancelled",
    }
}

pub(super) fn search_file_metadata(file: &SearchToolFile) -> serde_json::Value {
    serde_json::json!({
        "path": file.path,
        "matchedLineCount": file.matched_line_count,
        "matchesTruncated": file.matches_truncated,
        "hashlineTag": file.hashline_tag,
        "lines": file.lines.iter().map(|line| serde_json::json!({
            "lineNumber": line.line_number,
            "isMatch": line.is_match,
            "matchSpans": line.match_spans,
            "text": line.text,
            "textTruncated": line.truncated,
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn search_file_summary(file: &SearchToolFile) -> String {
    let tag = file.hashline_tag.as_deref().unwrap_or("none");
    let lines = file
        .lines
        .iter()
        .map(|line| {
            let marker = if line.is_match { ":" } else { "-" };
            format!("{}{}{} {}", line.line_number, marker, tag, line.text)
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{} matches={} truncated={} hashline={}\n{}",
        file.path, file.matched_line_count, file.matches_truncated, tag, lines
    )
}
