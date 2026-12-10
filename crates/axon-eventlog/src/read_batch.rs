//! 高吞吐事件帧批量读取与解码：复用线程局部 zstd 解码器 + 连续区间合并读盘。
//!
//! 为什么要单独做这一层：
//! - 每次调用 `zstd::decode_all` 都会创建并销毁一次 C 侧 `ZSTD_DCtx`（含约 128 KiB 解压窗口），
//!   遇到碎片化的单事件帧日志时，单次读取要做上千次堆分配与上下文初始化；
//! - Windows NTFS 上逐帧 `seek + read_exact` 的系统调用放大明显，把相邻帧合并成一次连续读
//!   可把上千次 I/O 压缩到个位数；
//! - 对定向事件类型查询先在解压明文上做字节预筛，跳过 98% 不含目标类型名的行，避免无谓的 JSON 解析。

use std::cell::RefCell;
use std::io::{Read as _, Seek as _, SeekFrom};

use zstd::stream::raw::{Decoder as RawDecoder, InBuffer, Operation as _, OutBuffer};

use crate::error::EventLogError;
use crate::format::{FrameSpan, MAX_FRAME_PLAIN_BYTES};
use crate::index;
use crate::record::RuntimeEventRecord;

/// 合并读盘时允许跳过的最大帧间隙（64 KiB）：间隙小于该值时整块一次读出比两次 seek 更快。
const MAX_COALESCE_GAP_BYTES: usize = 64 * 1024;
/// 单次连续读盘的字节上限（512 KiB）。
///
/// 两个约束一起定这个值：一是早停扫描（拿到 limit 条就停）只为第一帧付块内预读的代价，
/// 块越小浪费越少；二是线程局部的读缓冲按此上限常驻，块越小常驻内存越小。超过它的大扫描
/// 只是多几次连续读，系统调用次数仍在个位数到十几量级。
const MAX_COALESCE_READ_BYTES: usize = 512 * 1024;
/// 单次解压步进输出块大小（64 KiB）。
const DECODE_CHUNK_BYTES: usize = 64 * 1024;
/// 尾窗压缩扫描的原始记录上限：足以单趟覆盖历史 1.4 万帧冗余 `usageUpdate` 轮次，
/// 同时对极端病态日志给出硬上界，防止无界扫描。
const MAX_COMPACT_TAIL_RAW_RECORDS: usize = 65_536;

/// 尾窗压缩读取结果：折叠连续冗余 `usageUpdate` 帧后的有效尾窗。
#[derive(Debug, Clone, PartialEq)]
pub struct CompactedTailRead {
    /// 折叠连续 `usageUpdate` 后的至多 `limit` 条事件，按序号升序。
    pub records: Vec<RuntimeEventRecord>,
    /// 当前返回窗口之前，该交互是否仍有更早未返回的事件。
    pub has_earlier: bool,
}

thread_local! {
    /// 线程局部复用的 zstd 流式解码器，消除逐帧创建/释放 `ZSTD_DCtx` 的开销。
    static ZSTD_DECODER: RefCell<Option<RawDecoder<'static>>> = const { RefCell::new(None) };
    /// 线程局部复用的 64 KiB 解压步进块，仅首次初始化分配一次，避免每帧 64 KiB 分配与清零。
    static DECODE_CHUNK_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// 线程局部复用的连续读盘缓冲区，避免反复分配与清零大块 `Vec<u8>`。
    static READ_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    /// 线程局部复用的单帧明文缓冲区，消除逐帧堆分配。
    static PLAIN_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// 复用线程局部 `ZSTD_DCtx` 与步进块将单个完整 zstd 帧解压到调用方提供的 `plain` 缓冲中。
pub(crate) fn decode_frame_fast_into(
    frame: &[u8],
    plain: &mut Vec<u8>,
) -> Result<(), EventLogError> {
    if frame.is_empty() {
        return Err(EventLogError::Corrupt("zstd 帧为空".to_owned()));
    }
    plain.clear();
    ZSTD_DECODER.with(|slot| {
        DECODE_CHUNK_SCRATCH.with(|chunk_slot| {
            let mut guard = slot.borrow_mut();
            let decoder = match guard.as_mut() {
                Some(existing) => {
                    existing.reinit().map_err(|error| {
                        EventLogError::Corrupt(format!("zstd 解码器复位失败：{error}"))
                    })?;
                    existing
                }
                None => {
                    let fresh = RawDecoder::new().map_err(|error| {
                        EventLogError::Corrupt(format!("zstd 解码器初始化失败：{error}"))
                    })?;
                    guard.insert(fresh)
                }
            };
            let mut chunk_buf = chunk_slot.borrow_mut();
            if chunk_buf.len() < DECODE_CHUNK_BYTES {
                chunk_buf.resize(DECODE_CHUNK_BYTES, 0);
            }
            let mut in_buf = InBuffer::around(frame);
            let mut finished = false;
            while in_buf.pos < frame.len() || !finished {
                let remaining_budget = MAX_FRAME_PLAIN_BYTES
                    .saturating_add(1)
                    .saturating_sub(plain.len());
                if remaining_budget == 0 {
                    return Err(EventLogError::Corrupt(format!(
                        "帧明文超过上限：{MAX_FRAME_PLAIN_BYTES} 字节"
                    )));
                }
                let grow = DECODE_CHUNK_BYTES.min(remaining_budget);
                let mut out_buf = OutBuffer::around(&mut chunk_buf[..grow]);
                let prev_in = in_buf.pos;
                let status = decoder
                    .run(&mut in_buf, &mut out_buf)
                    .map_err(|error| EventLogError::Corrupt(format!("zstd 帧解码失败：{error}")))?;
                let written = out_buf.pos();
                if written > 0 {
                    plain.extend_from_slice(&chunk_buf[..written]);
                }
                if plain.len() > MAX_FRAME_PLAIN_BYTES {
                    return Err(EventLogError::Corrupt(format!(
                        "帧明文超过上限：{} 字节",
                        plain.len()
                    )));
                }
                if status == 0 {
                    finished = in_buf.pos >= frame.len();
                } else if in_buf.pos == prev_in && written == 0 {
                    return Err(EventLogError::Corrupt("zstd 帧不完整或提前截断".to_owned()));
                }
            }
            Ok(())
        })
    })
}

/// 复用线程局部 `ZSTD_DCtx` 解压单个完整 zstd 帧，语义与 [`crate::format::decode_frame`] 一致。
pub(crate) fn decode_frame_fast(frame: &[u8]) -> Result<Vec<u8>, EventLogError> {
    PLAIN_SCRATCH.with(|plain_slot| {
        if let Ok(mut plain) = plain_slot.try_borrow_mut() {
            let outcome = decode_frame_fast_into(frame, &mut plain).map(|()| plain.to_vec());
            if plain.capacity() > MAX_COALESCE_READ_BYTES {
                plain.clear();
                plain.shrink_to(MAX_COALESCE_READ_BYTES);
            }
            outcome
        } else {
            let mut plain = Vec::with_capacity(frame.len().saturating_mul(3).clamp(512, 8192));
            decode_frame_fast_into(frame, &mut plain)?;
            Ok(plain)
        }
    })
}

/// 按调用方给定顺序（升序或倒序）访问一批帧，自动把相邻帧合并成自适应大小的连续读盘批次。
///
/// 批大小采用渐进放大（8 -> 32 -> 128 帧，上限 2 MiB）：
/// - 几帧就命中的早停查询只读极少字节，零预读浪费；
/// - 上百帧扫描迅速收敛成极少数连续大块读取。
///
/// 回调返回 `Ok(false)` 时立即停止。
pub(crate) fn visit_spans_coalesced<F>(
    file: &mut std::fs::File,
    spans: &[FrameSpan],
    mut visit: F,
) -> Result<(), EventLogError>
where
    F: FnMut(usize, &[u8]) -> Result<bool, EventLogError>,
{
    let mut cursor = 0_usize;
    let mut batch_cap = 8_usize;
    while cursor < spans.len() {
        let first = spans[cursor];
        let mut min_start = first.start;
        let mut max_end = first.end;
        let mut end_idx = cursor + 1;
        while end_idx < spans.len() && (end_idx - cursor) < batch_cap {
            let next = spans[end_idx];
            let candidate_min = min_start.min(next.start);
            let candidate_max = max_end.max(next.end);
            let gap = if next.start > max_end {
                next.start - max_end
            } else {
                min_start.saturating_sub(next.end)
            };
            if gap > MAX_COALESCE_GAP_BYTES
                || candidate_max.saturating_sub(candidate_min) > MAX_COALESCE_READ_BYTES
            {
                break;
            }
            min_start = candidate_min;
            max_end = candidate_max;
            end_idx += 1;
        }
        let read_len = max_end.saturating_sub(min_start);
        let should_continue = READ_SCRATCH.with(|scratch| -> Result<bool, EventLogError> {
            PLAIN_SCRATCH.with(|plain_slot| -> Result<bool, EventLogError> {
                let mut buffer = scratch.borrow_mut();
                if buffer.len() < read_len {
                    buffer.resize(read_len, 0);
                }
                let mut plain = plain_slot.borrow_mut();
                let outcome = (|| -> Result<bool, EventLogError> {
                    file.seek(SeekFrom::Start(
                        u64::try_from(min_start).unwrap_or(u64::MAX),
                    ))?;
                    file.read_exact(&mut buffer[..read_len])?;
                    for (offset_in_batch, span) in spans[cursor..end_idx].iter().enumerate() {
                        let rel_start = span.start.saturating_sub(min_start);
                        let rel_end = span.end.saturating_sub(min_start);
                        decode_frame_fast_into(&buffer[rel_start..rel_end], &mut plain)?;
                        if !visit(cursor + offset_in_batch, &plain)? {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                })();
                // 偶发超大帧（> 2 MiB）读完后收缩线程缓冲，避免工作线程常驻高水位内存。
                if buffer.capacity() > MAX_COALESCE_READ_BYTES {
                    buffer.clear();
                    buffer.shrink_to(MAX_COALESCE_READ_BYTES);
                }
                if plain.capacity() > MAX_COALESCE_READ_BYTES {
                    plain.clear();
                    plain.shrink_to(MAX_COALESCE_READ_BYTES);
                }
                outcome
            })
        })?;
        if !should_continue {
            return Ok(());
        }
        cursor = end_idx;
        batch_cap = (batch_cap * 4).min(128);
    }
    Ok(())
}

/// 倒序流式扫描一批候选帧，边读边折叠同一交互内连续的冗余 `usageUpdate` 帧。
///
/// 相比先拉固定倍数的原始帧再过滤：
/// - 正常不含冗余用量的轮次只扫 `limit + 1` 条即止（零读放大）；
/// - 存量 1.4 万帧冗余 `usageUpdate` 轮次在字节层跳过 96%+ 中间用量帧的 JSON 反序列化，
///   单趟一次返回全部有效帧，并给出精确的 `has_earlier`。
pub(crate) fn collect_compacted_interaction_tail(
    file: &mut std::fs::File,
    spans: &[FrameSpan],
    interaction_id: &str,
    limit: usize,
) -> Result<CompactedTailRead, EventLogError> {
    let id_needle = (!interaction_id.contains(['"', '\\']))
        .then(|| format!("\"{interaction_id}\"").into_bytes());
    let mut kept_rev: Vec<RuntimeEventRecord> = Vec::with_capacity(limit.min(1024));
    let mut last_kept_is_usage = false;
    let mut has_earlier = false;
    let mut scanned_matching_raw = 0_usize;

    visit_spans_coalesced(file, spans, |_, plain| {
        for raw_line in plain.split(|byte| *byte == b'\n').rev() {
            if raw_line.is_empty() {
                continue;
            }
            if let Some(needle) = id_needle.as_deref()
                && !contains_bytes(raw_line, needle)
            {
                continue;
            }
            // 若当前交互刚保留了一条更新的 `usageUpdate`，则紧邻其前的同类用量帧必然被覆盖：
            // 在字节层直接跳过，免除 96%+ 存量冗余用量帧的 JSON 反序列化。
            if last_kept_is_usage && is_raw_usage_update_line(raw_line) {
                scanned_matching_raw = scanned_matching_raw.saturating_add(1);
                if scanned_matching_raw >= MAX_COMPACT_TAIL_RAW_RECORDS {
                    has_earlier = true;
                    return Ok(false);
                }
                continue;
            }
            let record = RuntimeEventRecord::decode_line(raw_line)?;
            let belongs = match record.interaction_id.as_deref() {
                Some(owner) => owner == interaction_id,
                None => index::payload_interaction_id(&record) == Some(interaction_id),
            };
            if !belongs {
                continue;
            }
            scanned_matching_raw = scanned_matching_raw.saturating_add(1);
            let is_usage = is_usage_update_record(&record);
            if is_usage && last_kept_is_usage {
                if scanned_matching_raw >= MAX_COMPACT_TAIL_RAW_RECORDS {
                    has_earlier = true;
                    return Ok(false);
                }
                continue;
            }
            if kept_rev.len() >= limit {
                has_earlier = true;
                return Ok(false);
            }
            kept_rev.push(record);
            last_kept_is_usage = is_usage;
            if scanned_matching_raw >= MAX_COMPACT_TAIL_RAW_RECORDS {
                has_earlier = true;
                return Ok(false);
            }
        }
        Ok(true)
    })?;

    kept_rev.reverse();
    Ok(CompactedTailRead {
        records: kept_rev,
        has_earlier,
    })
}

/// 精确判定已解析事件是否为覆盖态 `usageUpdate` wire 帧。
fn is_usage_update_record(record: &RuntimeEventRecord) -> bool {
    record.event_type.as_str() == "wire_event"
        && record
            .payload
            .get("kind")
            .and_then(|kind| kind.get("type"))
            .and_then(serde_json::Value::as_str)
            == Some("usageUpdate")
}

/// 字节级预判是否为纯 `usageUpdate` wire 帧（排除任何非用量帧误判）。
fn is_raw_usage_update_line(line: &[u8]) -> bool {
    contains_bytes(line, b"\"wire_event\"")
        && (contains_bytes(line, b"\"type\":\"usageUpdate\"")
            || contains_bytes(line, b"\"type\": \"usageUpdate\""))
        && !contains_bytes(line, b"\"assistantMessage\"")
        && !contains_bytes(line, b"\"toolCall\"")
        && !contains_bytes(line, b"\"toolResult\"")
        && !contains_bytes(line, b"\"reasoningDelta\"")
        && !contains_bytes(line, b"\"planUpdate\"")
        && !contains_bytes(line, b"\"fileChange\"")
        && !contains_bytes(line, b"\"turnLifecycle\"")
        && !contains_bytes(line, b"\"userQuestion\"")
        && !contains_bytes(line, b"\"contextRollover\"")
}

/// 快速判断字节切片是否包含任意给定子串（用于跳过不含目标事件类型的帧，免除 JSON 反序列化）。
pub(crate) fn plain_contains_any(haystack: &[u8], needles: &[&[u8]]) -> bool {
    needles
        .iter()
        .any(|needle| contains_bytes(haystack, needle))
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if haystack.len() < needle.len() {
        return false;
    }
    let limit = haystack.len() - needle.len() + 1;
    let mut index = 0_usize;
    while index < limit {
        let Some(pos) = haystack[index..limit]
            .iter()
            .position(|byte| *byte == first)
        else {
            return false;
        };
        let candidate = index + pos;
        if &haystack[candidate + 1..candidate + 1 + rest.len()] == rest {
            return true;
        }
        index = candidate + 1;
    }
    false
}
