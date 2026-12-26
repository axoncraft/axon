//! 侧车构建辅助函数：前代统计继承、`telemetry/stats-snapshot.json` 落盘与紧凑编码工具。

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use axon_domain::MemoryKind;
use axon_memory_mmap::layout::{CardStats, CompactEdge};

use crate::card::types::{CardLiveStats, MemoryCard};
use crate::storage::stats_wal::{current_wal_offset, parse_current_line};
use crate::storage::stats_wal_io::{
    StatsSnapshotEntry, load_stats_snapshot, save_stats_snapshot, snapshot_entry_to_live,
};

/// 卡片类型到紧凑编码。
#[must_use]
pub const fn kind_to_u8(kind: MemoryKind) -> u8 {
    match kind {
        MemoryKind::Profile => 0,
        MemoryKind::Preference => 1,
        MemoryKind::Experience => 2,
        MemoryKind::Knowledge => 3,
        MemoryKind::Procedure => 4,
    }
}

/// 紧凑编码还原卡片类型。
#[must_use]
pub const fn u8_to_kind(code: u8) -> MemoryKind {
    match code {
        0 => MemoryKind::Profile,
        1 => MemoryKind::Preference,
        2 => MemoryKind::Experience,
        3 => MemoryKind::Knowledge,
        _ => MemoryKind::Procedure,
    }
}

/// 根据卡片文本与字段构建加权词频表（供倒排与 Overlay 共享）。
pub(crate) fn card_token_maps(
    card: &MemoryCard,
) -> (HashMap<String, f32>, HashMap<String, f32>, f32) {
    let mut token_tf = HashMap::new();
    let add_weighted = |map: &mut HashMap<String, f32>, text: &str, weight: f32| {
        for tok in crate::index::tokenize::tokenize_text(text) {
            let mult = if tok.chars().count() == 1 { 0.30 } else { 1.0 };
            *map.entry(tok).or_insert(0.0) += weight * mult;
        }
    };
    add_weighted(&mut token_tf, &card.title, 3.0);
    if !card.tags.is_empty() {
        add_weighted(&mut token_tf, &card.tags.join(" "), 2.5);
    }
    if !card.palace_loci.is_empty() {
        add_weighted(&mut token_tf, &card.palace_loci.join(" "), 2.5);
    }
    add_weighted(&mut token_tf, &card.trigger_cue, 2.2);
    add_weighted(&mut token_tf, &card.anti_pattern, 1.8);
    add_weighted(&mut token_tf, &card.summary, 1.8);
    let clean_evidence: String = card
        .evidence
        .lines()
        .filter(|line| {
            let lt = line.trim_start();
            !lt.starts_with("[自动合并来源]") && !lt.starts_with("[关联迁移]")
        })
        .collect::<Vec<_>>()
        .join("\n");
    add_weighted(&mut token_tf, &clean_evidence, 0.45);
    add_weighted(&mut token_tf, &card.body, 0.45);
    let mut trig_tf: HashMap<String, f32> = HashMap::new();
    let trig_tokens = crate::index::tokenize::tokenize_text(&card.trigger_cue);
    let has_info_trig = trig_tokens.iter().any(|t| t.chars().count() >= 2);
    for tok in trig_tokens {
        if has_info_trig && tok.chars().count() < 2 {
            continue;
        }
        *trig_tf.entry(tok).or_insert(0.0) += 1.0;
    }
    let doc_len = card_doc_token_len(card) as f32;
    (token_tf, trig_tf, doc_len)
}

pub(crate) fn card_doc_text(card: &MemoryCard) -> String {
    format!(
        "{} {} {} {} {} {} {}",
        card.title,
        card.tags.join(" "),
        card.trigger_cue,
        card.anti_pattern,
        card.summary,
        card.evidence,
        card.body
    )
}

pub(crate) fn card_doc_token_len(card: &MemoryCard) -> u32 {
    crate::index::tokenize::tokenize_text(&card_doc_text(card))
        .len()
        .max(1) as u32
}

/// 模态字符串到紧凑编码。
#[must_use]
pub fn modality_to_u8(modality: &str) -> u8 {
    match modality.trim().to_ascii_lowercase().as_str() {
        "image" => axon_memory_mmap::layout::MODALITY_IMAGE,
        "audio" => axon_memory_mmap::layout::MODALITY_AUDIO,
        "video" => axon_memory_mmap::layout::MODALITY_VIDEO,
        "document" | "doc" | "pdf" => axon_memory_mmap::layout::MODALITY_DOC,
        _ => axon_memory_mmap::layout::MODALITY_TEXT,
    }
}

/// 把 `CardLiveStats` 转为侧车 `CardStats`。
#[must_use]
pub(super) fn to_mmap_stats(s: CardLiveStats) -> CardStats {
    CardStats {
        last_active_ms: s.last_active_ms,
        content_xxh3: 0,
        access_count: s.recall_count,
        cited_count: s.cited_count,
        useful_count: s.success_count,
        fail_count: s.fail_count,
        confidence_offset_bp: s.confidence_offset_bp,
        importance_offset_bp: s.importance_offset_bp,
        unreferenced_streak: s.unreferenced_streak,
        _pad: 0,
    }
}

/// 打开上一代 `CURRENT` 指向的侧车快照（不存在或损坏时返回 `None`）。
pub(super) fn load_prev_snapshot(
    library_root: &Path,
) -> Option<crate::retrieval::sidecar_snapshot::IndexSnapshot> {
    let raw = fs::read_to_string(library_root.join(".index").join("CURRENT")).ok()?;
    let (gen_name, _) = parse_current_line(&raw)?;
    crate::retrieval::sidecar_snapshot::IndexSnapshot::open(library_root, &gen_name).ok()
}

/// 载入统计基线：优先上一代侧车，缺失时回退 `telemetry/stats-snapshot.json`（连带已合并 WAL 水位）。
pub(super) fn load_stats_bases(
    library_root: &Path,
    prev_snap: Option<&crate::retrieval::sidecar_snapshot::IndexSnapshot>,
) -> (u64, HashMap<u64, (u64, CardLiveStats)>) {
    let mut out = HashMap::new();
    if let Some(snap) = prev_snap {
        for row in 0..snap.record_count() {
            let cid = snap.card_id_of(row as u32);
            let s = snap.stats_row(row as u32);
            out.insert(
                cid,
                (
                    s.content_xxh3,
                    CardLiveStats {
                        last_active_ms: s.last_active_ms,
                        recall_count: s.access_count,
                        success_count: s.useful_count,
                        fail_count: s.fail_count,
                        cited_count: s.cited_count,
                        confidence_offset_bp: s.confidence_offset_bp,
                        importance_offset_bp: s.importance_offset_bp,
                        unreferenced_streak: s.unreferenced_streak,
                    },
                ),
            );
        }
        return (current_wal_offset(library_root), out);
    }
    let snap_file = load_stats_snapshot(library_root);
    for (cid, entry) in snap_file.entries {
        out.insert(cid, (entry.content_xxh3, snapshot_entry_to_live(&entry)));
    }
    (snap_file.wal_offset, out)
}

/// 将非零代谢统计连同 WAL 水位同步写入 `telemetry/stats-snapshot.json`（删除 `.index/` 后可无损重建）。
pub(super) fn persist_stats_snapshot(
    library_root: &Path,
    wal_offset: u64,
    cards: &[&MemoryCard],
    stats_rows: &[CardStats],
) {
    let mut snapshot_map = std::collections::BTreeMap::new();
    for (card, st) in cards.iter().zip(stats_rows.iter()) {
        if st.access_count > 0
            || st.cited_count > 0
            || st.useful_count > 0
            || st.fail_count > 0
            || st.confidence_offset_bp != 0
            || st.importance_offset_bp != 0
            || st.unreferenced_streak > 0
        {
            snapshot_map.insert(
                card.card_id,
                StatsSnapshotEntry {
                    content_xxh3: st.content_xxh3,
                    last_active_ms: st.last_active_ms,
                    recall_count: st.access_count,
                    success_count: st.useful_count,
                    fail_count: st.fail_count,
                    cited_count: st.cited_count,
                    confidence_offset_bp: st.confidence_offset_bp,
                    importance_offset_bp: st.importance_offset_bp,
                    unreferenced_streak: st.unreferenced_streak,
                },
            );
        }
    }
    let _ = save_stats_snapshot(library_root, wal_offset, &snapshot_map);
}

/// 由前向出边 CSR 构建反向入边 CSR（跳过 `edge_type == 1` 的 Supersedes 边）。
pub(super) fn build_reverse_csr(
    n: usize,
    csr_offsets: &[u32],
    edges: &[CompactEdge],
) -> (Vec<u32>, Vec<CompactEdge>) {
    let mut counts = vec![0_u32; n];
    for src in 0..n {
        let start = csr_offsets.get(src).copied().unwrap_or(0) as usize;
        let end = csr_offsets.get(src + 1).copied().unwrap_or(0) as usize;
        for edge in edges.get(start..end).unwrap_or(&[]) {
            if edge.edge_type != 1 && (edge.target as usize) < n {
                counts[edge.target as usize] = counts[edge.target as usize].saturating_add(1);
            }
        }
    }
    let mut in_offsets = Vec::with_capacity(n + 1);
    let mut total = 0_u32;
    for &c in &counts {
        in_offsets.push(total);
        total = total.saturating_add(c);
    }
    in_offsets.push(total);
    let mut cursor = in_offsets[..n].to_vec();
    let mut in_edges = vec![
        CompactEdge {
            target: 0,
            edge_type: 0,
            weight_q8: 0,
            _pad: 0,
        };
        total as usize
    ];
    for src in 0..n {
        let start = csr_offsets.get(src).copied().unwrap_or(0) as usize;
        let end = csr_offsets.get(src + 1).copied().unwrap_or(0) as usize;
        for edge in edges.get(start..end).unwrap_or(&[]) {
            let dst = edge.target as usize;
            if edge.edge_type != 1 && dst < n {
                let pos = cursor[dst] as usize;
                cursor[dst] += 1;
                in_edges[pos] = CompactEdge {
                    target: src as u32,
                    edge_type: edge.edge_type,
                    weight_q8: edge.weight_q8,
                    _pad: 0,
                };
            }
        }
    }
    (in_offsets, in_edges)
}
