use std::path::PathBuf;

use axon_daemon::GatewayHttpRouteHandler as _;
use axon_domain::{CronJob, CronJobInput, CronJobStatus, CronRunRecord};
use axon_session::{RuntimeStore as _, SqliteRuntimeStore};
use rusqlite::params;

use crate::cron_commands::repository::CronRepository;
use crate::cron_http_adapter::CronHttpAdapter;

fn fixture() -> (
    axon_test_support::TestTempDir,
    PathBuf,
    PathBuf,
    SqliteRuntimeStore,
) {
    let dir = axon_test_support::test_temp_dir();
    let axon_root = dir.path().to_path_buf();
    let config_path = axon_root.join("config.toml");
    std::fs::write(
        &config_path,
        "[agent]\ndefault_model = \"test-model\"\nreasoning_effort = \"medium\"\n",
    )
    .expect("写入测试配置");
    let store = SqliteRuntimeStore::from_root(axon_root.join("data"));
    store.initialize().expect("初始化运行态库");
    (dir, axon_root, config_path, store)
}

fn seed_cron_session(
    store: &SqliteRuntimeStore,
    session_id: &str,
    title: Option<&str>,
    last_activity_at_ms: i64,
    turn_count: i64,
    interactions: usize,
    running: bool,
) {
    store
        .with_read_connection(|connection| {
            connection.execute(
                "INSERT INTO sessions(session_id,current_run_id,root_session_id,trust_scope,kind,cwd,status,
                 worker_attempt,context_version,last_checkpoint_seq,last_event_sequence,
                 last_activity_at_ms,created_at_ms,updated_at_ms,pinned,archived,workspace_id,title)
                 VALUES(?1,?1,NULL,'private','cron','/tmp/ws','idle',0,0,0,0,?2,?2,?2,0,0,'ws-cron',?3)",
                params![session_id, last_activity_at_ms, title],
            )?;
            connection.execute(
                "INSERT INTO session_metrics(session_id,turn_count,updated_at_ms) VALUES(?1,?2,?3)",
                params![session_id, turn_count, last_activity_at_ms],
            )?;
            for idx in 0..interactions {
                let iid = format!("ix-{session_id}-{idx}");
                connection.execute(
                    "INSERT INTO inbox(interaction_id,source_channel,source_message_id,scope_json,
                     audience_json,reply_route_json,content,session_id,received_at_ms,updated_at_ms,kind)
                     VALUES(?1,'desktop',?2,'{}','{}','{}','hi',?3,?4,?4,'user_input')",
                    params![
                        iid,
                        format!("msg-{session_id}-{idx}"),
                        session_id,
                        last_activity_at_ms + idx as i64
                    ],
                )?;
                if running && idx == 0 {
                    connection.execute(
                        "INSERT INTO work_items(
                            execution_id,session_id,inbox_id,kind,payload_json,
                            attempt,priority,status,created_at_ms,updated_at_ms)
                         VALUES(?1,?2,?3,'turn','{}',0,0,'running',?4,?4)",
                        params![
                            format!("exec-{session_id}"),
                            session_id,
                            iid,
                            last_activity_at_ms
                        ],
                    )?;
                }
            }
            Ok(())
        })
        .expect("写入 cron 会话");
}

fn seed_subagent(store: &SqliteRuntimeStore, child_id: &str, root_id: &str, agent_path: &str) {
    store
        .with_read_connection(|connection| {
            connection.execute(
                "INSERT INTO sessions(session_id,current_run_id,root_session_id,agent_path,trust_scope,kind,cwd,status,
                 worker_attempt,context_version,last_checkpoint_seq,last_event_sequence,
                 last_activity_at_ms,created_at_ms,updated_at_ms,pinned,archived)
                 VALUES(?1,?1,?2,?3,'private','subagent','/tmp/ws','idle',0,0,0,0,100,100,100,0,0)",
                params![child_id, root_id, agent_path],
            )?;
            Ok(())
        })
        .expect("写入子代理会话");
}

#[test]
fn cron_sessions_endpoint_orders_running_then_recent_and_filters_internal_subagents() {
    let (_dir, axon_root, config_path, store) = fixture();
    let repo = CronRepository::open(&axon_root).expect("打开 cron 仓库");

    let job_done = CronJob::new(
        CronJobInput {
            job_id: "job-done".to_owned(),
            name: "已完成巡检".to_owned(),
            schedule: "0 9 * * *".to_owned(),
            prompt: "巡检".to_owned(),
            skills: vec![],
            wake: None,
            workdir: None,
            no_agent: false,
            script: None,
        },
        1_000,
        None,
    )
    .expect("构造任务")
    .with_status(CronJobStatus::Completed, 2_000);
    repo.save_job(&job_done).expect("保存已完成任务");
    repo.set_session_id("job-done", "01M9TESTSESSIONDONE000000001")
        .expect("绑定会话");
    repo.append_run(&CronRunRecord {
        schema_version: 1,
        run_id: "run-1".to_owned(),
        job_id: "job-done".to_owned(),
        job_revision: 1,
        started_at_ms: 4_000,
        finished_at_ms: 4_800,
        success: false,
        interrupted: true,
        agent_executed: true,
        delivery_enqueued: false,
        stdout_empty: true,
        dispatch_id: None,
        error_summary: Some("已按用户请求停止".to_owned()),
    })
    .expect("记录运行");

    let job_running = CronJob::new(
        CronJobInput {
            job_id: "job-running".to_owned(),
            name: "运行中任务".to_owned(),
            schedule: "every:1h".to_owned(),
            prompt: "执行".to_owned(),
            skills: vec![],
            wake: None,
            workdir: None,
            no_agent: false,
            script: None,
        },
        1_000,
        Some(5_000),
    )
    .expect("构造运行中任务");
    repo.save_job(&job_running).expect("保存运行中任务");
    repo.set_session_id("job-running", "01M9TESTSESSIONRUN0000000002")
        .expect("绑定会话");

    let job_empty = CronJob::new(
        CronJobInput {
            job_id: "job-empty".to_owned(),
            name: "未运行任务".to_owned(),
            schedule: "0 10 * * *".to_owned(),
            prompt: "待运行".to_owned(),
            skills: vec![],
            wake: None,
            workdir: None,
            no_agent: false,
            script: None,
        },
        1_000,
        Some(9_000),
    )
    .expect("构造未运行任务");
    repo.save_job(&job_empty).expect("保存未运行任务");
    repo.set_session_id("job-empty", "01M9TESTSESSIONEMPTY00000003")
        .expect("绑定会话");

    seed_cron_session(
        &store,
        "01M9TESTSESSIONDONE000000001",
        Some("每日健康自检总结"),
        8_000,
        6,
        3,
        false,
    );
    seed_cron_session(
        &store,
        "01M9TESTSESSIONRUN0000000002",
        None,
        2_000,
        2,
        1,
        true,
    );
    seed_cron_session(
        &store,
        "01M9TESTSESSIONEMPTY00000003",
        None,
        1_000,
        0,
        0,
        false,
    );
    seed_subagent(
        &store,
        "01M9SUBAGENTUSER000000000004",
        "01M9TESTSESSIONDONE000000001",
        "root/worker",
    );
    seed_subagent(
        &store,
        "01M9SUBAGENTINTERNAL00000005",
        "01M9TESTSESSIONDONE000000001",
        "root/self_iteration_memory_update",
    );

    let adapter = CronHttpAdapter::new(axon_root, config_path);
    let response = adapter
        .handle_request(
            "GET",
            "/api/v1/crons/sessions",
            Some("page=1&pageSize=20"),
            b"",
        )
        .expect("路由应命中");
    assert_eq!(response.status, 200);
    let payload: serde_json::Value = serde_json::from_slice(&response.body).expect("解析响应 JSON");
    assert_eq!(payload["total"], 2);
    assert_eq!(payload["runningCount"], 1);
    let sessions = payload["sessions"].as_array().expect("sessions 为数组");
    assert_eq!(sessions[0]["jobId"], "job-running");
    assert_eq!(sessions[0]["running"], true);
    assert_eq!(sessions[0]["title"], "运行中任务");
    assert_eq!(sessions[1]["jobId"], "job-done");
    assert_eq!(sessions[1]["title"], "每日健康自检总结");
    assert_eq!(sessions[1]["subagentCount"], 1);
    assert_eq!(sessions[1]["lastRunInterrupted"], true);

    let attention = adapter
        .handle_request(
            "GET",
            "/api/v1/crons/sessions",
            Some("filter=attention"),
            b"",
        )
        .expect("筛选路由应命中");
    let attention_payload: serde_json::Value =
        serde_json::from_slice(&attention.body).expect("解析筛选响应");
    assert_eq!(attention_payload["total"], 1);
    assert_eq!(attention_payload["sessions"][0]["jobId"], "job-done");
}

#[test]
fn create_cron_job_via_http_binds_session_after_saving_row() {
    let (_dir, axon_root, config_path, _store) = fixture();
    let adapter = CronHttpAdapter::new(axon_root, config_path);
    let body = serde_json::json!({
        "name": "http-create-test",
        "schedule": "0 9 * * *",
        "prompt": "hello",
        "noAgent": false
    });
    let response = adapter
        .handle_request("POST", "/api/v1/crons", None, body.to_string().as_bytes())
        .expect("创建路由应命中");
    assert_eq!(response.status, 200);
    let created: serde_json::Value = serde_json::from_slice(&response.body).expect("解析创建响应");
    assert!(
        created["sessionId"].as_str().is_some_and(|v| !v.is_empty()),
        "创建后应绑定有效的 sessionId"
    );
}
