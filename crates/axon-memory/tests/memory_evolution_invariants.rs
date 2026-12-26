//! 动态记忆演化、超低噪召回与关系自动联动不变量测试。

use std::sync::Arc;

use axon_domain::MemoryKind;
use axon_memory::embedding::MemoryVectorStore;
use axon_memory::index::tokenize::{extract_query_focus, informative_tokens, is_ascii_stopword};
use axon_memory::retrieval::{MemoryHybridQuery, MemoryHybridScope};
use axon_memory::storage::coactivation::{
    decay_and_prune_coactivations, load_coactivation_edges, record_coactivations,
};
use axon_memory::storage::media_store::catalog_media_bytes;
use axon_memory::{
    CardWriteDraft, LibraryRuntime, MemoryTurnContext, memory_turn_citation_report_with_summaries,
};

const NS: &str = "workspace:evo-test";
const NOW: u64 = 1_800_000_000_000;

fn base_draft(summary: &str, title: &str, tags: &[&str]) -> CardWriteDraft {
    CardWriteDraft {
        kind: MemoryKind::Knowledge,
        summary: summary.to_owned(),
        evidence: format!("evidence: {summary}"),
        title: Some(title.to_owned()),
        trigger_cue: Some("处理记忆演化与图谱联动时触发".to_owned()),
        anti_pattern: None,
        tags: tags.iter().map(|s| (*s).to_owned()).collect(),
        body: None,
        supersedes_ids: Vec::new(),
        confidence_bp: 9_000,
        importance_bp: 8_000,
        source_session: Some("evo-test".to_owned()),
        palace_anchor: false,
        palace_loci: Vec::new(),
        modality: None,
        depends_on: Vec::new(),
        derived_from: Vec::new(),
        caused_by: Vec::new(),
    }
}

fn open_lib() -> (axon_test_support::TestTempDir, Arc<LibraryRuntime>) {
    let temp = axon_test_support::test_temp_dir();
    let lib = LibraryRuntime::open(temp.path().join("lib"), false).unwrap();
    (temp, lib)
}

#[test]
fn tokenize_filters_ascii_stopwords_and_extracts_query_focus() {
    assert!(is_ascii_stopword("the"));
    assert!(is_ascii_stopword("with"));
    assert!(!is_ascii_stopword("ssh"));
    assert!(!is_ascii_stopword("error"));

    let info = informative_tokens("Please fix the ssh 443 error for github");
    assert!(info.contains(&"ssh".to_owned()));
    assert!(info.contains(&"443".to_owned()));
    assert!(info.contains(&"github".to_owned()));
    assert!(!info.contains(&"the".to_owned()));
    assert!(!info.contains(&"please".to_owned()));

    let raw = "排查网关超时\n```rust\nlet x = 1;\nerror: connection reset by peer\nlet y = 2;\n```\nat fn (foo.rs:12)\n0: 0xdeadbeef\n请给出修复方案";
    let focused = extract_query_focus(raw);
    assert!(focused.contains("排查网关超时"));
    assert!(focused.contains("connection reset by peer"));
    assert!(!focused.contains("let x = 1;"));
    assert!(!focused.contains("0xdeadbeef"));
}

#[test]
fn same_summary_merge_preserves_anchor_loci_and_graph_edges() {
    let (_temp, lib) = open_lib();
    let target = lib
        .write_card(
            base_draft("上游规范 base-spec", "上游", &["spec"]),
            NOW,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;
    let mut first = base_draft("部署门禁必须检查哈希", "部署门禁", &["deploy"]);
    first.palace_anchor = true;
    first.palace_loci = vec!["route:release#step1".to_owned()];
    first.depends_on = vec![target.uri.clone()];
    let c1 = lib
        .write_card(first, NOW + 1, None, NS, None, false)
        .unwrap()
        .card;

    // 第二次同摘要合并写入未传 anchor/loci/depends_on，不得清空旧值
    let second = base_draft("部署门禁必须检查哈希", "", &["ci"]);
    let merged = lib
        .write_card(second, NOW + 2, None, NS, None, false)
        .unwrap();
    assert!(merged.merged_existing);
    assert_eq!(merged.card.card_id, c1.card_id);
    assert!(
        merged.card.palace_anchor,
        "同摘要合并不得清空 palace_anchor"
    );
    assert!(
        merged
            .card
            .palace_loci
            .contains(&"route:release#step1".to_owned()),
        "同摘要合并不得清空 palace_loci"
    );
    assert!(
        merged.card.depends_on.contains(&target.uri),
        "同摘要合并不得清空 depends_on"
    );
    assert!(merged.card.tags.contains(&"deploy".to_owned()));
    assert!(merged.card.tags.contains(&"ci".to_owned()));
}

#[test]
fn supersedes_cascades_and_forget_prunes_dangling_edges() {
    let (_temp, lib) = open_lib();
    let old_a = lib
        .write_card(
            base_draft("旧接口 auth-v1 鉴权规则", "旧鉴权", &["auth"]),
            NOW,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;
    let mut b_draft = base_draft("网关依赖 auth 鉴权模块", "网关依赖", &["gateway"]);
    b_draft.depends_on = vec![old_a.uri.clone()];
    let b = lib
        .write_card(b_draft, NOW + 1, None, NS, None, false)
        .unwrap()
        .card;

    // A' 替代 A -> B.depends_on 自动迁移至 A'
    let mut a2_draft = base_draft("新接口 auth-v2 鉴权规则", "新鉴权", &["auth"]);
    a2_draft.supersedes_ids = vec![old_a.card_id];
    let new_a = lib
        .write_card(a2_draft, NOW + 2, None, NS, None, false)
        .unwrap()
        .card;

    let b_after_sup = lib
        .snapshot()
        .find_by_id(b.card_id)
        .map(|(c, _)| c.clone())
        .unwrap();
    assert!(
        b_after_sup.depends_on.contains(&new_a.uri),
        "supersedes 后下游 B 应自动重定向到新卡 A'"
    );
    assert!(
        !b_after_sup.depends_on.contains(&old_a.uri),
        "supersedes 后下游 B 不应再指向旧卡 A"
    );
    assert!(b_after_sup.evidence.contains("[关联迁移]"));

    // 遗忘 A' -> B.depends_on 自动清理悬空引用
    lib.forget_card(new_a.card_id, NOW + 3).unwrap();
    let b_after_forget = lib
        .snapshot()
        .find_by_id(b.card_id)
        .map(|(c, _)| c.clone())
        .unwrap();
    assert!(
        b_after_forget.depends_on.is_empty(),
        "forget 后下游 B 的悬空引用应被清理"
    );
}

#[test]
fn coactivation_persists_and_evolve_graph_links_orphans_and_promotes_pairs() {
    let (_temp, lib) = open_lib();
    let vs = MemoryVectorStore::default();
    let c1 = lib
        .write_card(
            base_draft("共享协议 grpc timeout retry 配置规范", "协议超时", &["net"]),
            NOW,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;
    let c2 = lib
        .write_card(
            base_draft("共享协议 grpc timeout retry 重试策略", "协议重试", &["net"]),
            NOW + 1,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;
    let c3 = lib
        .write_card(
            base_draft("完全无关的数据库备份流程说明", "备份流程", &["db"]),
            NOW + 2,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;

    // 连续 5 次共现记录 (c1, c3)
    for i in 0..5 {
        let _ = record_coactivations(&lib.library_root, &[c1.card_id, c3.card_id], NOW + i);
    }
    assert_eq!(load_coactivation_edges(&lib.library_root, 5).len(), 1);

    let report = lib.evolve_graph(NOW + 100, &vs, false).unwrap();
    assert!(report.links_added >= 1, "孤岛相似卡应自动补边: {report:?}");
    assert!(
        report.coactivation_promoted >= 1,
        "高频共现对应晋升为永久边: {report:?}"
    );

    let pruned =
        decay_and_prune_coactivations(&lib.library_root, NOW + 40 * 86_400_000, 30 * 86_400_000)
            .unwrap();
    assert_eq!(pruned, 0, "count >= 3 的强共现边不应被冷清理");

    let _ = lib.compact_now(true);
    let q = MemoryHybridQuery {
        query_text: "备份流程".to_owned(),
        query_embedding: None,
        scope: Some(MemoryHybridScope {
            user_ref: None,
            namespace_ref: NS.to_owned(),
        }),
        kinds: None,
        time_range: None,
        limit: 10,
        max_tokens: None,
        modality: None,
        now_ms: NOW + 100,
    };
    let hits = lib.search(&q, None, &vs);
    assert!(hits.iter().any(|h| h.record.record.id.0 == c3.card_id));
    assert!(
        hits.iter().any(|h| h.record.record.id.0 == c1.card_id),
        "晋升后的永久边应能扩散召回关联卡 c1"
    );
    let _ = c2;
}

#[test]
fn implicit_adoption_and_multimodal_keyword_catalog_work() {
    let ctx = MemoryTurnContext {
        surface: "cli_run".to_owned(),
        recalled_hits: vec![axon_memory::MemoryTurnHit {
            memory_id: 42,
            content_ref: "mem://w/evo/42".to_owned(),
        }],
        injected_hits: vec![axon_memory::MemoryTurnHit {
            memory_id: 42,
            content_ref: "mem://w/evo/42".to_owned(),
        }],
    };
    let summaries = vec![(
        "mem://w/evo/42".to_owned(),
        "github push ssh 443 proxy fallback".to_owned(),
    )];
    let report = memory_turn_citation_report_with_summaries(
        &ctx,
        "建议切换 github ssh 443 proxy 走隧道推送",
        "建议切换 github ssh 443 proxy 走隧道推送",
        &summaries,
    );
    assert!(
        report.cited_hit_refs.is_empty(),
        "隐式采纳不伪造显式 citation"
    );
    assert!(
        report
            .adopted_hit_refs
            .contains(&"mem://w/evo/42".to_owned()),
        "覆盖率达标时应计入隐式 adopted_hit_refs"
    );

    let md = b"# Deploy Guide\nUse cargo build release lockfile and verify sha256\n";
    let cat = catalog_media_bytes(md, "md");
    assert_eq!(cat.modality, "document");
    assert!(cat.keywords.iter().any(|k| k == "cargo" || k == "deploy"));
}

#[test]
fn idf_coverage_gate_blocks_ubiquitous_noise_in_large_library() {
    let (_temp, lib) = open_lib();
    let vs = MemoryVectorStore::default();
    for i in 0..20 {
        lib.write_card(
            base_draft(
                &format!("通用规则 item{i} 规范文档说明"),
                &format!("通用规则{i}"),
                &["rule"],
            ),
            NOW + i,
            None,
            NS,
            None,
            false,
        )
        .unwrap();
    }
    let _ = lib.compact_now(true);
    let q = MemoryHybridQuery {
        query_text: "通用规则 量子计算 卫星遥感 火星探测器".to_owned(),
        query_embedding: None,
        scope: Some(MemoryHybridScope {
            user_ref: None,
            namespace_ref: NS.to_owned(),
        }),
        kinds: None,
        time_range: None,
        limit: 10,
        max_tokens: None,
        modality: None,
        now_ms: NOW + 100,
    };
    let hits = lib.search(&q, None, &vs);
    assert!(
        hits.is_empty(),
        "仅命中高频泛词且 IDF 覆盖度过低的无关长查询应被拦截，实际 {} 条",
        hits.len()
    );
}

#[test]
fn polarity_contradiction_detects_opposite_rules_and_secret_guard_works() {
    let (_temp, lib) = open_lib();
    let vs = MemoryVectorStore::default();
    lib.write_card(
        base_draft(
            "生产环境必须开启结构化日志审计追踪",
            "日志审计规范",
            &["logging"],
        ),
        NOW,
        None,
        NS,
        None,
        false,
    )
    .unwrap();
    let conflict = lib.find_polarity_contradiction(
        NS,
        MemoryKind::Knowledge,
        "日志审计规范",
        "生产环境禁止开启结构化日志审计追踪",
        None,
        &vs,
    );
    assert!(conflict.is_some(), "同主题相反极性规则必须被检测");
    assert_eq!(lib.count_unresolved_contradictions(), 0);

    let fake_sk = format!("{}{}", "sk-", "1234567890abcdefghij");
    assert!(axon_memory::contains_secret_material(&fake_sk));
    assert!(!axon_memory::contains_secret_material("normal card text"));
}

#[test]
fn no_index_fallback_keeps_route_and_2hop_graph_parity() {
    let (_temp, lib) = open_lib();
    let vs = MemoryVectorStore::default();
    let c = lib
        .write_card(
            base_draft("底层存储 nodec_fallback 协议", "节点C", &["proto"]),
            NOW,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;
    let mut b_draft = base_draft("中间服务 nodeb_fallback 封装", "节点B", &["svc"]);
    b_draft.depends_on = vec![c.uri.clone()];
    let b = lib
        .write_card(b_draft, NOW + 1, None, NS, None, false)
        .unwrap()
        .card;
    let mut a_draft = base_draft("顶层网关 nodea_fallback 入口", "节点A", &["gw"]);
    a_draft.depends_on = vec![b.uri.clone()];
    let a = lib
        .write_card(a_draft, NOW + 2, None, NS, None, false)
        .unwrap()
        .card;

    // 刻意不建侧车（纯内存回退检索）
    let _ = std::fs::remove_dir_all(lib.library_root.join(".index"));
    let q = MemoryHybridQuery {
        query_text: "nodea_fallback".to_owned(),
        query_embedding: None,
        scope: Some(MemoryHybridScope {
            user_ref: None,
            namespace_ref: NS.to_owned(),
        }),
        kinds: None,
        time_range: None,
        limit: 10,
        max_tokens: None,
        modality: None,
        now_ms: NOW + 10,
    };
    let hits = lib.search(&q, None, &vs);
    let ids: Vec<u64> = hits.iter().map(|h| h.record.record.id.0).collect();
    assert!(ids.contains(&a.card_id));
    assert!(ids.contains(&b.card_id), "无侧车回退应支持 1 跳图谱扩散");
    assert!(ids.contains(&c.card_id), "无侧车回退应支持 2 跳图谱扩散");
}

#[test]
fn query_intent_and_auto_tag_extraction_work() {
    use axon_memory::{QueryIntent, detect_query_intent};
    assert_eq!(
        detect_query_intent("ssh push 报错 failed"),
        QueryIntent::DebugFix
    );
    assert_eq!(
        detect_query_intent("如何部署发布 release"),
        QueryIntent::Procedure
    );
    assert_eq!(
        detect_query_intent("我偏好简洁输出规则"),
        QueryIntent::Preference
    );

    let (_temp, lib) = open_lib();
    let card = lib
        .write_card(
            base_draft("使用 cargo release 构建并核验哈希", "构建核验", &[]),
            NOW,
            None,
            NS,
            None,
            false,
        )
        .unwrap()
        .card;
    assert!(
        !card.tags.is_empty(),
        "空 tags 写入应自动提取默认高信息标签"
    );
}
