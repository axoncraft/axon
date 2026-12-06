//! `axon notify`：通知提交、列表与撤回入口。
//!
//! 网络地址与凭据复用本机 `axon` 客户端配置；命令只经网关 HTTP 协议读写，
//! 不触碰运行态数据库。

mod args;
mod client;
mod render;

pub use args::NotifyCommand;

use std::path::Path;

use axon_protocol::wire::{
    WIRE_NOTIFICATION_ICONS, wire_notification_icon_is_valid, wire_notification_status_is_valid,
    wire_notification_tool_name,
};
use serde_json::{Value, json};

use crate::management_commands::{cli_error, json_result, resolved_config_path};
use crate::{CliRunResult, OutputFormat};

use self::args::{
    NotifyDismissCommand, NotifyListCommand, NotifySendCommand, NotifyStatusArg, NotifySubcommand,
};
use self::client::NotifyClient;

const MAX_SESSION_CHARS: usize = 128;
const MAX_NOTIFICATION_CHARS: usize = 128;
const MAX_TITLE_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 100_000;
const MAX_CORRELATION_CHARS: usize = 256;
const MAX_LIST_LIMIT: u32 = 200;

/// 执行 `axon notify`。
pub(crate) fn run_notify(
    command: &NotifyCommand,
    format: OutputFormat,
    config_path: Option<&Path>,
) -> CliRunResult {
    let path = match resolved_config_path(config_path) {
        Ok(path) => path,
        Err(error) => return cli_error(error),
    };
    let _ =
        crate::run_commands::load_run_env_file(&crate::setup_commands::env_path_for_config(&path));
    let client = match NotifyClient::from_config(&path) {
        Ok(client) => client,
        Err(error) => return cli_error(error),
    };
    match &command.command {
        NotifySubcommand::Send(send) => run_send(&client, send, format),
        NotifySubcommand::List(list) => run_list(&client, list, format),
        NotifySubcommand::Dismiss(dismiss) => run_dismiss(&client, dismiss, format),
    }
}

fn run_send(
    client: &NotifyClient,
    command: &NotifySendCommand,
    format: OutputFormat,
) -> CliRunResult {
    let payload = match build_submit_payload(command) {
        Ok(payload) => payload,
        Err(error) => return cli_error(error),
    };
    match client.submit(&payload) {
        Ok(response) if command.json || format == OutputFormat::Json => json_result(&response),
        Ok(response) => CliRunResult {
            exit_code: 0,
            stdout: render::submit_text(&response),
            stderr: String::new(),
        },
        Err(error) => cli_error(error),
    }
}

fn run_list(
    client: &NotifyClient,
    command: &NotifyListCommand,
    format: OutputFormat,
) -> CliRunResult {
    if command.limit == 0 {
        return cli_error("--limit 必须大于 0");
    }
    match client.list(&command.session, command.limit.min(MAX_LIST_LIMIT)) {
        Ok(response) if command.json || format == OutputFormat::Json => json_result(&response),
        Ok(response) => match render::list_text(&response) {
            Ok(stdout) => CliRunResult {
                exit_code: 0,
                stdout,
                stderr: String::new(),
            },
            Err(error) => cli_error(error),
        },
        Err(error) => cli_error(error),
    }
}

fn run_dismiss(
    client: &NotifyClient,
    command: &NotifyDismissCommand,
    format: OutputFormat,
) -> CliRunResult {
    if let Err(error) = validate_identifier(&command.session, MAX_SESSION_CHARS, "--session") {
        return cli_error(error);
    }
    if let Err(error) = validate_identifier(
        &command.notification,
        MAX_NOTIFICATION_CHARS,
        "--notification",
    ) {
        return cli_error(error);
    }
    match client.dismiss(&command.session, &command.notification) {
        Ok(response) if command.json || format == OutputFormat::Json => json_result(&response),
        Ok(response) => CliRunResult {
            exit_code: 0,
            stdout: render::dismiss_text(&response),
            stderr: String::new(),
        },
        Err(error) => cli_error(error),
    }
}

fn build_submit_payload(command: &NotifySendCommand) -> Result<Value, String> {
    validate_identifier(&command.session, MAX_SESSION_CHARS, "--session")?;
    let title = validate_text(&command.title, MAX_TITLE_CHARS, "--title")?;
    // 通知摘要允许换行：CLI 任务的结果是多行文本，压成一行会丢掉可读性。
    let summary = validate_multiline(&command.summary, MAX_SUMMARY_CHARS, "--summary")?;
    let status = command.status.as_str();
    if !wire_notification_status_is_valid(status) {
        return Err(format!("不支持的 --status：{status}"));
    }
    let icon = command
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default_icon(command.status));
    if !wire_notification_icon_is_valid(icon) {
        return Err(format!(
            "不支持的 --icon：{icon}；可选值：{}",
            WIRE_NOTIFICATION_ICONS.join("、")
        ));
    }
    let correlation_key = command
        .correlation_key
        .as_deref()
        .map(|value| validate_text(value, MAX_CORRELATION_CHARS, "--correlation-key"))
        .transpose()?;
    let observed_at_ms = unix_now_ms()?;
    let expires_at_ms = command
        .expires_in
        .as_deref()
        .map(parse_duration_ms)
        .transpose()?
        .map(|duration| {
            observed_at_ms
                .checked_add(duration)
                .ok_or_else(|| "过期时间超出范围".to_owned())
        })
        .transpose()?;
    let task_id = command
        .task_id
        .as_deref()
        .map(|value| validate_text(value, 256, "--task-id"))
        .transpose()?;
    let mut source = json!({ "channel": "cli-delegation" });
    source["tool"] = json!(infer_tool(icon));
    if let Some(task_id) = task_id {
        source["taskId"] = json!(task_id);
    }
    let mut payload = json!({
        "notificationId": format!("notify-{}", uuid::Uuid::new_v4().simple()),
        "sessionId": command.session,
        "source": source,
        "title": title,
        "summary": summary,
        "status": status,
        "icon": icon,
        "wake": command.wake && !command.passive,
        "observedAtMs": observed_at_ms,
        "links": []
    });
    if let Some(correlation_key) = correlation_key {
        payload["correlationKey"] = json!(correlation_key);
    }
    if let Some(expires_at_ms) = expires_at_ms {
        payload["expiresAtMs"] = json!(expires_at_ms);
    }
    Ok(payload)
}

fn validate_identifier(value: &str, max_chars: usize, field: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} 不能为空"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{field} 不能超过 {max_chars} 个字符"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{field} 不能包含控制字符"));
    }
    Ok(())
}

fn validate_text(value: &str, max_chars: usize, field: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} 不能为空"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{field} 不能超过 {max_chars} 个字符"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{field} 不能包含控制字符"));
    }
    Ok(trimmed.to_owned())
}

/// 多行文本：只放行 `\n` 与 `\t`，其余 C0/DEL 仍然拒绝，与网关入口同口径。
fn validate_multiline(value: &str, max_chars: usize, field: &str) -> Result<String, String> {
    let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} 不能为空"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!("{field} 不能超过 {max_chars} 个字符"));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err(format!("{field} 不能包含控制字符"));
    }
    Ok(trimmed.to_owned())
}

fn default_icon(status: NotifyStatusArg) -> &'static str {
    match status {
        NotifyStatusArg::Running => "clock",
        NotifyStatusArg::Success => "check",
        NotifyStatusArg::Warning | NotifyStatusArg::Error => "alert",
        NotifyStatusArg::Info => "info",
    }
}

fn infer_tool(icon: &str) -> &str {
    // `tool/<名字>` 直接给出工具名；其余图标形态不携带工具语义，来源记为 axon。
    wire_notification_tool_name(icon).unwrap_or("axon")
}

fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("--expires-in 不能为空".to_owned());
    }
    let (number, unit) = if let Some(value) = trimmed.strip_suffix("ms") {
        (value, 1u64)
    } else if let Some(value) = trimmed.strip_suffix('s') {
        (value, 1_000)
    } else if let Some(value) = trimmed.strip_suffix('m') {
        (value, 60_000)
    } else if let Some(value) = trimmed.strip_suffix('h') {
        (value, 3_600_000)
    } else if let Some(value) = trimmed.strip_suffix('d') {
        (value, 86_400_000)
    } else {
        return Err("--expires-in 需要时间单位，例如 30m、1h、1d".to_owned());
    };
    let value = number
        .trim()
        .parse::<u64>()
        .map_err(|_| "--expires-in 必须是非负整数加时间单位".to_owned())?;
    if value == 0 {
        return Err("--expires-in 必须大于 0".to_owned());
    }
    value
        .checked_mul(unit)
        .ok_or_else(|| "--expires-in 超出范围".to_owned())
}

fn unix_now_ms() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .map_err(|_| "系统时间早于 Unix 纪元，无法生成通知时间".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_command() -> NotifySendCommand {
        NotifySendCommand {
            session: "session-1".to_owned(),
            title: "Codex 进度".to_owned(),
            summary: "编译完成".to_owned(),
            status: NotifyStatusArg::Running,
            icon: Some("tool/codex".to_owned()),
            task_id: Some("task-1".to_owned()),
            correlation_key: Some("task:1".to_owned()),
            wake: false,
            passive: false,
            expires_in: Some("1h".to_owned()),
            json: false,
        }
    }

    #[test]
    fn payload_matches_contract_shape() {
        let payload = build_submit_payload(&send_command()).expect("请求体应可构造");
        assert_eq!(payload["sessionId"], "session-1");
        assert_eq!(payload["status"], "running");
        assert_eq!(payload["icon"], "tool/codex");
        assert_eq!(payload["source"]["channel"], "cli-delegation");
        assert_eq!(payload["source"]["tool"], "codex");
        assert_eq!(payload["source"]["taskId"], "task-1");
        assert_eq!(payload["correlationKey"], "task:1");
        assert_eq!(payload["wake"], false);
        assert!(payload["expiresAtMs"].as_u64().is_some());
    }

    #[test]
    fn duration_parser_handles_contract_units() {
        assert_eq!(parse_duration_ms("1h").unwrap(), 3_600_000);
        assert_eq!(parse_duration_ms("30m").unwrap(), 1_800_000);
        assert_eq!(parse_duration_ms("1d").unwrap(), 86_400_000);
        assert!(parse_duration_ms("1").is_err());
        assert!(parse_duration_ms("0h").is_err());
    }

    #[test]
    fn accepts_generic_tool_slot_and_rejects_illegal_icon_shape() {
        let mut command = send_command();
        command.icon = Some("tool/unknown".to_owned());
        let payload = build_submit_payload(&command).expect("通用工具位应被接受");
        assert_eq!(payload["icon"], "tool/unknown");
        assert_eq!(payload["source"]["tool"], "unknown");

        command.icon = Some("tool/Bad Name".to_owned());
        let error = build_submit_payload(&command).expect_err("非法工具名应被拒绝");
        assert!(error.contains("tool/Bad Name"));
    }
}
