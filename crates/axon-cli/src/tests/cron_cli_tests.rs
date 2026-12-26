use std::fs;

use serde_json::Value;

use super::test_support::test_root;
use super::{AxonCli, run_parsed_cli};

fn stdout_script(text: &str) -> String {
    if cfg!(windows) {
        format!("Write-Output '{text}'")
    } else {
        format!("printf '%s\\n' '{text}'")
    }
}

#[test]
fn cron_create_projects_wake_target_and_uses_cron_store() {
    let root = test_root("cron-target-state");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let create = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "create",
        "--name",
        "日报",
        "--schedule",
        "interval:1h",
        "--prompt",
        "总结今日进展",
        "--wake",
        "session:session-01ARZ3NDEKTSV4RRFFQ69G5FAV",
    ]);

    let create_result = run_parsed_cli(&create);
    let create_body: Value =
        serde_json::from_str(&create_result.stdout).expect("cron create 应输出 JSON");
    let job_id = create_body["jobs"][0]["jobId"]
        .as_str()
        .expect("cron create 应返回 jobId")
        .to_owned();
    let pause = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "pause", &job_id,
    ]);
    let pause_result = run_parsed_cli(&pause);
    let pause_body: Value =
        serde_json::from_str(&pause_result.stdout).expect("cron pause 应输出 JSON");

    assert_eq!(create_result.exit_code, 0, "{}", create_result.stderr);
    assert_eq!(create_body["status"], "cron_created");
    assert_eq!(
        create_body["jobs"][0]["wake"],
        "session:session-01ARZ3NDEKTSV4RRFFQ69G5FAV"
    );
    assert!(
        create_body["storePath"]
            .as_str()
            .expect("应返回 storePath")
            .replace('\\', "/")
            .ends_with("/cron/cron.sqlite3")
    );
    assert_eq!(pause_result.exit_code, 0);
    assert_eq!(pause_body["jobs"][0]["status"], "paused");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cron_without_wake_runs_silently_without_advancing_schedule() {
    let root = test_root("cron-manual-run");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let create = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "create",
        "--name",
        "静默探针",
        "--schedule",
        "interval:1h",
        "--no-agent",
        "--script",
        &stdout_script(""),
    ]);
    let create_body: Value =
        serde_json::from_str(&run_parsed_cli(&create).stdout).expect("cron create 应输出 JSON");
    let job_id = create_body["jobs"][0]["jobId"]
        .as_str()
        .expect("cron create 应返回 jobId")
        .to_owned();
    let next_run_at_ms = create_body["jobs"][0]["nextRunAtMs"].clone();
    let run = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "run", &job_id,
    ]);
    let run_result = run_parsed_cli(&run);
    let run_body: Value = serde_json::from_str(&run_result.stdout).expect("cron run 应输出 JSON");
    let list = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "list",
    ]);
    let list_body: Value =
        serde_json::from_str(&run_parsed_cli(&list).stdout).expect("cron list 应输出 JSON");

    assert_eq!(run_result.exit_code, 0);
    assert_eq!(run_body["runs"][0]["stdoutEmpty"], true);
    assert_eq!(run_body["runs"][0]["deliveryEnqueued"], false);
    assert_eq!(list_body["jobs"][0]["wake"], Value::Null);
    assert_eq!(list_body["jobs"][0]["revision"], 2);
    assert!(list_body["jobs"][0]["lastRunAtMs"].as_u64().is_some());
    assert_eq!(list_body["jobs"][0]["nextRunAtMs"], next_run_at_ms);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn create_rejects_malformed_wake_session() {
    let root = test_root("cron-unstable-session");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let create = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "create",
        "--name",
        "非法目标",
        "--schedule",
        "interval:1h",
        "--prompt",
        "执行",
        "--wake",
        "session:desktop:workbench-1",
    ]);

    let result = run_parsed_cli(&create);

    assert_ne!(result.exit_code, 0);
    assert!(
        result.stderr.contains("会话标识"),
        "错误里必须说明是会话标识无效：{}",
        result.stderr
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cron_inspect_returns_config_detail_and_recent_runs() {
    let root = test_root("cron-inspect-detail");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let create = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "create",
        "--name",
        "巡检详情",
        "--schedule",
        "interval:1h",
        "--no-agent",
        "--script",
        &stdout_script(""),
    ]);
    let create_result = run_parsed_cli(&create);
    assert_eq!(create_result.exit_code, 0, "{}", create_result.stderr);
    let created: Value =
        serde_json::from_str(&create_result.stdout).expect("cron create 应输出 JSON");
    let job_id = created["jobs"][0]["jobId"]
        .as_str()
        .expect("create 应返回 jobId")
        .to_owned();
    assert_eq!(created["jobs"][0]["name"], "巡检详情");
    assert_eq!(created["jobs"][0]["noAgent"], true);
    assert_eq!(created["jobs"][0]["system"], false);
    assert!(created["jobs"][0]["script"].is_string());

    let run = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "run", &job_id,
    ]);
    let run_result = run_parsed_cli(&run);
    assert_eq!(run_result.exit_code, 0, "{}", run_result.stderr);

    let inspect = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "inspect", &job_id,
    ]);
    let inspect_result = run_parsed_cli(&inspect);
    assert_eq!(inspect_result.exit_code, 0, "{}", inspect_result.stderr);
    let body: Value = serde_json::from_str(&inspect_result.stdout).expect("inspect 应输出 JSON");
    assert_eq!(body["query"], job_id.as_str());
    assert_eq!(body["job"]["jobId"], job_id.as_str());
    assert_eq!(body["job"]["name"], "巡检详情");
    assert_eq!(body["job"]["status"], "active");
    assert_eq!(body["job"]["running"], false);
    assert_eq!(body["runTotal"], 1);
    assert_eq!(body["runs"][0]["success"], true);

    let zero_runs = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "inspect", &job_id, "--runs",
        "0",
    ]);
    let zero_body: Value = serde_json::from_str(&run_parsed_cli(&zero_runs).stdout)
        .expect("inspect --runs 0 应输出 JSON");
    assert_eq!(
        zero_body["runs"].as_array().expect("runs 应为数组").len(),
        0
    );
    assert_eq!(zero_body["runTotal"], 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cron_inspect_fuzzy_search_and_list_filters() {
    let root = test_root("cron-inspect-search");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let mut job_ids = Vec::new();
    for (name, script) in [
        ("晨间巡检甲", "echo alpha-script"),
        ("晚间巡检乙", "echo beta-script"),
    ] {
        let create = AxonCli::parse_from_args([
            "axon",
            "--config",
            &path_arg,
            "--format",
            "json",
            "cron",
            "create",
            "--name",
            name,
            "--schedule",
            "interval:1h",
            "--no-agent",
            "--script",
            script,
        ]);
        let result = run_parsed_cli(&create);
        assert_eq!(result.exit_code, 0, "{}", result.stderr);
        let body: Value = serde_json::from_str(&result.stdout).expect("cron create 应输出 JSON");
        job_ids.push(body["jobs"][0]["jobId"].as_str().expect("jobId").to_owned());
    }

    // 唯一命中直接给出详情。
    let unique = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "inspect", "甲",
    ]);
    let unique_result = run_parsed_cli(&unique);
    assert_eq!(unique_result.exit_code, 0, "{}", unique_result.stderr);
    let unique_body: Value = serde_json::from_str(&unique_result.stdout).expect("inspect JSON");
    assert_eq!(unique_body["job"]["name"], "晨间巡检甲");
    assert_eq!(unique_body["job"]["jobId"], job_ids[0].as_str());

    // 关键词也能命中脚本正文；多个命中返回候选列表。
    let by_script = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "inspect",
        "beta-script",
    ]);
    let script_body: Value =
        serde_json::from_str(&run_parsed_cli(&by_script).stdout).expect("inspect JSON");
    assert_eq!(script_body["job"]["name"], "晚间巡检乙");

    let many = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "inspect", "巡检",
    ]);
    let many_body: Value =
        serde_json::from_str(&run_parsed_cli(&many).stdout).expect("inspect JSON");
    assert_eq!(many_body["total"], 2);
    assert_eq!(
        many_body["jobs"].as_array().expect("jobs 应为数组").len(),
        2
    );

    let missing = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "inspect",
        "查无此任务",
    ]);
    let missing_result = run_parsed_cli(&missing);
    assert_ne!(missing_result.exit_code, 0);
    assert!(missing_result.stderr.contains("未找到匹配的 Cron 任务"));

    // list --search 与 inspect 共用同一匹配口径。
    let list_search = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "list",
        "--search",
        "beta-script",
    ]);
    let list_body: Value =
        serde_json::from_str(&run_parsed_cli(&list_search).stdout).expect("list JSON");
    assert_eq!(list_body["totalJobs"], 1);
    assert_eq!(list_body["jobs"][0]["jobId"], job_ids[1].as_str());

    // list --status 过滤状态。
    let pause = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "pause",
        &job_ids[0],
    ]);
    assert_eq!(run_parsed_cli(&pause).exit_code, 0);
    let paused = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "--format", "json", "cron", "list", "--status", "paused",
    ]);
    let paused_body: Value =
        serde_json::from_str(&run_parsed_cli(&paused).stdout).expect("list JSON");
    assert_eq!(paused_body["totalJobs"], 1);
    assert_eq!(paused_body["jobs"][0]["jobId"], job_ids[0].as_str());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cron_accepts_format_flag_after_subcommand() {
    let root = test_root("cron-format-position");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let list = AxonCli::parse_from_args([
        "axon", "--config", &path_arg, "cron", "list", "--format", "json",
    ]);
    let result = run_parsed_cli(&list);
    assert_eq!(result.exit_code, 0, "{}", result.stderr);
    let body: Value =
        serde_json::from_str(&result.stdout).expect("cron list --format json 应输出 JSON");
    assert_eq!(body["status"], "cron_ready");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cron_text_output_is_readable_without_debug_leak() {
    let root = test_root("cron-text-output");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let create = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "create",
        "--name",
        "巡检文本",
        "--schedule",
        "interval:1h",
        "--no-agent",
        "--script",
        &stdout_script("ok"),
    ]);
    let created: Value =
        serde_json::from_str(&run_parsed_cli(&create).stdout).expect("cron create 应输出 JSON");
    let job_id = created["jobs"][0]["jobId"]
        .as_str()
        .expect("jobId")
        .to_owned();

    let list = AxonCli::parse_from_args(["axon", "--config", &path_arg, "cron", "list"]);
    let list_result = run_parsed_cli(&list);
    assert_eq!(list_result.exit_code, 0, "{}", list_result.stderr);
    assert!(
        list_result
            .stdout
            .contains("job_id\tname\tstatus\tschedule")
    );
    assert!(list_result.stdout.contains("巡检文本"));
    assert!(
        !list_result.stdout.contains("Some("),
        "{}",
        list_result.stdout
    );
    assert!(
        !list_result.stdout.contains("None"),
        "{}",
        list_result.stdout
    );

    let inspect =
        AxonCli::parse_from_args(["axon", "--config", &path_arg, "cron", "inspect", &job_id]);
    let inspect_result = run_parsed_cli(&inspect);
    assert_eq!(inspect_result.exit_code, 0, "{}", inspect_result.stderr);
    assert!(inspect_result.stdout.contains("Cron 任务: 巡检文本"));
    assert!(inspect_result.stdout.contains("status: active"));
    assert!(inspect_result.stdout.contains("next_run: "));
    assert!(
        !inspect_result.stdout.contains("Some("),
        "{}",
        inspect_result.stdout
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cron_update_accepts_valueless_no_agent_flag() {
    let root = test_root("cron-update-flag");
    let config_path = root.join("config.toml");
    let path_arg = config_path.to_string_lossy().to_string();
    let create = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "create",
        "--name",
        "类型切换",
        "--schedule",
        "interval:1h",
        "--prompt",
        "先做 Agent 任务",
    ]);
    let created: Value =
        serde_json::from_str(&run_parsed_cli(&create).stdout).expect("cron create 应输出 JSON");
    let job_id = created["jobs"][0]["jobId"]
        .as_str()
        .expect("jobId")
        .to_owned();

    let update = AxonCli::parse_from_args([
        "axon",
        "--config",
        &path_arg,
        "--format",
        "json",
        "cron",
        "update",
        &job_id,
        "--no-agent",
        "--script",
        "echo switched",
    ]);
    let update_result = run_parsed_cli(&update);
    assert_eq!(update_result.exit_code, 0, "{}", update_result.stderr);
    let body: Value = serde_json::from_str(&update_result.stdout).expect("cron update 应输出 JSON");
    assert_eq!(body["jobs"][0]["noAgent"], true);
    assert_eq!(body["jobs"][0]["script"], "echo switched");
    let _ = fs::remove_dir_all(root);
}
