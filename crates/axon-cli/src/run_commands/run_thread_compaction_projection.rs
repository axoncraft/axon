//! 换窗活动投影：在归档前从首份 thread 快照钉住轮内断点，并支持 CAS 重试不前移分界点。

use std::path::Path;
use std::time::Instant;

use axon_session::{
    CompactThreadCommand, JsonlThreadEventStore, ThreadCompaction, ThreadDetail, ThreadService,
    TurnStatus,
};

/// 换窗投影的当前轮快照：`through_sequence` 与轮内断点在归档前一次钉死，
/// CAS 重试只重读最新 thread 承载并发追加，分界点不随重试前移。
pub(in crate::run_commands) struct PreparedActiveCompaction {
    pub(in crate::run_commands) detail: ThreadDetail,
    pub(in crate::run_commands) compaction: ThreadCompaction,
    pub(in crate::run_commands) expected_sequence: u64,
    pub(in crate::run_commands) through_sequence: u64,
}

/// 读取 thread 快照并定位当前轮，计算换窗边界与轮内断点。
pub(in crate::run_commands) fn prepare_active_compaction_projection(
    root: &Path,
    thread_id: &str,
    assistant_part_id: &str,
    mut compaction: ThreadCompaction,
) -> Result<PreparedActiveCompaction, String> {
    let service = ThreadService::new(JsonlThreadEventStore);
    // 当前轮由 turn_id 后缀精确命中（`{thread_id}-turn-{assistant_part_id}`），找不到再退回
    // 活动轮；命中结果只用来定位轮次身份，边界另按下面的口径计算。
    //
    // 入参必须是 Thread 事件流的键（`sessions.current_run_id`），不是会话 ULID：
    // 两者是不同的身份空间，拿会话 ULID 来读 Thread 只会得到「未找到 thread」。
    //
    // 序号与快照必须同一时刻：读序号、读快照、复核序号，变了就重来有限次。
    let (expected_sequence, detail) = {
        let mut attempted = 0_u8;
        loop {
            let before = super::thread_event_sequence_snapshot(root, thread_id)?;
            let detail = service.read_thread(root, thread_id)?;
            let after = super::thread_event_sequence_snapshot(root, thread_id)?;
            if after == before {
                break (before, detail);
            }
            attempted += 1;
            if attempted >= 3 {
                return Err(format!(
                    "读取换窗 Thread 快照时并发写入持续发生：thread={thread_id}"
                ));
            }
        }
    };
    let suffix = format!("-turn-{assistant_part_id}");
    let current = detail
        .turns
        .iter()
        .rev()
        .find(|turn| turn.turn_id.ends_with(&suffix))
        .or_else(|| {
            detail
                .turns
                .iter()
                .rev()
                .find(|turn| turn.status == TurnStatus::Active)
        })
        .ok_or_else(|| "活动窗口缺少当前运行轮次".to_owned())?;
    let current_turn_id = current.turn_id.clone();
    let current_sequence = current.sequence;
    /*
     * 边界就是本轮自己的轮序：起跑镜像已经把序号写进 thread，它是既成事实，不需要预测
     * 「收口后会不会拿到这个号」，也就不会写出一个没有轮次承载的悬空边界。只有旧快照里的
     * 占位轮（序号恒为 0）仍需按收口口径推算，否则边界会退化成「无边界」。
     */
    compaction.through_sequence = if current_sequence > 0 || detail.turns.len() <= 1 {
        current_sequence
    } else {
        super::mirror_turn::next_sequence(&detail, Some(current_turn_id.as_str()))
    };
    let through_sequence = compaction.through_sequence;
    // 换窗常发生在轮次中途（长任务工具循环）；只记轮序无法表达「本轮从哪一条续接」，
    // 恢复时按 `sequence >= through_sequence` 过滤会把整轮从头重放，把换窗前积累的
    // 多个窗口上下文全部装回模型（真机：1.31M tokens 超过 1M 窗口）。把轮次 ID 与
    // 轮内断点一起落盘，恢复侧才能只接续当前窗口。
    compaction.boundary = Some(axon_session::ThreadCompactionBoundary {
        turn_id: current_turn_id.clone(),
        item_count: u64::try_from(current.history_items.len()).unwrap_or(u64::MAX),
        provider_turn_id: current
            .history_items
            .iter()
            .filter_map(|item| item.provider_turn_id())
            .max(),
    });
    Ok(PreparedActiveCompaction {
        detail,
        compaction,
        expected_sequence,
        through_sequence,
    })
}

/// 用 `prepare_active_compaction_projection` 钉住的快照安装投影。
pub(in crate::run_commands) fn install_prepared_active_compaction(
    root: &Path,
    thread_id: &str,
    expected_sequence: u64,
    prepared: PreparedActiveCompaction,
) -> Result<u64, String> {
    let PreparedActiveCompaction {
        detail,
        compaction,
        through_sequence,
        ..
    } = prepared;
    install_compaction_from_detail(root, thread_id, expected_sequence, compaction, detail)?;
    Ok(through_sequence)
}

/// CAS 冲突重试：重读最新 thread 承载并发追加，但轮内断点沿用首份快照钉住的值，不随重试前移。
pub(in crate::run_commands) fn install_pinned_active_compaction(
    root: &Path,
    thread_id: &str,
    expected_sequence: u64,
    compaction: ThreadCompaction,
    through_sequence: u64,
) -> Result<u64, String> {
    let service = ThreadService::new(JsonlThreadEventStore);
    let detail = service.read_thread(root, thread_id)?;
    install_compaction_from_detail(root, thread_id, expected_sequence, compaction, detail)?;
    Ok(through_sequence)
}

/// 用调用方已读的 detail 安装压缩投影；换窗提交与缺投影自愈共用同一写路径。
pub(in crate::run_commands) fn install_compaction_from_detail(
    root: &Path,
    thread_id: &str,
    expected_sequence: u64,
    compaction: ThreadCompaction,
    detail: ThreadDetail,
) -> Result<(), String> {
    let service = ThreadService::new(JsonlThreadEventStore);
    // 整个函数是一次换窗的 Thread I/O 总成本：定位当前轮（读整份 thread）加装投影
    // （整份快照重写）。采样覆盖两段，才能看出长会话上换窗究竟慢在哪里。
    let started = Instant::now();
    let recorded_at_ms = compaction.recorded_at_ms;
    // 复用已读到的 detail 安装投影：`compact_thread` 会再读一遍整份 thread，
    // 对 60 MiB 级的会话等于把同一份语料解析两次。
    let result = service.compact_thread_from_detail(
        root,
        CompactThreadCommand {
            thread_id: thread_id.to_owned(),
            recorded_at_ms,
            expected_sequence,
            compaction,
        },
        detail,
    );
    crate::runtime_thread_io_metrics::record(
        root,
        crate::runtime_thread_io_metrics::OPERATION_COMPACT_THREAD,
        thread_id,
        started,
        result.is_ok(),
    );
    result
}

/// 单步入口（测试与直接投影）：读当前快照、计算边界并按给定序号安装。
#[cfg(test)]
pub(in crate::run_commands) fn install_active_compaction_projection(
    root: &Path,
    thread_id: &str,
    assistant_part_id: &str,
    expected_sequence: u64,
    compaction: ThreadCompaction,
) -> Result<u64, String> {
    let prepared =
        prepare_active_compaction_projection(root, thread_id, assistant_part_id, compaction)?;
    install_prepared_active_compaction(root, thread_id, expected_sequence, prepared)
}
