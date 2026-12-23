//! 循环内代际轮转与战术笔记状态提取（CLI run adapter）。
//!
//! 通过本地 SessionNotes 完成窗口轮转事实交接：
//! 1. 不发起远程模型请求，不产生额外模型 Token；
//! 2. prepare 阶段只生成结构化 checkpoint；
//! 3. replacement history 校验通过后，commit 阶段才归档并推进窗口。

use std::path::PathBuf;

use axon_agent_runtime::{
    AgentModelMessage, CanonicalCheckpoint, CheckpointSource, CompactedHistory, DEFAULT_WINDOW_ID,
    SessionNotes, SessionNotesRuntime, WindowArchiveResult, WindowRolloverEngine,
    WindowRolloverTransaction, WindowRolloverValidationMode,
};
use axon_domain::{AxonError, AxonResult, TurnId};

use super::super::RunRequest;
use super::super::run_compaction_projection::{
    CompactionLifecycleView, compaction_part_id, compaction_part_id_from_lifecycle,
    completed_summary, context_rollover_fact, emit_compaction_lifecycle, emit_context_rollover,
    failed_summary, started_summary,
};
use super::super::run_execution::now_ms;
use super::super::run_progress::RunProgressSink;
use super::super::run_session_store::resolved_axon_root;

/// 门禁未通过且没有更具体原因时的失败说明。
const INLINE_ROLLOVER_ABORTED_REASON: &str = "窗口轮转未通过门禁";
/// 内联轮转的 replacement history 必然携带 checkpoint 交接投影，否则 publish 会被拒绝。
const CHECKPOINT_INJECTED_INTO_NEW_WINDOW: bool = true;
/// Thread 事件流 CAS 冲突的稳定文本片段。
///
/// 两条路径的文案不同，冲突都可恢复，因此两条都要认：
/// - `replace_thread_with_checkpoint`（本文件装压缩投影走的路径）报
///   `thread history version conflict: expected=… actual=…`；
/// - `rewrite_thread_with_records`（跨分片窗口重写）报 `thread 事件重写冲突: …`。
///
/// 冲突以 `String` 上报、没有类型化错误码，判据因此收敛在这两个常量上：
/// session 侧改文案时，本文件的冲突重试测试会直接变红。
const THREAD_SEQUENCE_CONFLICT_MARKERS: [&str; 2] =
    ["thread history version conflict", "thread 事件重写冲突"];

#[cfg(test)]
thread_local! {
    /// 测试用故障注入：置位后本线程接下来指定次数「读到快照后别人又追加了一次」。
    ///
    /// 把第一次尝试的 expected_sequence 退一格，让 CAS 真的冲突，从而走真实重试路径。
    pub(super) static FORCE_STALE_SEQUENCE: std::cell::Cell<u32> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// 测试用故障注入：置位后本线程下一次投影安装强制失败，用于验证
    /// 「归档已写、投影失败」时归档与 notes 是否按补偿路径回滚。
    ///
    /// 用线程局部而非全局开关：测试夹具共用同一个 session id 且并行执行，
    /// 全局开关或按 session id 登记都会误伤同 id 的其他用例。
    /// 仅在测试构建中生效，生产行为不变。
    pub(super) static FORCE_PROJECTION_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };

    /// 测试用故障注入：置位后本线程下一次「摘要来源落库」强制失败。
    ///
    /// 用来锁住提交顺序：来源落库必须排在 Thread 投影之前，否则来源失败时
    /// thread 已经指向新窗口、notes 却回滚到旧窗口，恢复侧会拿新窗口历史配旧边界。
    pub(super) static FORCE_SOURCE_FAILURE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

struct PreparedInlineWindowRollover {
    session_dir: PathBuf,
    current_window_number: u64,
    previous_window_id: Option<String>,
    expected_revision: u64,
    lifecycle_id: String,
    checkpoint: CanonicalCheckpoint,
    /// 本次摘要的来源：模型原样提交还是运行时投影，提交成功后落回 notes。
    checkpoint_source: CheckpointSource,
    started_at_ms: u64,
    persisted_at_ms: i64,
}

struct CommittedInlineWindowRollover {
    started_at_ms: u64,
    rollover: WindowArchiveResult,
    before_messages: usize,
    after_messages: usize,
}

/// Provider loop 的两阶段窗口轮转事务。
pub(super) struct InlineWindowRollover<'request, 'sink> {
    request: &'request RunRequest,
    progress: Option<&'request RunProgressSink<'sink>>,
    prepared: Option<PreparedInlineWindowRollover>,
    committed: Option<CommittedInlineWindowRollover>,
    active_started_at_ms: Option<u64>,
    active_failure_reason: Option<String>,
    active_through_sequence: Option<u64>,
    active_checkpoint_text: String,
    /// 本次轮转的领域身份（`inline-rollover:<session>:<window>`）；开始、完成、失败共用。
    active_lifecycle_id: Option<String>,
    /// 本次轮转属于哪一轮；事件按它归位。
    active_turn_id: Option<String>,
    /// 便签门禁拒绝属于可自愈的推迟，不是失败：这类收尾不发布失败事实。
    deferred: bool,
}

impl<'request, 'sink> InlineWindowRollover<'request, 'sink> {
    pub(super) fn new(
        request: &'request RunRequest,
        progress: Option<&'request RunProgressSink<'sink>>,
    ) -> Self {
        Self {
            request,
            progress,
            prepared: None,
            committed: None,
            active_started_at_ms: None,
            active_failure_reason: None,
            active_through_sequence: None,
            active_checkpoint_text: String::new(),
            active_lifecycle_id: None,
            active_turn_id: None,
            deferred: false,
        }
    }

    /// 加载会话目录与最新便签；goal anchor 必须先落盘，窗口号才是可信的。
    fn load_notes(
        &self,
        messages: &[AgentModelMessage],
        started_at_ms: u64,
    ) -> AxonResult<(PathBuf, SessionNotes, String)> {
        let root = resolved_axon_root(&self.request.config_path).map_err(|error| {
            AxonError::runtime_failure(format!("解析 Axon 根目录失败: {error}"))
        })?;
        let session_dir = root.join("sessions").join(&self.request.session_id);
        let persisted_at_ms = i64::try_from(started_at_ms).unwrap_or(i64::MAX);
        let user_objective = messages
            .iter()
            .find(|message| message.is_real_user_turn())
            .map_or(self.request.prompt.as_str(), |message| {
                message.content.as_str()
            });
        SessionNotesRuntime::initialize_goal_anchor(&session_dir, user_objective, persisted_at_ms)?;
        let notes = SessionNotes::load_from_session(&session_dir)?
            .unwrap_or_else(|| SessionNotes::new(Default::default(), persisted_at_ms));
        let lifecycle_id = format!(
            "inline-rollover:{}:{}",
            self.request.session_id, notes.window_number
        );
        Ok((session_dir, notes, lifecycle_id))
    }

    fn build_prepared(
        &self,
        messages: &[AgentModelMessage],
        session_dir: PathBuf,
        notes: SessionNotes,
        lifecycle_id: String,
        started_at_ms: u64,
    ) -> AxonResult<(CanonicalCheckpoint, PreparedInlineWindowRollover)> {
        let persisted_at_ms = i64::try_from(started_at_ms).unwrap_or(i64::MAX);
        let (summary, checkpoint_source) =
            notes.render_canonical_summary_with_source(&session_dir, messages)?;
        let checkpoint = CanonicalCheckpoint::parse(&summary, messages).map_err(|error| {
            AxonError::runtime_failure(format!("窗口轮转 checkpoint 无效：{error}"))
        })?;
        let plan = PreparedInlineWindowRollover {
            session_dir,
            current_window_number: notes.window_number,
            previous_window_id: notes.current_window_id,
            expected_revision: notes.revision,
            lifecycle_id,
            checkpoint: checkpoint.clone(),
            checkpoint_source,
            started_at_ms,
            persisted_at_ms,
        };
        Ok((checkpoint, plan))
    }
}

impl WindowRolloverTransaction for InlineWindowRollover<'_, '_> {
    fn prepare(
        &mut self,
        messages: &[AgentModelMessage],
        turn_id: TurnId,
    ) -> AxonResult<CanonicalCheckpoint> {
        if super::run_cancelled(self.request) {
            return Err(AxonError::runtime_failure("agent_run_interrupted"));
        }
        if self.prepared.is_some() {
            return Err(AxonError::runtime_failure(
                "窗口轮转事务已有待提交 checkpoint",
            ));
        }

        let started_at_ms = now_ms();
        self.active_failure_reason = None;
        self.deferred = false;
        // 先取窗口号再发布开始事实：身份来自这次换窗本身，开始与结束必须同 id。
        let (session_dir, notes, lifecycle_id) = match self.load_notes(messages, started_at_ms) {
            Ok(value) => value,
            Err(error) => {
                self.active_failure_reason = Some(format!("加载会话便签失败：{error:?}"));
                axon_logger::warning(&format!(
                    "内联窗口轮转加载便签失败：session={} thread={} error={error:?}",
                    self.request.session_id, self.request.run_session_id
                ));
                return Err(error);
            }
        };
        let part_id = compaction_part_id(&self.request.session_id, notes.window_number);
        let turn_id_text = turn_id.0.to_string();
        emit_compaction_lifecycle(
            self.progress,
            &CompactionLifecycleView::started(
                part_id,
                turn_id_text.clone(),
                started_summary(),
                started_at_ms,
            ),
        );
        self.active_started_at_ms = Some(started_at_ms);
        self.active_lifecycle_id = Some(lifecycle_id.clone());
        self.active_turn_id = Some(turn_id_text);
        // prepare 阶段一进来就把上一次的失败原因清空，因此这里必须把本次真实错误重新录进去：
        // 否则随后的 abort() 只能用默认文案「窗口轮转未通过门禁」，
        // 事件流里就再也看不到是便签渲染、还是 checkpoint 落库出的问题。
        let (checkpoint, prepared) =
            match self.build_prepared(messages, session_dir, notes, lifecycle_id, started_at_ms) {
                Ok(value) => value,
                Err(error) => {
                    self.active_failure_reason =
                        Some(format!("生成窗口交接 checkpoint 失败：{error:?}"));
                    axon_logger::warning(&format!(
                        "内联窗口轮转 prepare 失败：session={} thread={} error={error:?}",
                        self.request.session_id, self.request.run_session_id
                    ));
                    return Err(error);
                }
            };
        self.prepared = Some(prepared);
        Ok(checkpoint)
    }

    fn validate_memory_handoff(
        &mut self,
        _validation_mode: WindowRolloverValidationMode,
    ) -> AxonResult<()> {
        let result = (|| {
            let root = resolved_axon_root(&self.request.config_path).map_err(|error| {
                AxonError::runtime_failure(format!("解析 Axon 根目录失败: {error}"))
            })?;
            let session_dir = root.join("sessions").join(&self.request.session_id);
            let notes = SessionNotes::load_from_session(&session_dir)?
                .ok_or_else(|| AxonError::runtime_failure("会话便签尚未初始化"))?;
            SessionNotesRuntime::ensure_state_saved_for_window(&session_dir, notes.window_number)
        })();
        if let Err(error) = &result {
            /*
             * 便签尚未保存不是失败，而是一次可自愈的推迟：运行时会按 fallback 提示让模型
             * 补写便签，然后在同一轮的下一步重试。把它发布成失败行，用户每轮都会看到一条
             * 红色结论，而实际换窗随后就成功了。这里只留诊断日志，不产生用户可见事实。
             */
            self.deferred = true;
            self.active_failure_reason = None;
            axon_logger::debug(&format!(
                "内联窗口轮转推迟：session={} thread={} 原因=便签尚未保存 error={error:?}",
                self.request.session_id, self.request.run_session_id
            ));
        }
        result
    }

    fn current_window_id(&mut self) -> Option<String> {
        let window_id = resolved_axon_root(&self.request.config_path)
            .ok()
            .and_then(|root| {
                let session_dir = root.join("sessions").join(&self.request.session_id);
                SessionNotes::load_from_session(&session_dir).ok().flatten()
            })
            .and_then(|notes| notes.current_window_id)
            .unwrap_or_else(|| DEFAULT_WINDOW_ID.to_owned());
        Some(window_id)
    }

    fn commit(
        &mut self,
        messages: &[AgentModelMessage],
        checkpoint: &CanonicalCheckpoint,
        replacement: &CompactedHistory,
    ) -> AxonResult<()> {
        if super::run_cancelled(self.request) {
            return Err(AxonError::runtime_failure("agent_run_interrupted"));
        }
        let prepared = self
            .prepared
            .take()
            .ok_or_else(|| AxonError::runtime_failure("窗口轮转事务缺少待提交 checkpoint"))?;
        if prepared.checkpoint != *checkpoint {
            return Err(AxonError::runtime_failure(
                "窗口轮转 checkpoint 在提交前发生变化",
            ));
        }

        let compaction = axon_session::ThreadCompaction {
            history_json: serde_json::to_string(&replacement.messages).map_err(|error| {
                AxonError::runtime_failure(format!("活动窗口编码失败：{error}"))
            })?,
            checkpoint_text: checkpoint.as_str().to_owned(),
            through_sequence: 0,
            recorded_at_ms: now_ms(),
            boundary: None,
        };
        // 提交阶段的失败同样要带上真实原因：归档写入、Thread 投影安装、便签来源落库
        // 三处都可能单独失败，而它们回滚后留下的统一文案无法区分是哪一个。
        let (through_sequence, rollover) =
            match self.commit_projection(&prepared, messages, compaction) {
                Ok(value) => value,
                Err(error) => {
                    self.active_failure_reason = Some(format!("提交窗口归档与投影失败：{error:?}"));
                    axon_logger::warning(&format!(
                        "内联窗口轮转 commit 失败：session={} thread={} window=#{} error={error:?}",
                        self.request.session_id,
                        self.request.run_session_id,
                        prepared.current_window_number
                    ));
                    return Err(error);
                }
            };
        self.active_through_sequence = Some(through_sequence);
        self.active_checkpoint_text = checkpoint.as_str().to_owned();
        self.committed = Some(CommittedInlineWindowRollover {
            started_at_ms: prepared.started_at_ms,
            rollover,
            before_messages: messages.len(),
            after_messages: replacement.messages.len(),
        });
        Ok(())
    }

    fn complete(&mut self) {
        let Some(committed) = self.committed.take() else {
            return;
        };
        let duration_ms = committed.rollover.duration_ms;
        let turn_id = self.active_turn_id.take().unwrap_or_default();
        self.active_lifecycle_id = None;
        emit_compaction_lifecycle(
            self.progress,
            &CompactionLifecycleView::completed(
                compaction_part_id(&self.request.session_id, committed.rollover.window_number),
                turn_id,
                completed_summary(
                    committed.before_messages,
                    committed.after_messages,
                    duration_ms,
                ),
                Some(committed.started_at_ms),
                Some(duration_ms),
            ),
        );
        emit_context_rollover(
            self.progress,
            &context_rollover_fact(
                committed.rollover.window_number,
                committed.rollover.window_id.clone(),
                committed.rollover.previous_window_id.clone(),
                committed.rollover.archived_messages_count,
                CHECKPOINT_INJECTED_INTO_NEW_WINDOW,
            ),
        );
        self.active_started_at_ms = None;
    }

    fn publish_active_window(&mut self, _messages: &[AgentModelMessage]) -> AxonResult<()> {
        // 活动窗口投影只有 thread 一处：`commit` 已经把压缩快照连同窗口边界写进
        // thread 事件流，重启恢复读的就是它。这里不再维护第二份镜像，也不再需要
        // 把同一批消息按另一套边界重写一遍。
        if self.active_through_sequence.is_none() {
            return Ok(());
        }
        Ok(())
    }

    fn note_failure_reason(&mut self, reason: &str) {
        self.active_failure_reason = Some(reason.to_owned());
    }

    fn note_deferral(&mut self) {
        self.deferred = true;
    }

    fn abort(&mut self) {
        self.prepared = None;
        self.committed = None;
        let Some(started_at_ms) = self.active_started_at_ms.take() else {
            return;
        };
        let deferred = std::mem::take(&mut self.deferred);
        let turn_id = self.active_turn_id.take().unwrap_or_default();
        let lifecycle_id = self.active_lifecycle_id.take();
        let reason = self.active_failure_reason.take();
        if deferred {
            // 推迟不产生用户面事实：模型会在同一轮补写便签后重试，换窗随后成功。
            axon_logger::debug(&format!(
                "内联窗口轮转推迟，不发布失败事实：session={} thread={}",
                self.request.session_id, self.request.run_session_id
            ));
            return;
        }
        let reason = match reason {
            Some(reason) => reason,
            None => {
                // 走到这里说明失败原因没有被任何阶段记录下来：事件流只会有默认文案。
                // 换窗是会话自救的唯一动作，静默失败等于把会话钉死在满上下文，
                // 因此这里必须留一条带身份的诊断日志。
                axon_logger::warning(&format!(
                    "内联窗口轮转失败但未记录具体原因：session={} thread={}，已回落到默认文案",
                    self.request.session_id, self.request.run_session_id
                ));
                INLINE_ROLLOVER_ABORTED_REASON.to_owned()
            }
        };
        let Some(part_id) = lifecycle_id
            .as_deref()
            .and_then(compaction_part_id_from_lifecycle)
        else {
            axon_logger::warning(&format!(
                "内联窗口轮转失败但缺少轮转身份，无法发布失败事实：session={} thread={}",
                self.request.session_id, self.request.run_session_id
            ));
            return;
        };
        emit_compaction_lifecycle(
            self.progress,
            &CompactionLifecycleView::failed(
                part_id,
                turn_id,
                failed_summary(&reason),
                Some(started_at_ms),
                Some(now_ms().saturating_sub(started_at_ms)),
            ),
        );
    }
}

impl InlineWindowRollover<'_, '_> {
    fn commit_projection(
        &self,
        prepared: &PreparedInlineWindowRollover,
        messages: &[AgentModelMessage],
        compaction: axon_session::ThreadCompaction,
    ) -> AxonResult<(u64, WindowArchiveResult)> {
        let root =
            resolved_axon_root(&self.request.config_path).map_err(AxonError::runtime_failure)?;
        // Thread 事件流的键是 `sessions.current_run_id`，不是会话 ULID。
        // 这里曾经误用 `session_id`，导致每一次轮转都在读 Thread 时失败并整轮回滚；
        // 失败又只报默认的「未通过门禁」，所以现象是「换窗永远不成功、原因不明」。
        //
        // 换窗分界点必须对应摘要快照时刻的 thread：在归档写盘之前一次钉住快照与边界；
        // 归档后若并发追加触发 CAS 重试，重试只重读最新 thread 承载追加，分界点不前移。
        let prepared_projection =
            super::super::run_thread_store::prepare_active_compaction_projection(
                &root,
                &self.request.run_session_id,
                &super::super::run_session_store::run_persistence_assistant_part_id(self.request),
                compaction,
            )
            .map_err(|error| {
                axon_logger::warning(&format!(
                    "窗口轮转读取 Thread 快照失败：session={} thread={} error={error}",
                    self.request.session_id, self.request.run_session_id
                ));
                AxonError::runtime_failure(error)
            })?;
        let previous_notes = SessionNotes::load_from_session(&prepared.session_dir)?;
        let previous_archive = read_archive_snapshot(prepared)?;
        let rollover = WindowRolloverEngine::archive_active_window(
            &prepared.session_dir,
            prepared.current_window_number,
            prepared.previous_window_id.clone(),
            prepared.expected_revision,
            &prepared.lifecycle_id,
            messages,
            prepared.persisted_at_ms,
        )?;

        // 投影与「摘要来源落库」同属一次提交，任一步失败都整体回滚，
        // 不留下「窗口已推进但来源未知」的半状态。
        //
        // 顺序必须是「先落摘要来源，再装 Thread 投影」：整体回滚只覆盖 session 目录
        // （归档、notes、窗口身份），撤销不了已经写进 thread 的快照。若先装投影再落来源，
        // 来源失败时 thread 已指向新窗口、notes 却回滚到旧窗口，恢复侧会拿新窗口历史
        // 配旧窗口边界。把来源放前面，任一步失败时两侧都还停在换窗前。
        let source_result = {
            #[cfg(test)]
            let injected = FORCE_SOURCE_FAILURE.with(|flag| flag.replace(false));
            #[cfg(not(test))]
            let injected = false;
            if injected {
                Err("注入的摘要来源落库失败".to_owned())
            } else {
                super::record_checkpoint_source(
                    &prepared.session_dir,
                    prepared.checkpoint_source,
                    prepared.current_window_number,
                )
            }
        };
        let projection = source_result.and_then(|()| {
            install_compaction_projection_with_retry(self.request, &root, prepared_projection)
        });
        match projection {
            Ok(through_sequence) => Ok((through_sequence, rollover)),
            Err(error) => {
                let rollback = WindowRolloverEngine::rollback_active_window(
                    &prepared.session_dir,
                    prepared.current_window_number,
                    &prepared.lifecycle_id,
                    rollover.notes_revision,
                    previous_notes.as_ref(),
                    previous_archive.as_deref(),
                );
                Err(AxonError::runtime_failure(match rollback {
                    Ok(()) => {
                        format!("活动窗口投影或摘要来源落库失败，归档和窗口身份已回滚：{error}")
                    }
                    Err(rollback_error) => format!(
                        "活动窗口投影或摘要来源落库失败且窗口回滚失败：projection={error}，rollback={rollback_error:?}"
                    ),
                }))
            }
        }
    }
}

/// 安装活动窗口投影；序号冲突时重读最新 thread 再试一次，但轮内断点保持首份快照。
///
/// CAS 冲突的含义是「读到快照之后又有写入把 thread 推前了」，不是换窗失败：本轮要装的
/// 仍是同一份快照，重取序号即可落盘。只有非冲突错误才是真失败，也才该让调用方提高
/// 自动重试门槛（`note_auto_rollover_failure`）；把一次并发追加当成换窗失败，会把本轮
/// 历史钉在旧窗口，并且抬高后续所有自动换窗的门槛。
///
/// 重试只重读最新 thread 承载并发追加，`through_sequence` 与 `boundary` 固定沿用首份
/// 快照：边界若随重试前移，会把未进 `history_json` 的追加项误标成已覆盖，恢复时丢失。
fn install_compaction_projection_with_retry(
    request: &RunRequest,
    root: &std::path::Path,
    prepared: super::super::run_thread_store::PreparedActiveCompaction,
) -> Result<u64, String> {
    let through_sequence = prepared.through_sequence;
    let pinned_compaction = prepared.compaction.clone();
    match install_compaction_projection(request, root, prepared) {
        Err(error) if is_thread_sequence_conflict(&error) => {
            let retry_sequence = super::super::run_thread_store::thread_event_sequence_snapshot(
                root,
                &request.run_session_id,
            )
            .map_err(|retry_error| {
                format!("序号冲突后重取 Thread 事件序号失败：{retry_error}（首次冲突：{error}）")
            })?;
            axon_logger::warning(&format!(
                "窗口轮转投影序号冲突，已重取事件序号重试一次（分界点保持首份快照）：session={} thread={} retry={retry_sequence}",
                request.session_id, request.run_session_id
            ));
            let retry_expected = apply_stale_sequence_for_test(retry_sequence);
            super::super::run_thread_store::install_pinned_active_compaction(
                root,
                &request.run_session_id,
                retry_expected,
                pinned_compaction,
                through_sequence,
            )
        }
        result => result,
    }
}

/// 判断错误是否为 Thread 事件流的序号冲突（可恢复竞争），而不是真实写入失败。
fn is_thread_sequence_conflict(error: &str) -> bool {
    THREAD_SEQUENCE_CONFLICT_MARKERS
        .iter()
        .any(|marker| error.contains(marker))
}

/// 安装活动窗口投影；测试构建下可被 `FORCE_PROJECTION_FAILURE` 强制失败。
///
/// 抽成独立函数只为给补偿路径留一个可注入的失败点：生产路径一行不变，
/// 测试则能在「归档已写、投影未落」这个唯一危险窗口里验证回滚。
fn install_compaction_projection(
    request: &RunRequest,
    root: &std::path::Path,
    prepared: super::super::run_thread_store::PreparedActiveCompaction,
) -> Result<u64, String> {
    #[cfg(test)]
    {
        if FORCE_PROJECTION_FAILURE.with(|flag| flag.replace(false)) {
            return Err("注入的活动窗口投影失败".to_owned());
        }
    }
    let expected_sequence = apply_stale_sequence_for_test(prepared.expected_sequence);
    super::super::run_thread_store::install_prepared_active_compaction(
        root,
        &request.run_session_id,
        expected_sequence,
        prepared,
    )
}

fn apply_stale_sequence_for_test(expected_sequence: u64) -> u64 {
    #[cfg(test)]
    {
        stale_sequence_for_test(expected_sequence)
    }
    #[cfg(not(test))]
    {
        expected_sequence
    }
}

/// 测试注入：按 `FORCE_STALE_SEQUENCE` 把序号退一格，制造真实的 CAS 冲突。
#[cfg(test)]
fn stale_sequence_for_test(expected_sequence: u64) -> u64 {
    let remaining = FORCE_STALE_SEQUENCE.with(|counter| {
        let remaining = counter.get();
        counter.set(remaining.saturating_sub(1));
        remaining
    });
    if remaining > 0 {
        expected_sequence.saturating_sub(1)
    } else {
        expected_sequence
    }
}

fn read_archive_snapshot(prepared: &PreparedInlineWindowRollover) -> AxonResult<Option<Vec<u8>>> {
    WindowRolloverEngine::read_archive_snapshot(
        &prepared.session_dir,
        prepared.current_window_number,
    )
}

#[cfg(test)]
#[path = "inline_compaction_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "inline_compaction_missing_projection_tests.rs"]
mod missing_projection_tests;
