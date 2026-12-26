//! 跨进程多会话并发写、改、归档、遗忘、检索一致性验收。
//!
//! 通过重新拉起当前测试二进制（`--ignored --exact worker_process_entry`）模拟多个独立 OS 进程
//! 并发访问同一个 `axon_root` 与同一个 Workspace 库，验证：
//! 1. 并发写入不丢卡、不产生重复 `card_id`、不出现覆盖旧卡；
//! 2. 已打开的长驻进程（模拟 daemon）在其他进程写完后无需重启即可立刻检索到新卡；
//! 3. 并发归档与遗忘不会互相覆盖；
//! 4. Personal、Workspace A、Workspace B 之间检索严格隔离不串桶。

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use axon_domain::MemoryKind;
use axon_memory::{
    CardWriteDraft, MEMORY_GLOBAL_NAMESPACE_REF, MemoryArchiveStatus, MemoryHub, MemoryHybridQuery,
    MemoryHybridScope, MemoryVisibility, TimelineQuery, personal_memory_namespace,
    resolve_workspace_location,
};

const ENV_ROLE: &str = "AXON_MEM_TEST_ROLE";
const ENV_AXON: &str = "AXON_MEM_TEST_AXON";
const ENV_CWD: &str = "AXON_MEM_TEST_CWD";
const ENV_WORKER: &str = "AXON_MEM_TEST_WORKER";
const ENV_COUNT: &str = "AXON_MEM_TEST_COUNT";
const ENV_OUT: &str = "AXON_MEM_TEST_OUT";

const OWNER: &str = "owner_mp_test";

fn now_ms() -> u64 {
    axon_memory::now_unix_ms()
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create repo dir");
    let status = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(dir)
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    let status = Command::new("git")
        .args(["remote", "add", "origin", "https://example.test/mp.git"])
        .current_dir(dir)
        .status()
        .expect("git remote add");
    assert!(status.success());
}

fn unique_tag() -> String {
    format!("mp-{}-{}", std::process::id(), now_ms())
}

/// 子进程入口：由父进程带环境变量拉起，不在常规 cargo test 中直接运行。
#[test]
#[ignore = "subprocess entry point spawned by cross-process concurrency tests"]
fn worker_process_entry() {
    let Ok(role) = std::env::var(ENV_ROLE) else {
        return;
    };
    let axon_root = PathBuf::from(std::env::var(ENV_AXON).expect("ENV_AXON"));
    let cwd = PathBuf::from(std::env::var(ENV_CWD).expect("ENV_CWD"));
    let worker: u32 = std::env::var(ENV_WORKER)
        .expect("ENV_WORKER")
        .parse()
        .expect("worker u32");
    let count: usize = std::env::var(ENV_COUNT)
        .expect("ENV_COUNT")
        .parse()
        .expect("count usize");
    let out_path = PathBuf::from(std::env::var(ENV_OUT).expect("ENV_OUT"));
    let tag = unique_tag_marker();

    let hub = MemoryHub::for_axon_root(axon_root, false, 1536);
    let mut written_ids = Vec::new();

    match role.as_str() {
        "personal_write" => {
            for i in 0..count {
                let marker = format!("{tag}-w{worker}-p{i}");
                let outcome = hub
                    .write_card_for_scope(
                        MemoryKind::Preference,
                        &MemoryHybridScope {
                            user_ref: Some(OWNER.to_owned()),
                            namespace_ref: personal_memory_namespace(OWNER),
                        },
                        CardWriteDraft {
                            kind: MemoryKind::Preference,
                            summary: format!("跨进程并发个人卡片 {marker}"),
                            evidence: format!("evidence {marker}"),
                            title: Some(format!("P-{marker}")),
                            trigger_cue: None,
                            anti_pattern: None,
                            tags: vec![tag.clone()],
                            body: Some(format!("body {marker}")),
                            supersedes_ids: Vec::new(),
                            confidence_bp: 9_000,
                            importance_bp: 8_000,
                            source_session: Some(format!("sess-{worker}")),
                            palace_anchor: false,
                            palace_loci: Vec::new(),
                            modality: None,
                            depends_on: Vec::new(),
                            derived_from: Vec::new(),
                            caused_by: Vec::new(),
                        },
                        now_ms(),
                        Some(&cwd),
                        Some(&cwd),
                    )
                    .expect("personal write");
                written_ids.push(outcome.card.card_id);
            }
        }
        "workspace_write" => {
            let loc = resolve_workspace_location(&cwd, &hub.axon_root).expect("resolve ws");
            for i in 0..count {
                let marker = format!("{tag}-w{worker}-c{i}");
                let outcome = hub
                    .write_card_for_scope(
                        MemoryKind::Knowledge,
                        &MemoryHybridScope {
                            user_ref: None,
                            namespace_ref: loc.namespace_ref.clone(),
                        },
                        CardWriteDraft {
                            kind: MemoryKind::Knowledge,
                            summary: format!("跨进程并发工作区卡片 {marker}"),
                            evidence: format!("ws evidence {marker}"),
                            title: Some(format!("W-{marker}")),
                            trigger_cue: Some(format!("trigger-{worker}")),
                            anti_pattern: None,
                            tags: vec![tag.clone()],
                            body: Some(format!("ws body {marker}")),
                            supersedes_ids: Vec::new(),
                            confidence_bp: 8_500,
                            importance_bp: 8_500,
                            source_session: None,
                            palace_anchor: false,
                            palace_loci: Vec::new(),
                            modality: None,
                            depends_on: Vec::new(),
                            derived_from: Vec::new(),
                            caused_by: Vec::new(),
                        },
                        now_ms(),
                        Some(&cwd),
                        loc.workspace_root.as_deref(),
                    )
                    .expect("workspace write");
                written_ids.push(outcome.card.card_id);
            }
        }
        "archive_cards" => {
            let raw_ids: Vec<u64> = std::env::var("AXON_MEM_TEST_IDS")
                .expect("AXON_MEM_TEST_IDS")
                .split(',')
                .filter(|s| !s.is_empty())
                .map(|s| s.parse().expect("id u64"))
                .collect();
            for id in raw_ids {
                hub.archive_card(id, now_ms()).expect("archive card");
            }
        }
        "forget_cards" => {
            let raw_ids: Vec<u64> = std::env::var("AXON_MEM_TEST_IDS")
                .expect("AXON_MEM_TEST_IDS")
                .split(',')
                .filter(|s| !s.is_empty())
                .map(|s| s.parse().expect("id u64"))
                .collect();
            for id in raw_ids {
                hub.forget_card(id, now_ms()).expect("forget card");
            }
        }
        "revise_cards" => {
            let raw_ids: Vec<u64> = std::env::var("AXON_MEM_TEST_IDS")
                .expect("AXON_MEM_TEST_IDS")
                .split(',')
                .filter(|s| !s.is_empty())
                .map(|s| s.parse().expect("id u64"))
                .collect();
            for id in raw_ids {
                hub.revise_card(
                    id,
                    &CardWriteDraft {
                        kind: MemoryKind::Knowledge,
                        summary: format!("修订后摘要 {tag} w{worker} id{id}"),
                        evidence: format!("revised evidence {worker}"),
                        title: None,
                        trigger_cue: None,
                        anti_pattern: None,
                        tags: vec![],
                        body: Some(format!("revised body {worker}")),
                        supersedes_ids: Vec::new(),
                        confidence_bp: 9_500,
                        importance_bp: 9_000,
                        source_session: None,
                        palace_anchor: false,
                        palace_loci: Vec::new(),
                        modality: None,
                        depends_on: Vec::new(),
                        derived_from: Vec::new(),
                        caused_by: Vec::new(),
                    },
                    now_ms(),
                )
                .expect("revise card");
            }
        }
        _ => panic!("unknown worker role: {role}"),
    }

    std::fs::write(
        &out_path,
        serde_json::to_string(&written_ids).expect("serialize ids"),
    )
    .expect("write worker result file");
}

fn tag_marker_for_run() -> String {
    std::env::var("AXON_MEM_TEST_RUN_TAG").unwrap_or_default()
}

fn unique_tag_marker() -> String {
    tag_marker_for_run()
}

fn spawn_worker(
    role: &str,
    axon_root: &Path,
    cwd: &Path,
    worker: u32,
    count: usize,
    out_dir: &Path,
    run_tag: &str,
    ids: Option<&[u64]>,
) -> Child {
    let out_path = out_dir.join(format!("worker-{role}-{worker}.json"));
    let mut cmd = Command::new(std::env::current_exe().expect("current exe"));
    cmd.arg("--ignored")
        .arg("--exact")
        .arg("worker_process_entry")
        .arg("--nocapture")
        .env(ENV_ROLE, role)
        .env(ENV_AXON, axon_root)
        .env(ENV_CWD, cwd)
        .env(ENV_WORKER, worker.to_string())
        .env(ENV_COUNT, count.to_string())
        .env(ENV_OUT, &out_path)
        .env("AXON_MEM_TEST_RUN_TAG", run_tag)
        .env("AXON_RUNTIME_ROOT", axon_root);
    if let Some(ids) = ids {
        let joined = ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        cmd.env("AXON_MEM_TEST_IDS", joined);
    }
    cmd.spawn().expect("spawn worker process")
}

fn collect_worker_ids(children: Vec<Child>, out_dir: &Path, roles: &[(&str, u32)]) -> Vec<u64> {
    for mut child in children {
        let status = child.wait().expect("wait child");
        assert!(status.success(), "worker 子进程退出失败: {status}");
    }
    let mut ids = Vec::new();
    for (role, worker) in roles {
        let path = out_dir.join(format!("worker-{role}-{worker}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("读取 worker 输出失败 {}: {e}", path.display()));
        let parsed: Vec<u64> = serde_json::from_str(&text).expect("parse ids json");
        ids.extend(parsed);
    }
    ids
}

#[test]
fn concurrent_process_writes_do_not_lose_cards_and_live_daemon_sees_all_immediately() {
    let temp = axon_test_support::test_temp_dir();
    let axon_root = temp.path().join(".axon");
    std::fs::create_dir_all(&axon_root).unwrap();
    let ws_a = temp.path().join("repo_a");
    let ws_b = temp.path().join("repo_b");
    init_git_repo(&ws_a);
    init_git_repo(&ws_b);

    // 模拟 daemon：在子进程写入前就打开的长驻 Hub，且持有 Personal 与 Workspace 库句柄。
    let daemon_hub = MemoryHub::for_axon_root(axon_root.clone(), false, 1536);
    let _ = daemon_hub
        .personal_library()
        .expect("pre-open personal lib");
    let _ = daemon_hub
        .workspace_library_for_cwd(&ws_a)
        .expect("pre-open ws_a lib");
    let _ = daemon_hub
        .workspace_library_for_cwd(&ws_b)
        .expect("pre-open ws_b lib");

    let run_tag = unique_tag();
    let per_ws_worker: usize = 25;
    let ws_workers: u32 = 3;
    let personal_workers: u32 = 2;

    let mut children = Vec::new();
    let mut roles = Vec::new();
    for w in 0..ws_workers {
        children.push(spawn_worker(
            "workspace_write",
            &axon_root,
            &ws_a,
            w,
            per_ws_worker,
            temp.path(),
            &run_tag,
            None,
        ));
        roles.push(("workspace_write", w));
    }
    for w in 0..personal_workers {
        children.push(spawn_worker(
            "personal_write",
            &axon_root,
            &ws_a,
            10 + w,
            per_ws_worker,
            temp.path(),
            &run_tag,
            None,
        ));
        roles.push(("personal_write", 10 + w));
    }
    // 另一个 Workspace B 同时写入，验证 namespace 与物理库隔离。
    children.push(spawn_worker(
        "workspace_write",
        &axon_root,
        &ws_b,
        30,
        per_ws_worker,
        temp.path(),
        &run_tag,
        None,
    ));
    roles.push(("workspace_write", 30));

    let all_written_ids = collect_worker_ids(children, temp.path(), &roles);
    let total_expected = per_ws_worker * (ws_workers as usize + personal_workers as usize + 1);
    assert_eq!(
        all_written_ids.len(),
        total_expected,
        "每个子进程写入数必须与预期一致"
    );

    // 1. 长驻 daemon 进程无需重新打开库即可读到所有其他进程刚写的卡片。
    let start = Instant::now();
    let snap_a = daemon_hub
        .workspace_library_for_cwd(&ws_a)
        .unwrap()
        .0
        .refresh_from_disk(true);
    assert!(snap_a.is_ok());
    let ws_a_records = daemon_hub.list_timeline_filtered(TimelineQuery {
        kind: None,
        status: MemoryArchiveStatus::Active,
        namespace_ref: Some(
            &resolve_workspace_location(&ws_a, &axon_root)
                .unwrap()
                .namespace_ref,
        ),
        visibility: MemoryVisibility::All,
        cursor: None,
        limit: 10_000,
        query_text: Some(&run_tag),
    });
    // 管理面读取的增量同步有 200ms 节流（REFRESH_MIN_INTERVAL_MS）：机器快、worker 全部在
    // 节流窗口内写完时首次 list 会复用旧快照；与 ws_a 一致对已打开句柄显式 force 同步，
    // 消除对进程调度快慢的时序依赖（不重新打开库）。
    let personal_sync = daemon_hub
        .personal_library()
        .expect("personal lib")
        .refresh_from_disk(true);
    assert!(personal_sync.is_ok());
    let personal_ns = personal_memory_namespace(OWNER);
    let personal_records = daemon_hub.list_timeline_filtered(TimelineQuery {
        kind: None,
        status: MemoryArchiveStatus::Active,
        namespace_ref: Some(&personal_ns),
        visibility: MemoryVisibility::All,
        cursor: None,
        limit: 10_000,
        query_text: Some(&run_tag),
    });
    let ws_ns_a = resolve_workspace_location(&ws_a, &axon_root)
        .unwrap()
        .namespace_ref;
    let ws_ns_b = resolve_workspace_location(&ws_b, &axon_root)
        .unwrap()
        .namespace_ref;

    assert_eq!(
        ws_a_records.len(),
        per_ws_worker * ws_workers as usize,
        "长驻 daemon 应立即看到 Workspace A 全部跨进程写入，且只含 Workspace A 卡片"
    );
    assert_eq!(
        personal_records.len(),
        per_ws_worker * personal_workers as usize,
        "长驻 daemon 应立即看到 Personal 库全部跨进程写入"
    );
    assert_eq!(
        ws_a_records.len() + personal_records.len() + per_ws_worker,
        total_expected,
        "Workspace A + Personal + Workspace B 汇总必须等于写入总数"
    );
    let personal_ids: std::collections::HashSet<u64> =
        personal_records.iter().map(|r| r.record.id.0).collect();
    for rec in &ws_a_records {
        assert!(
            !personal_ids.contains(&rec.record.id.0),
            "card_id 不得跨卡重复冲突"
        );
        assert_eq!(rec.scope, "workspace");
    }

    // 2. 全新进程视角（新 Hub）验证磁盘状态完整、无重复 ID、无解析错误。
    let fresh_hub = MemoryHub::for_axon_root(axon_root.clone(), false, 1536);
    let diags = fresh_hub.all_diagnostics();
    assert!(
        diags.iter().all(|d| !d.message.contains("重复的 card_id")),
        "不得出现重复 card_id 诊断: {diags:?}"
    );

    // 3. 检索作用域隔离：按 Workspace A namespace 查询不会召回 Workspace B 或 Personal 卡。
    let loc_a = resolve_workspace_location(&ws_a, &axon_root).unwrap();
    let hits_a = fresh_hub
        .workspace_library_for_cwd(&ws_a)
        .unwrap()
        .0
        .search(
            &MemoryHybridQuery {
                query_text: run_tag.clone(),
                query_embedding: None,
                limit: 200,
                now_ms: now_ms(),
                scope: Some(MemoryHybridScope {
                    user_ref: None,
                    namespace_ref: loc_a.namespace_ref.clone(),
                }),
                kinds: None,
                time_range: None,
                max_tokens: None,
                modality: None,
            },
            None,
            fresh_hub.vector_store(),
        );
    assert_eq!(hits_a.len(), per_ws_worker * ws_workers as usize);
    assert!(
        hits_a
            .iter()
            .all(|h| h.record.namespace_ref.as_deref() == Some(ws_ns_a.as_str()))
    );

    let loc_b = resolve_workspace_location(&ws_b, &axon_root).unwrap();
    let hits_b = fresh_hub
        .workspace_library_for_cwd(&ws_b)
        .unwrap()
        .0
        .search(
            &MemoryHybridQuery {
                query_text: run_tag.clone(),
                query_embedding: None,
                limit: 200,
                now_ms: now_ms(),
                scope: Some(MemoryHybridScope {
                    user_ref: None,
                    namespace_ref: loc_b.namespace_ref.clone(),
                }),
                kinds: None,
                time_range: None,
                max_tokens: None,
                modality: None,
            },
            None,
            fresh_hub.vector_store(),
        );
    assert_eq!(hits_b.len(), per_ws_worker);
    assert!(
        hits_b
            .iter()
            .all(|h| h.record.namespace_ref.as_deref() == Some(ws_ns_b.as_str()))
    );

    // 4. 跨作用域 combined 检索：Personal + Workspace A 一起召回，且不包含 Workspace B。
    let (combined, _, _) = fresh_hub.search_scopes(
        &axon_config::AxonConfig::default(),
        &run_tag,
        &[],
        500,
        now_ms(),
        Duration::from_millis(500),
        &[
            MemoryHybridScope {
                user_ref: None,
                namespace_ref: personal_ns.clone(),
            },
            MemoryHybridScope {
                user_ref: None,
                namespace_ref: loc_a.namespace_ref.clone(),
            },
        ],
        None,
        None,
    );
    assert!(
        combined.iter().all(|h| {
            let ns = h.record.namespace_ref.as_deref().unwrap_or("");
            ns == personal_ns || ns == ws_ns_a
        }),
        "跨作用域召回不得混入 Workspace B 卡片"
    );

    assert_eq!(MEMORY_GLOBAL_NAMESPACE_REF, "memory-scope:local");
    assert!(start.elapsed() < Duration::from_secs(60));
    let _ = personal_memory_namespace("unused");
}

#[test]
fn concurrent_archive_forget_and_revise_preserve_each_others_effects() {
    let temp = axon_test_support::test_temp_dir();
    let axon_root = temp.path().join(".axon");
    std::fs::create_dir_all(&axon_root).unwrap();
    let ws = temp.path().join("ws");
    init_git_repo(&ws);

    let hub = MemoryHub::for_axon_root(axon_root.clone(), false, 1536);
    let loc = resolve_workspace_location(&ws, &axon_root).unwrap();
    let mut ids = Vec::new();
    for i in 0..30u32 {
        let out = hub
            .write_card_for_scope(
                MemoryKind::Knowledge,
                &MemoryHybridScope {
                    user_ref: None,
                    namespace_ref: loc.namespace_ref.clone(),
                },
                CardWriteDraft {
                    kind: MemoryKind::Knowledge,
                    summary: format!("治理并发种子卡片 {i}"),
                    evidence: format!("seed {i}"),
                    title: Some(format!("seed-{i}")),
                    trigger_cue: None,
                    anti_pattern: None,
                    tags: vec![],
                    body: None,
                    supersedes_ids: Vec::new(),
                    confidence_bp: 9_000,
                    importance_bp: 8_000,
                    source_session: None,
                    palace_anchor: false,
                    palace_loci: Vec::new(),
                    modality: None,
                    depends_on: Vec::new(),
                    derived_from: Vec::new(),
                    caused_by: Vec::new(),
                },
                now_ms(),
                Some(&ws),
                loc.workspace_root.as_deref(),
            )
            .unwrap();
        ids.push(out.card.card_id);
    }

    let tag = unique_tag();
    // 三组进程并发操作不相交集合，同时主进程不断读取以验证读路径并发安全。
    let c1 = spawn_worker(
        "archive_cards",
        &axon_root,
        &ws,
        1,
        0,
        temp.path(),
        &tag,
        Some(&ids[0..10]),
    );
    let c2 = spawn_worker(
        "forget_cards",
        &axon_root,
        &ws,
        2,
        0,
        temp.path(),
        &tag,
        Some(&ids[10..15]),
    );
    let c3 = spawn_worker(
        "revise_cards",
        &axon_root,
        &ws,
        3,
        0,
        temp.path(),
        &tag,
        Some(&ids[15..30]),
    );

    for _ in 0..50 {
        let _ = hub.list_timeline_filtered(TimelineQuery {
            kind: None,
            status: MemoryArchiveStatus::All,
            namespace_ref: Some(&loc.namespace_ref),
            visibility: MemoryVisibility::All,
            cursor: None,
            limit: 1_000,
            query_text: None,
        });
    }

    for mut c in [c1, c2, c3] {
        assert!(c.wait().unwrap().success());
    }

    // 用全新进程视角读取最终落盘结果。
    let fresh = MemoryHub::for_axon_root(axon_root.clone(), false, 1536);
    let lib = fresh.workspace_library_for_cwd(&ws).unwrap().0;
    lib.refresh_from_disk(true).unwrap();
    let active = lib.list_timeline(axon_memory::TimelineFilter {
        kind: None,
        status: MemoryArchiveStatus::Active,
        namespace_ref: Some(&loc.namespace_ref),
        visibility: MemoryVisibility::All,
        cursor: None,
        limit: 1000,
        query_text: None,
    });
    assert_eq!(
        active.len(),
        15,
        "30 张中 10 归档 + 5 遗忘后应恰好剩 15 张活跃卡（互不覆盖）"
    );

    // 修订集合 [15..30] 的内容必须全部生效。
    let mut revised_count = 0;
    for id in &ids[15..30] {
        if let Some(rec) = lib.record_by_id(*id, now_ms()) {
            assert!(
                rec.record
                    .source_trace
                    .as_ref()
                    .is_some_and(|t| t.summary.starts_with("修订后摘要")),
                "卡片 {id} 的修订内容被覆盖丢失"
            );
            revised_count += 1;
        }
    }
    assert_eq!(revised_count, 15);
    assert!(
        lib.record_by_id(ids[10], now_ms()).is_none(),
        "遗忘卡片不可再被读到"
    );
}
