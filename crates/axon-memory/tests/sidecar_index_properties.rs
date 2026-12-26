//! mmap 侧车索引性质测试（5000 随机卡 x 1000 查询，含写入/归档/删除/压实交错与 `.index` 全删自愈）。

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use axon_domain::MemoryKind;
use axon_memory::{
    CardWriteDraft, LibraryRuntime, MEMORY_GLOBAL_NAMESPACE_REF, MemoryHybridQuery,
    MemoryHybridScope, estimate_l1_tokens,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn draft(kind: MemoryKind, summary: String, tags: Vec<String>, anchor: bool) -> CardWriteDraft {
    CardWriteDraft {
        kind,
        evidence: format!("证据引用 {summary}"),
        title: Some(summary.chars().take(24).collect()),
        trigger_cue: Some("处理相关问题时触发".to_owned()),
        anti_pattern: None,
        tags,
        body: Some(format!("补充细节说明：{summary} 的实现边界与约束条件。")),
        summary,
        supersedes_ids: Vec::new(),
        confidence_bp: 8_000,
        importance_bp: 8_500,
        source_session: Some("prop-test".to_owned()),
        palace_anchor: anchor,
        palace_loci: Vec::new(),
        modality: None,
        depends_on: Vec::new(),
        derived_from: Vec::new(),
        caused_by: Vec::new(),
    }
}

fn kind_dir(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Profile => "profile",
        MemoryKind::Preference => "preference",
        MemoryKind::Experience => "experience",
        MemoryKind::Knowledge => "knowledge",
        MemoryKind::Procedure => "procedure",
    }
}

fn write_md_direct(
    root: &Path,
    id: u64,
    kind: MemoryKind,
    summary: &str,
    tags: &[String],
    anchor: bool,
    ts: u64,
    ns: &str,
) -> String {
    let dir = root.join("cards").join(kind_dir(kind));
    std::fs::create_dir_all(&dir).unwrap();
    let uri = format!("mem://w/prop-{id}/{id}");
    let tags_yaml = tags
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let title: String = summary.chars().take(24).collect();
    let raw = format!(
        "---\ncard_id: \"{id}\"\nuri: \"{uri}\"\nsummary: \"{summary}\"\nkind: {kind_str}\nnamespace_ref: \"{ns}\"\ncreated_at_ms: {ts}\nupdated_at_ms: {ts}\ntitle: \"{title}\"\ntrigger_cue: \"当处理 {topic} 相关问题时触发\"\ntags: [{tags_yaml}]\npalace_anchor: {anchor}\nconfidence_bp: 8000\nimportance_bp: 8500\n---\n\n<!-- embedding-status: disabled -->\n\n{summary}\n\n## 证据\n\n证据引用 {summary}\n",
        kind_str = kind.as_str(),
        topic = summary,
    );
    std::fs::write(dir.join(format!("card-{id}.md")), raw).unwrap();
    uri
}

fn archive_md_direct(root: &Path, id: u64, ts: u64) {
    // 先在全部子目录里找到该 id 对应的文件（测试 ID 落在 experience/knowledge/procedure 之一）。
    for sub in ["experience", "knowledge", "procedure"] {
        let p = root.join("cards").join(sub).join(format!("card-{id}.md"));
        if let Ok(raw) = std::fs::read_to_string(&p) {
            let mut updated = raw;
            if !updated.contains("archived:") {
                updated = updated.replace("palace_anchor:", "archived: true\npalace_anchor:");
            }
            updated = updated.replace(
                &format!("updated_at_ms: {}", ts - (id - 10_000) * 1_000),
                &format!("updated_at_ms: {ts}"),
            );
            std::fs::write(&p, updated).unwrap();
            return;
        }
    }
}

fn hit_l1_tokens(h: &axon_memory::MemoryHybridHit) -> usize {
    let summary = h
        .record
        .record
        .source_trace
        .as_ref()
        .map_or("", |t| t.summary.as_str());
    estimate_l1_tokens(&format!(
        "[{}] {}\n{}",
        h.record.memory_kind.as_str(),
        h.record.title.as_deref().unwrap_or(summary),
        summary
    )) as usize
}

fn assert_clean_and_budget(
    hits: &[axon_memory::MemoryHybridHit],
    query: &MemoryHybridQuery,
    forbidden_ids: &HashSet<u64>,
) {
    let mut seen = HashSet::new();
    for h in hits {
        let id = h.record.record.id.0;
        assert!(seen.insert(id), "检索结果出现重复 card_id={id}");
        assert!(
            !forbidden_ids.contains(&id),
            "检索返回了已归档/替代/删除卡片 id={id}"
        );
        assert!(
            h.record.archived_at_ms.is_none(),
            "返回了已归档卡片 id={id}"
        );
        assert!(!h.record.superseded, "返回了已被替代卡片 id={id}");
        if let Some(kinds) = &query.kinds {
            assert!(kinds.contains(&h.record.memory_kind), "kind 过滤失效");
        }
        if let Some((s, e)) = query.time_range {
            let ts = h.record.updated_at_ms as i64;
            assert!(
                ts >= s && ts <= e,
                "time_range 过滤失效 ts={ts} range={s}..{e}"
            );
        }
        if let Some(sc) = &query.scope {
            let ns = sc.namespace_ref.trim();
            if ns == MEMORY_GLOBAL_NAMESPACE_REF {
                assert!(
                    axon_memory::is_personal_kind(h.record.memory_kind),
                    "personal 作用域混入非个人卡"
                );
            } else if !ns.is_empty() {
                assert_eq!(
                    h.record.namespace_ref.as_deref(),
                    Some(ns),
                    "namespace 过滤失效"
                );
            }
        }
    }
    if let Some(budget) = query.max_tokens {
        let total: usize = hits.iter().map(hit_l1_tokens).sum();
        assert!(total <= budget, "Token 背包超预算: {total} > {budget}");
    } else {
        assert!(hits.len() <= query.limit, "未按 limit 截断");
    }
}

#[test]
fn write_and_forget_immediate_visibility_with_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root, false).unwrap();
    let vs = axon_memory::embedding::MemoryVectorStore::default();
    let out = lib
        .write_card(
            draft(
                MemoryKind::Knowledge,
                "断电重启恢复索引 akx-tag".to_owned(),
                vec![],
                false,
            ),
            1_790_000_000_000,
            None,
            "workspace:prop-bench",
            None,
            false,
        )
        .unwrap();
    // 先压实一次建立侧车，再写第二张未压实卡
    assert!(lib.compact_now(true).unwrap());
    let out2 = lib
        .write_card(
            draft(
                MemoryKind::Knowledge,
                "第二张未压实 overlay akx-overlay2".to_owned(),
                vec![],
                false,
            ),
            1_790_000_001_000,
            None,
            "workspace:prop-bench",
            None,
            false,
        )
        .unwrap();
    for (id, term) in [
        (out.card.card_id, "akx-tag"),
        (out2.card.card_id, "akx-overlay2"),
    ] {
        let hits = lib.search(
            &MemoryHybridQuery {
                query_text: term.to_owned(),
                query_embedding: None,
                limit: 10,
                now_ms: 1_790_000_002_000,
                scope: None,
                kinds: None,
                time_range: None,
                max_tokens: None,
                modality: None,
            },
            None,
            &vs,
        );
        assert!(
            hits.iter().any(|h| h.record.record.id.0 == id),
            "写完即可搜: {term}"
        );
    }
    lib.set_archived(out2.card.card_id, true, 1_790_000_003_000)
        .unwrap();
    let hits_arch = lib.search(
        &MemoryHybridQuery {
            query_text: "akx-overlay2".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: 1_790_000_004_000,
            scope: None,
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        hits_arch
            .iter()
            .all(|h| h.record.record.id.0 != out2.card.card_id),
        "归档立即不可见"
    );
    lib.forget_card(out.card.card_id, 1_790_000_005_000)
        .unwrap();
    let hits_forgot = lib.search(
        &MemoryHybridQuery {
            query_text: "akx-tag".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: 1_790_000_006_000,
            scope: None,
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        hits_forgot
            .iter()
            .all(|h| h.record.record.id.0 != out.card.card_id),
        "遗忘立即不可见"
    );
}

#[test]
fn sidecar_5000_cards_1000_queries_invariants_and_self_heal() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let vec_store = axon_memory::embedding::MemoryVectorStore::default();

    let mut rng = Rng(0x2026_1225_1234_5678);
    let topics = [
        "SSH 端口转发超时排查",
        "PostgreSQL 慢查询索引优化",
        "Redis 缓存雪崩熔断",
        "Kafka 消息积压扩容",
        "Rust 生命周期并发安全",
        "Windows NTFS 原子重命名",
        "Linux io_uring 高并发网络",
        "Java 虚拟线程线程池隔离",
        "Kubernetes Pod 驱逐抖动",
        "向量量化 SQ8 点积内核",
        "token 预算贪心背包算法",
        "git rebase 冲突最小化策略",
    ];
    let kinds = [
        MemoryKind::Experience,
        MemoryKind::Knowledge,
        MemoryKind::Procedure,
    ];
    let base_ts = 1_790_000_000_000_u64;
    for i in 0..5_000_usize {
        let topic = topics[i % topics.len()];
        let tag = format!("topic{}", i % topics.len());
        let kind = kinds[i % kinds.len()];
        let summary = format!("{topic} 案例编号 prop{i} 调优参数 param{}", i % 97);
        write_md_direct(
            &lib_root,
            10_000 + i as u64,
            kind,
            &summary,
            &[tag, "bench".to_owned()],
            i % 97 == 0,
            base_ts + (i as u64) * 1_000,
            "workspace:prop-bench",
        );
    }
    let lib = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    assert!(lib.compact_now(true).unwrap());
    assert_eq!(lib.verify_sidecar(), (1, 0));

    // 直接往磁盘写新卡（不压实，留在 overlay）+ 外部修改已有卡 + 外部删除，一次性触发增量刷新
    let mut all_ids: Vec<u64> = (0..5_000_usize).map(|i| 10_000 + i as u64).collect();
    for i in 0..40_usize {
        let topic = topics[i % topics.len()];
        write_md_direct(
            &lib_root,
            90_000 + i as u64,
            MemoryKind::Knowledge,
            &format!("{topic} overlay新增 axonoverlay{i}"),
            &["overlay".to_owned()],
            i == 0,
            base_ts + 9_000_000 + i as u64,
            "workspace:prop-bench",
        );
        all_ids.push(90_000 + i as u64);
    }
    // 外部修改第 100 张卡的 summary（模拟外部编辑器改卡 -> overlay 保留新版）
    let external_updated_id = 10_100_u64;
    write_md_direct(
        &lib_root,
        external_updated_id,
        MemoryKind::Knowledge,
        "外部编辑器改卡关键词 externalmutatedtoken",
        &["mutated".to_owned()],
        false,
        base_ts + 9_500_000,
        "workspace:prop-bench",
    );
    assert!(lib.refresh_from_disk(true).is_ok());

    // 批量外部归档 25 张 + 遗忘 1 张（直接改磁盘后统一增量刷新，再验证 search 立刻不可见）
    let mut forbidden: HashSet<u64> = HashSet::new();
    for i in 0..25_usize {
        let id = all_ids[i * 13];
        archive_md_direct(&lib_root, id, base_ts + 10_000_000);
        forbidden.insert(id);
    }
    let victim_id = all_ids[4999];
    let victim_sub = kind_dir(kinds[4999 % kinds.len()]);
    std::fs::create_dir_all(lib_root.join(".trash")).unwrap();
    std::fs::rename(
        lib_root
            .join("cards")
            .join(victim_sub)
            .join(format!("card-{victim_id}.md")),
        lib_root.join(".trash").join(format!("{victim_id}.md")),
    )
    .unwrap();
    assert!(lib.refresh_from_disk(true).is_ok());
    forbidden.insert(victim_id);

    let now_ms = base_ts + 20_000_000;
    let query_keywords = [
        "SSH",
        "索引",
        "雪崩",
        "io_uring",
        "NTFS",
        "虚拟线程",
        "prop12",
        "param7",
        "topic3",
        "axonoverlay5",
        "externalmutatedtoken",
        "rebase",
    ];
    for _step in 0..1_000_usize {
        let text = query_keywords[rng.below(query_keywords.len())].to_owned();
        let scope = match rng.below(4) {
            0 => None,
            1 => Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: "workspace:prop-bench".to_owned(),
            }),
            2 => Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: MEMORY_GLOBAL_NAMESPACE_REF.to_owned(),
            }),
            _ => Some(MemoryHybridScope {
                user_ref: None,
                namespace_ref: "workspace:other-ns".to_owned(),
            }),
        };
        let kinds_filter = match rng.below(4) {
            0 => None,
            1 => Some(vec![MemoryKind::Knowledge]),
            2 => Some(vec![MemoryKind::Experience, MemoryKind::Procedure]),
            _ => Some(vec![MemoryKind::Preference]),
        };
        let max_tokens = match rng.below(4) {
            0 => None,
            1 => Some(64),
            2 => Some(320),
            _ => Some(1_200),
        };
        let time_range = if rng.below(5) == 0 {
            Some(((base_ts - 1) as i64, (base_ts + 2_500_000) as i64))
        } else {
            None
        };
        let q = MemoryHybridQuery {
            query_text: text,
            query_embedding: None,
            limit: 5 + rng.below(45),
            now_ms,
            scope,
            kinds: kinds_filter,
            time_range,
            max_tokens,
            modality: None,
        };
        let hits = lib.search(&q, None, &vec_store);
        assert_clean_and_budget(&hits, &q, &forbidden);
        if q.max_tokens.is_some() && _step % 20 == 0 {
            let unbounded_probe = MemoryHybridQuery {
                limit: 200,
                max_tokens: None,
                ..q.clone()
            };
            let unbounded_hits = lib.search(&unbounded_probe, None, &vec_store);
            assert_clean_and_budget(&unbounded_hits, &unbounded_probe, &forbidden);
            for h in &hits {
                assert!(
                    unbounded_hits
                        .iter()
                        .any(|u| u.record.record.id.0 == h.record.record.id.0),
                    "Token 背包选出的卡片必须是未截断命中集的子集"
                );
            }
        }
    }
    assert!(
        lib.search(
            &MemoryHybridQuery {
                query_text: "externalmutatedtoken".to_owned(),
                query_embedding: None,
                limit: 10,
                now_ms,
                scope: None,
                kinds: None,
                time_range: None,
                max_tokens: None,
                modality: None,
            },
            None,
            &vec_store
        )
        .iter()
        .any(|h| h.record.record.id.0 == external_updated_id),
        "外部编辑器修改内容后 overlay 必须立刻命中新文本"
    );

    // 删除整个 `.index` 目录后验证索引纯派生可丢弃与自动重建（后台自愈在数秒内完成）
    std::fs::remove_dir_all(lib_root.join(".index")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3_200));
    let probe_q = MemoryHybridQuery {
        query_text: "io_uring".to_owned(),
        query_embedding: None,
        limit: 50,
        now_ms,
        scope: None,
        kinds: None,
        time_range: None,
        max_tokens: None,
        modality: None,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let after_wipe = loop {
        let got = lib.search(&probe_q, None, &vec_store);
        if !got.is_empty() || std::time::Instant::now() >= deadline {
            break got;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    assert_clean_and_budget(&after_wipe, &probe_q, &forbidden);
    assert!(
        !after_wipe.is_empty(),
        "删除 .index 后检索自动重建且必须能命中卡片"
    );
    assert!(lib_root.join(".index").join("CURRENT").is_file());
    assert_eq!(lib.verify_sidecar(), (1, 0));

    // 压实所有 overlay 变更后冷启动新 Library：结果集合必须与运行期未压实时完全一致
    assert!(lib.compact_now(true).unwrap());
    let cold = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    let cold_hits = cold.search(&probe_q, None, &vec_store);
    let old_set: BTreeSet<u64> = after_wipe.iter().map(|h| h.record.record.id.0).collect();
    let new_set: BTreeSet<u64> = cold_hits.iter().map(|h| h.record.record.id.0).collect();
    assert_eq!(
        old_set, new_set,
        "压实后冷启动与运行期检索命中集合必须完全一致"
    );
    let _ = Path::new("workspace:prop-bench");
}

#[test]
fn external_edit_with_unchanged_updated_at_invalidates_overlay_and_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let lib_root = dir.path().join("lib");
    let lib = LibraryRuntime::open(lib_root.clone(), false).unwrap();
    let vs = axon_memory::embedding::MemoryVectorStore::default();
    let ts = 1_790_100_000_000_u64;
    let out = lib
        .write_card(
            draft(
                MemoryKind::Knowledge,
                "外部改卡前关键词 tokeneforeedit".to_owned(),
                vec![],
                false,
            ),
            ts,
            None,
            "workspace:prop-bench",
            None,
            false,
        )
        .unwrap();
    let card_id = out.card.card_id;
    let hits_before = lib.search(
        &MemoryHybridQuery {
            query_text: "tokeneforeedit".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 1_000,
            scope: None,
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        hits_before.iter().any(|h| h.record.record.id.0 == card_id),
        "改卡前应命中磁盘卡内容"
    );

    // 仅覆盖 overlay（尚未压实进侧车）：外部编辑器改 summary，保持 frontmatter 的 updated_at_ms 不变。
    let card_file = lib_root.join(&out.card.relative_path);
    let raw = std::fs::read_to_string(&card_file).unwrap();
    let edited = raw.replace("tokeneforeedit", "tokoverlayedited");
    std::fs::write(&card_file, edited).unwrap();
    assert!(lib.refresh_from_disk(true).is_ok());
    let hits_overlay = lib.search(
        &MemoryHybridQuery {
            query_text: "tokoverlayedited".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 2_000,
            scope: None,
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        hits_overlay.iter().any(|h| h.record.record.id.0 == card_id),
        "外部改卡且 updated_at_ms 未变时 overlay 必须立刻命中新文本"
    );
    let hits_overlay_old = lib.search(
        &MemoryHybridQuery {
            query_text: "tokeneforeedit".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 2_000,
            scope: None,
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        !hits_overlay_old
            .iter()
            .any(|h| h.record.record.id.0 == card_id),
        "外部改卡后旧文本不应继续命中该卡"
    );

    // 压实进侧车后再次外部改写（同样不改 updated_at_ms）。
    assert!(lib.compact_now(true).unwrap());
    let raw2 = std::fs::read_to_string(&card_file).unwrap();
    let edited2 = raw2.replace("tokoverlayedited", "toksidecareditedxyz");
    std::fs::write(&card_file, edited2).unwrap();
    assert!(lib.refresh_from_disk(true).is_ok());
    let hits_sidecar = lib.search(
        &MemoryHybridQuery {
            query_text: "toksidecareditedxyz".to_owned(),
            query_embedding: None,
            limit: 10,
            now_ms: ts + 3_000,
            scope: None,
            kinds: None,
            time_range: None,
            max_tokens: None,
            modality: None,
        },
        None,
        &vs,
    );
    assert!(
        hits_sidecar.iter().any(|h| h.record.record.id.0 == card_id),
        "已压实侧车后外部改卡且 updated_at_ms 未变时必须命中新文本"
    );
}
