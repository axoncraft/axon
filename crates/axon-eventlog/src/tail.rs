//! 按交互定向读取：一页历史只需要「每条交互自己的那几帧」。
//!
//! 与 `read.rs` 的分工：整会话分页、尾部窗口与快照仍在那里，这里只放「按键取帧」这一族。
//! 它们共用同一个前提：帧索引里的交互指纹可以把解压范围收窄到某条交互自己的帧，
//! 命中后仍逐条比对归属，指纹只当粗筛。没有索引时退化为单趟顺序解压，不按轮数重复。
//!
//! 热路径同时使用进程内索引 LRU 缓存、连续区间合并读盘、复用 zstd 解码器以及明文字节预筛，
//! 支持单趟同时取回多种事件类型（如 `turn_completed` + `turn_metrics`）。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::error::EventLogError;
use crate::format::{FrameSpan, HEADER_FRAME_INDEX, scan_file_frames};
use crate::index;
use crate::read::{decode_records, log_len};
use crate::read_batch::{plain_contains_any, visit_spans_coalesced};
use crate::record::RuntimeEventRecord;

/// 每个交互在一次批量读取里最多解压的帧数。
const MAX_READING_FRAMES: usize = 4_096;

/// 每条缺失交互预留的帧预算：一页历史补十几轮时，逐轮都要有自己的额度。
const PER_INTERACTION_FRAMES: usize = 256;

/// 一次批量补帧最多解压多少帧：放大后仍要有硬上界，避免一页历史退化成整条日志冷读。
const MAX_READING_FRAMES_CEILING: usize = 16_384;

/// 按交互取到的一条事件。
#[derive(Debug, Clone, PartialEq)]
pub struct InteractionRecord {
    /// 该事件归属的交互标识。
    pub interaction_id: String,
    /// 命中的事件记录；同一交互与同一事件类型只取最近一条。
    pub record: RuntimeEventRecord,
}

/// 批量读取一组交互**各自最近一条**指定类型的事件。
pub fn read_latest_per_interaction(
    path: &Path,
    interaction_ids: &[&str],
    event_type: &str,
) -> Result<Vec<InteractionRecord>, EventLogError> {
    read_latest_per_interaction_kinds(path, interaction_ids, &[event_type])
}

/// 单趟批量读取一组交互**各自最近一条**多种指定类型的事件。
///
/// 相比按事件类型分别扫描两遍，这里在一次倒序合并解压里同时收齐多种类型（例如
/// `["turn_completed", "turn_metrics"]`），并先用明文字节预筛跳过不含目标类型名的帧，
/// 免去 98% 无关帧的 JSON 反序列化。
pub fn read_latest_per_interaction_kinds(
    path: &Path,
    interaction_ids: &[&str],
    event_types: &[&str],
) -> Result<Vec<InteractionRecord>, EventLogError> {
    read_latest_per_interaction_kinds_report(path, interaction_ids, event_types)
        .map(|(records, _)| records)
}

/// 单趟批量读取一组交互**各自最近一条**多种指定类型的事件，并返回扫描是否完整结束。
///
/// 第二个返回值 `complete` 为真表示全部候选帧均已扫描或所需槽位已全部命中，未因帧预算
/// 截断；调用方据此决定能否安全把未命中的历史已收口轮次一次性回填为 `finalized = true`。
pub fn read_latest_per_interaction_kinds_report(
    path: &Path,
    interaction_ids: &[&str],
    event_types: &[&str],
) -> Result<(Vec<InteractionRecord>, bool), EventLogError> {
    let wanted: Vec<&str> = interaction_ids
        .iter()
        .copied()
        .filter(|id| !id.is_empty())
        .collect();
    let wanted_types: Vec<&str> = event_types
        .iter()
        .copied()
        .filter(|kind| !kind.is_empty())
        .collect();
    if wanted.is_empty() || wanted_types.is_empty() {
        return Ok((Vec::new(), true));
    }
    let Some(len) = log_len(path)? else {
        return Ok((Vec::new(), true));
    };
    let mut file = std::fs::File::open(path)?;
    let distinct: HashSet<&str> = wanted.iter().copied().collect();
    let distinct_types: HashSet<&str> = wanted_types.iter().copied().collect();
    let type_needles: Vec<Vec<u8>> = distinct_types
        .iter()
        .map(|kind| format!("\"{kind}\"").into_bytes())
        .collect();
    let needle_slices: Vec<&[u8]> = type_needles.iter().map(Vec::as_slice).collect();
    let mut found: HashMap<(&str, &str), RuntimeEventRecord> = HashMap::new();
    let frame_budget = MAX_READING_FRAMES
        .max(wanted.len().saturating_mul(PER_INTERACTION_FRAMES))
        .min(MAX_READING_FRAMES_CEILING);
    let tags: HashSet<u32> = wanted
        .iter()
        .map(|id| index::interaction_tag(Some(id)))
        .collect();
    let mut remaining = distinct.len().saturating_mul(distinct_types.len());
    let mut truncated_by_budget = false;

    let spans: Vec<FrameSpan> = if let Some(index) = index::load_cached(path, len) {
        let mut present_tags: HashSet<u32> = HashSet::new();
        let mut mixed_frames = false;
        for entry in index.entries() {
            if entry.interaction_tag == 0 {
                mixed_frames = true;
                break;
            }
            present_tags.insert(entry.interaction_tag);
        }
        if !mixed_frames {
            let present_interactions = distinct
                .iter()
                .filter(|id| present_tags.contains(&index::interaction_tag(Some(*id))))
                .count();
            remaining = present_interactions.saturating_mul(distinct_types.len());
        }
        if remaining == 0 {
            return Ok((Vec::new(), true));
        }
        let mut candidate_spans = Vec::new();
        for entry in index.entries().iter().rev() {
            if entry.interaction_tag != 0 && !tags.contains(&entry.interaction_tag) {
                continue;
            }
            if candidate_spans.len() >= frame_budget {
                truncated_by_budget = true;
                break;
            }
            let (Ok(start), Ok(end)) =
                (usize::try_from(entry.offset), usize::try_from(entry.end()))
            else {
                truncated_by_budget = true;
                break;
            };
            candidate_spans.push(FrameSpan { start, end });
        }
        candidate_spans
    } else {
        let scan = scan_file_frames(&mut file)?;
        let data_frames = scan.frames.len().saturating_sub(HEADER_FRAME_INDEX + 1);
        if data_frames > frame_budget {
            truncated_by_budget = true;
        }
        scan.frames
            .iter()
            .skip(HEADER_FRAME_INDEX + 1)
            .rev()
            .take(frame_budget)
            .copied()
            .collect()
    };

    visit_spans_coalesced(&mut file, &spans, |_, plain| {
        if remaining == 0 {
            return Ok(false);
        }
        if !plain_contains_any(plain, &needle_slices) {
            return Ok(true);
        }
        for record in decode_records(plain)?.into_iter().rev() {
            remaining = collect_latest(&distinct, &distinct_types, record, &mut found, remaining);
            if remaining == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    })?;

    let complete = remaining == 0 || !truncated_by_budget;
    let mut collected: Vec<InteractionRecord> = Vec::with_capacity(found.len());
    for id in wanted {
        for kind in &wanted_types {
            if let Some(record) = found.remove(&(id, *kind)) {
                collected.push(InteractionRecord {
                    interaction_id: id.to_owned(),
                    record,
                });
            }
        }
    }
    Ok((collected, complete))
}

/// 收下一条命中记录；返回还差多少 `(交互, 事件类型)` 槽位未取到。
fn collect_latest<'a>(
    wanted: &HashSet<&'a str>,
    wanted_types: &HashSet<&'a str>,
    record: RuntimeEventRecord,
    found: &mut HashMap<(&'a str, &'a str), RuntimeEventRecord>,
    remaining: usize,
) -> usize {
    let Some(&kind_key) = wanted_types.get(record.event_type.as_str()) else {
        return remaining;
    };
    let Some(id) = record
        .interaction_id
        .as_deref()
        .or_else(|| index::payload_interaction_id(&record))
    else {
        return remaining;
    };
    let Some(&id_key) = wanted.get(id) else {
        return remaining;
    };
    if found.contains_key(&(id_key, kind_key)) {
        return remaining;
    }
    found.insert((id_key, kind_key), record);
    remaining.saturating_sub(1)
}
