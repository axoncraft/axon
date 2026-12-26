//! 侧车并发压测：8 读 + 4 写 + 归档/遗忘 + 后台压实同时跑，断言无死锁、无丢失、无重复与干净召回。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axon_domain::MemoryKind;
use axon_memory::{
    CardWriteDraft, MemoryArchiveStatus, MemoryHub, MemoryHybridQuery, MemoryHybridScope,
    MemoryVisibility, personal_memory_namespace,
};

#[test]
fn concurrent_search_write_archive_and_compaction_stay_consistent() {
    let dir = tempfile::tempdir().unwrap();
    let axon_root = dir.path().join("axon-home");
    let hub = MemoryHub::for_axon_root(axon_root.clone(), false, 384);
    let ns = personal_memory_namespace("conc-owner");
    let scope = MemoryHybridScope {
        user_ref: Some("conc-owner".to_owned()),
        namespace_ref: ns.clone(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();

    // 预写 120 张基线卡
    let mut initial_ids = Vec::new();
    for i in 0..120_usize {
        let t = i % 12;
        let out = hub
            .write_card_for_scope(
                MemoryKind::Preference,
                &scope,
                sample_draft(&format!("基线偏好 seedtag{t} item{i}")),
                1_800_000_000_000 + i as u64,
                Some(Path::new("E:/conc-ws")),
                Some(Path::new("E:/conc-ws")),
            )
            .unwrap();
        initial_ids.push(out.card.card_id);
    }
    let lib = hub.personal_library().unwrap();
    assert!(lib.compact_now(true).unwrap());

    // 8 个读线程
    for r in 0..8_usize {
        let hub = Arc::clone(&hub);
        let stop = Arc::clone(&stop);
        let ns_reader = ns.clone();
        let config = axon_config::AxonConfig::default();
        handles.push(std::thread::spawn(move || {
            let scopes = vec![MemoryHybridScope {
                user_ref: Some("conc-owner".to_owned()),
                namespace_ref: personal_memory_namespace("conc-owner"),
            }];
            while !stop.load(Ordering::Relaxed) {
                let (hits, _, _) = hub.search_scopes(
                    &config,
                    &format!("seedtag{}", r % 12),
                    &[],
                    30,
                    axon_memory::now_unix_ms(),
                    Duration::from_millis(10),
                    &scopes,
                    None,
                    None,
                );
                let mut seen = HashSet::new();
                for h in hits {
                    assert!(
                        seen.insert(h.record.record.id.0),
                        "并发检索出现重复 card_id"
                    );
                    assert!(!h.record.superseded, "并发检索返回已替代卡");
                }
                let listed = hub.list_timeline(
                    None,
                    MemoryArchiveStatus::Active,
                    Some(&ns_reader),
                    MemoryVisibility::All,
                    None,
                    2_000,
                    None,
                );
                let mut listed_ids = HashSet::new();
                for rec in listed {
                    assert!(listed_ids.insert(rec.record.id.0), "时间线出现重复 card_id");
                }
            }
        }));
    }

    // 4 个写线程（写新卡 + 归档部分新卡）
    let mut writer_handles = Vec::new();
    let written_ids = Arc::new(std::sync::Mutex::new(Vec::<(u64, String, bool)>::new()));
    for w in 0..4_usize {
        let hub = Arc::clone(&hub);
        let plib = hub.personal_library().unwrap();
        let scope = scope.clone();
        let stop = Arc::clone(&stop);
        let written_ids = Arc::clone(&written_ids);
        writer_handles.push(std::thread::spawn(move || {
            let mut seq = 0_usize;
            while !stop.load(Ordering::Relaxed) {
                let uniq = format!("w{w}-s{seq}-{}", axon_memory::now_unix_ms());
                let out = hub.write_card_for_scope(
                    MemoryKind::Preference,
                    &scope,
                    sample_draft(&format!("并发写入 concwritetag {uniq}")),
                    axon_memory::now_unix_ms(),
                    Some(Path::new("E:/conc-ws")),
                    Some(Path::new("E:/conc-ws")),
                );
                if let Ok(out) = out {
                    let to_archive = seq.is_multiple_of(7);
                    if to_archive {
                        let _ =
                            plib.set_archived(out.card.card_id, true, axon_memory::now_unix_ms());
                    }
                    written_ids.lock().unwrap().push((
                        out.card.card_id,
                        out.card.uri.clone(),
                        to_archive,
                    ));
                }
                seq += 1;
            }
        }));
    }

    // 后台持续压实（用独立库句柄压，因为 lib 的 compact 与写锁解耦）
    let hub_c = Arc::clone(&hub);
    let stop_c = Arc::clone(&stop);
    let compactor = std::thread::spawn(move || {
        let lib_c = hub_c.personal_library().unwrap();
        while !stop_c.load(Ordering::Relaxed) {
            let _ = lib_c.compact_now(false);
            std::thread::sleep(Duration::from_millis(40));
        }
    });

    std::thread::sleep(Duration::from_millis(2_500));
    stop.store(true, Ordering::Release);
    for h in handles {
        h.join().unwrap();
    }
    for h in writer_handles {
        h.join().unwrap();
    }
    compactor.join().unwrap();

    let lib = hub.personal_library().unwrap();
    assert!(lib.compact_now(true).unwrap());
    assert_eq!(lib.verify_sidecar(), (1, 0));
    let snap = lib.snapshot();
    let written = written_ids.lock().unwrap();
    assert!(!written.is_empty(), "压测期间写入线程至少写入若干卡片");
    let mut unique_uris = HashSet::new();
    let mut archived_uris = HashSet::new();
    for (_, uri, is_arch) in written.iter() {
        unique_uris.insert(uri.clone());
        assert!(
            snap.find_by_uri(uri).is_some(),
            "已写入 URI 在最终库快照中丢失: {uri}"
        );
        assert!(lib.record_by_uri(uri, axon_memory::now_unix_ms()).is_some());
        if *is_arch {
            archived_uris.insert(uri.clone());
        }
    }
    assert_eq!(
        unique_uris.len(),
        written.len(),
        "每次写入应生成独立 URI（无重复写合并误判）"
    );
    // 归档卡绝不可被 search 命中
    for uri in &archived_uris {
        if let Some((card, _)) = snap.find_by_uri(uri) {
            let hits = lib.search(
                &MemoryHybridQuery {
                    query_text: card.summary.clone(),
                    query_embedding: None,
                    limit: 200,
                    now_ms: axon_memory::now_unix_ms(),
                    scope: None,
                    kinds: None,
                    time_range: None,
                    max_tokens: None,
                    modality: None,
                },
                None,
                hub.vector_store(),
            );
            assert!(
                hits.iter().all(|h| h.record.uri != *uri),
                "已归档卡片仍被 search 召回: {uri}"
            );
        }
    }
    let _ = initial_ids;
}

fn sample_draft(summary: &str) -> CardWriteDraft {
    CardWriteDraft {
        kind: MemoryKind::Preference,
        summary: summary.to_owned(),
        evidence: format!("evidence {summary}"),
        title: None,
        trigger_cue: Some("并发压测触发".to_owned()),
        anti_pattern: None,
        tags: vec!["conc".to_owned()],
        body: None,
        supersedes_ids: Vec::new(),
        confidence_bp: 8_000,
        importance_bp: 8_000,
        source_session: None,
        palace_anchor: false,
        palace_loci: Vec::new(),
        modality: None,
        depends_on: Vec::new(),
        derived_from: Vec::new(),
        caused_by: Vec::new(),
    }
}
