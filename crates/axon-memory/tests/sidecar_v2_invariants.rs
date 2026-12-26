//! 侧车 v2 不变量测试：反向 CSR 扩散、xxh3 字节翻转检出、删 `.index/` 后 WAL 统计无损无双计。

use axon_domain::MemoryKind;
use axon_memory::{
    CardWriteDraft, LibraryRuntime, MemoryHybridQuery, MemoryHybridScope, global_stats,
};

fn make_draft(
    kind: MemoryKind,
    summary: &str,
    tags: Vec<String>,
    depends_on: Vec<String>,
) -> CardWriteDraft {
    CardWriteDraft {
        kind,
        summary: summary.to_owned(),
        evidence: format!("evidence: {summary}"),
        title: Some(summary.chars().take(24).collect()),
        trigger_cue: Some("排查相关问题时触发".to_owned()),
        anti_pattern: None,
        tags,
        body: None,
        supersedes_ids: Vec::new(),
        confidence_bp: 8_500,
        importance_bp: 8_000,
        source_session: Some("v2-test".to_owned()),
        palace_anchor: false,
        palace_loci: Vec::new(),
        modality: None,
        depends_on,
        derived_from: Vec::new(),
        caused_by: Vec::new(),
    }
}

#[test]
fn bidirectional_csr_discovers_dependent_card_via_reverse_edge() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root, false).unwrap();
    let vs = axon_memory::embedding::MemoryVectorStore::default();
    let ts = 1_795_000_000_000_u64;

    let card_a = lib
        .write_card(
            make_draft(
                MemoryKind::Knowledge,
                "基础锚点 alphaanchorv2 规范",
                vec![],
                vec![],
            ),
            ts,
            None,
            "workspace:csr-test",
            None,
            false,
        )
        .unwrap();
    let card_b = lib
        .write_card(
            make_draft(
                MemoryKind::Knowledge,
                "下游依赖 betadepv2 指南",
                vec![],
                vec![card_a.card.uri.clone()],
            ),
            ts + 1_000,
            None,
            "workspace:csr-test",
            None,
            false,
        )
        .unwrap();
    assert!(lib.compact_now(true).unwrap());

    let hits = lib.search(
        &MemoryHybridQuery {
            query_text: "alphaanchorv2".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 2_000,
            scope: Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: "workspace:csr-test".to_owned(),
            }),
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        hits.iter()
            .any(|h| h.record.record.id.0 == card_a.card.card_id),
        "应直接命中 card A"
    );
    assert!(
        hits.iter()
            .any(|h| h.record.record.id.0 == card_b.card.card_id),
        "应通过反向 CSR 入边扩散命中依赖 card A 的 card B"
    );
}

#[test]
fn verify_sidecar_detects_single_byte_flip() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    let ts = 1_795_000_000_000_u64;
    let _ = lib
        .write_card(
            make_draft(MemoryKind::Knowledge, "校验测试卡", vec![], vec![]),
            ts,
            None,
            "workspace:tamper-test",
            None,
            false,
        )
        .unwrap();
    assert!(lib.compact_now(true).unwrap());
    assert_eq!(lib.verify_sidecar(), (1, 0));

    let current = std::fs::read_to_string(lib_root.join(".index").join("CURRENT")).unwrap();
    let gen_name = current.split_whitespace().next().unwrap();
    let tamper_dir = tempfile::tempdir().unwrap();
    let tamper_gen = tamper_dir.path().join(".index").join(gen_name);
    std::fs::create_dir_all(&tamper_gen).unwrap();
    for entry in std::fs::read_dir(lib_root.join(".index").join(gen_name)).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), tamper_gen.join(entry.file_name())).unwrap();
    }
    std::fs::copy(
        lib_root.join(".index").join("CURRENT"),
        tamper_dir.path().join(".index").join("CURRENT"),
    )
    .unwrap();
    let sq8_path = tamper_gen.join("vectors_sq8.bin");
    let mut bytes = std::fs::read(&sq8_path).unwrap();
    bytes[63] ^= 0xFF;
    std::fs::write(&sq8_path, &bytes).unwrap();
    assert!(
        axon_memory::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current_verified(
            tamper_dir.path()
        )
        .is_err(),
        "字节翻转后 open_from_current_verified 必须检出损坏"
    );
}

#[test]
fn stats_snapshot_survives_index_wipe_without_double_counting() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    let ts = 1_795_000_000_000_u64;
    let card = lib
        .write_card(
            make_draft(MemoryKind::Knowledge, "统计快照持久化卡", vec![], vec![]),
            ts,
            None,
            "workspace:stats-test",
            None,
            false,
        )
        .unwrap();
    let cid = card.card.card_id;
    global_stats()
        .apply_feedback_delta_with_scores(&lib_root, cid, 2, 1, 300, -100, ts + 1_000)
        .unwrap();
    assert!(lib.compact_now(true).unwrap());

    // 模拟删除整个 .index/ 目录，并追加一条新反馈后再重建
    std::fs::remove_dir_all(lib_root.join(".index")).unwrap();
    global_stats()
        .apply_feedback_delta_with_scores(&lib_root, cid, 1, 0, 100, 0, ts + 2_000)
        .unwrap();
    let rebuilt = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    assert!(rebuilt.compact_now(true).unwrap());

    let snap =
        axon_memory::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current(&lib_root)
            .unwrap()
            .expect("应存在重建后的侧车");
    let row = snap.row_for_card_id(cid).expect("应包含目标卡片");
    let st = snap.stats_row(row);
    assert_eq!(st.useful_count, 3, "不得丢失也不得重复累计 useful_count");
    assert_eq!(st.fail_count, 1, "不得丢失也不得重复累计 fail_count");
    assert_eq!(st.confidence_offset_bp, 400);
    assert_eq!(st.importance_offset_bp, -100);
}

#[test]
fn disputed_flag_demotes_low_confidence_non_anchor_card() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    let vs = axon_memory::embedding::MemoryVectorStore::default();
    let ts = 1_795_000_000_000_u64;

    let normal = lib
        .write_card(
            make_draft(
                MemoryKind::Knowledge,
                "置信度对比 disputedtokv3 规则",
                vec![],
                vec![],
            ),
            ts,
            None,
            "workspace:dispute-test",
            None,
            false,
        )
        .unwrap();
    let low = lib
        .write_card(
            make_draft(
                MemoryKind::Knowledge,
                "置信度对比 disputedtokv3 争议规则",
                vec![],
                vec![],
            ),
            ts + 1_000,
            None,
            "workspace:dispute-test",
            None,
            false,
        )
        .unwrap();
    // 8500 - 5500 = 3000 < 4000 => 置 FLAG_DISPUTED
    global_stats()
        .apply_feedback_delta_with_scores(&lib_root, low.card.card_id, 0, 2, -5_500, 0, ts + 2_000)
        .unwrap();
    assert!(lib.compact_now(true).unwrap());

    let snap =
        axon_memory::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current(&lib_root)
            .unwrap()
            .unwrap();
    let low_row = snap.row_for_card_id(low.card.card_id).unwrap();
    assert!(snap.disputed_bits.contains(low_row));
    assert_ne!(
        snap.hot_meta(low_row).flags & axon_memory_mmap::layout::FLAG_DISPUTED,
        0
    );

    let hits = lib.search(
        &MemoryHybridQuery {
            query_text: "disputedtokv3".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 3_000,
            scope: Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: "workspace:dispute-test".to_owned(),
            }),
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert_eq!(hits[0].record.record.id.0, normal.card.card_id);
    let low_hit = hits
        .iter()
        .find(|h| h.record.record.id.0 == low.card.card_id)
        .unwrap();
    assert!(low_hit.record.disputed);
}

#[test]
fn modality_bitmap_filter_and_pure_mmap_lookups() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    let vs = axon_memory::embedding::MemoryVectorStore::default();
    let ts = 1_795_000_000_000_u64;

    let mut img_draft = make_draft(
        MemoryKind::Knowledge,
        "架构拓扑 modfiltertokv3 图片",
        vec!["arch".to_owned()],
        vec![],
    );
    img_draft.modality = Some("image".to_owned());
    let img = lib
        .write_card(img_draft, ts, None, "workspace:mod-test", None, false)
        .unwrap();
    let _txt = lib
        .write_card(
            make_draft(
                MemoryKind::Knowledge,
                "架构说明 modfiltertokv3 文本",
                vec!["arch".to_owned()],
                vec![],
            ),
            ts + 1_000,
            None,
            "workspace:mod-test",
            None,
            false,
        )
        .unwrap();
    assert!(lib.compact_now(true).unwrap());

    let snap =
        axon_memory::retrieval::sidecar_snapshot::IndexSnapshot::open_from_current(&lib_root)
            .unwrap()
            .unwrap();
    assert_eq!(
        snap.row_for_uri(&img.card.uri),
        snap.row_for_card_id(img.card.card_id)
    );
    assert!(snap.tag_bitmap("arch").is_some_and(|bm| bm.len() == 2));

    let hits = lib.search(
        &MemoryHybridQuery {
            query_text: "modfiltertokv3".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 2_000,
            scope: Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: "workspace:mod-test".to_owned(),
            }),
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: Some("image".to_owned()),
        },
        None,
        &vs,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].record.record.id.0, img.card.card_id);
}

#[test]
fn palace_routes_boost_matching_loci_card() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    std::fs::create_dir_all(lib_root.join("palace")).unwrap();
    std::fs::write(
        lib_root.join("palace").join("routes.md"),
        "## route:code-review\nkeywords: 代码审查, review\n- route:code-review#step1: 检查错误边界\n",
    )
    .unwrap();
    let lib = LibraryRuntime::open(lib_root, false).unwrap();
    let vs = axon_memory::embedding::MemoryVectorStore::default();
    let ts = 1_795_000_000_000_u64;

    let mut loci_draft = make_draft(
        MemoryKind::Procedure,
        "代码审查清单 routetokv3 规范",
        vec![],
        vec![],
    );
    loci_draft.palace_loci = vec!["route:code-review#step1".to_owned()];
    let loci_card = lib
        .write_card(loci_draft, ts, None, "workspace:route-test", None, false)
        .unwrap();
    let _plain = lib
        .write_card(
            make_draft(
                MemoryKind::Procedure,
                "代码审查清单 routetokv3 普通",
                vec![],
                vec![],
            ),
            ts,
            None,
            "workspace:route-test",
            None,
            false,
        )
        .unwrap();
    assert!(lib.compact_now(true).unwrap());

    let hits = lib.search(
        &MemoryHybridQuery {
            query_text: "代码审查 routetokv3".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 2_000,
            scope: Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: "workspace:route-test".to_owned(),
            }),
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert_eq!(hits[0].record.record.id.0, loci_card.card.card_id);
}
