//! Cron 有界脚本执行器。
//!
//! 本模块是 cron 脚本任务唯一的执行入口：调用方提交一段脚本正文，执行器在平台原生
//! shell 中运行它，并按固定预算收口。预算分三层：
//!
//! - 时间：默认 30 分钟墙钟上限，超时后回收整棵子进程树；
//! - 体积：stdout / stderr 各自最多保留 64 KiB，超出部分继续排空但丢弃，并在结果中
//!   显式标注截断；
//! - 管道：stdout / stderr 自子进程启动即由独立线程并发排空；父壳退出后若仍有后代占着
//!   管道，最多等待一个短宽限期就回收进程树并返回，不会无限挂起。
//!
//! 平台机制：
//!
//! - Windows：通过 `pwsh` 执行，启动前注入 UTF-8 输出设置；进程树回收复用
//!   [`axon_process::ManagedProcessTree`]（Job Object + `KILL_ON_JOB_CLOSE`），围栏
//!   失效时退回 `taskkill /T /F`。
//! - Unix：通过 `sh -c` 执行，子进程被放入独立进程组；回收复用
//!   [`axon_process::configure_managed_process_group`] 与进程组信号（先 TERM 后 KILL）。
//!
//! 输出一律按严格 UTF-8 解码；无效 UTF-8 是错误，不做有损替换。

use std::{
    io::{self, ErrorKind, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// 默认脚本墙钟上限：30 分钟。
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 单条流默认保留上限：64 KiB。
const DEFAULT_STREAM_LIMIT: usize = 64 * 1024;
/// 父壳退出后等待管道关闭的宽限期。
const DRAIN_LINGER: Duration = Duration::from_millis(250);
/// 主循环轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// 单次读取块大小。
const READ_CHUNK_BYTES: usize = 8 * 1024;
/// 终止后等待直接子进程退出的上限。
const REAP_GRACE: Duration = Duration::from_secs(2);

/// 超时收口时附带的单流输出摘录上限：够看清最后一步，不把错误文本撑爆。
const OUTPUT_EXCERPT_CHARS: usize = 1024;
/// Windows PowerShell 的 UTF-8 输出设置，与 cron Agent 执行保持同一口径。
#[cfg(windows)]
const POWERSHELL_UTF8_PREAMBLE: &str = "$utf8 = [System.Text.UTF8Encoding]::new($false); [Console]::OutputEncoding = $utf8; $OutputEncoding = $utf8;";

/// 执行一段 cron 脚本，返回按预算截断后的标准输出。
///
/// 成功时返回 stdout 文本；stdout 超出保留上限时会在末尾追加显式截断说明。
/// 失败时返回带退出码（或信号）与输出摘要的中文错误。
pub(super) fn execute_script(script: &str, cwd: Option<&Path>) -> Result<String, String> {
    execute_script_with_limits(script, cwd, ScriptLimits::default())
}

/// 可注入的执行预算。
///
/// 生产路径使用 [`ScriptLimits::default`]；测试通过短超时与低体积预算验证边界行为。
#[derive(Clone, Copy, Debug)]
struct ScriptLimits {
    timeout: Duration,
    stream_limit: usize,
    drain_linger: Duration,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            stream_limit: DEFAULT_STREAM_LIMIT,
            drain_linger: DRAIN_LINGER,
        }
    }
}

/// 被排空的那条流。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StreamKind {
    Stdout,
    Stderr,
}

impl StreamKind {
    /// 面向用户的流名称。
    const fn label(self) -> &'static str {
        match self {
            Self::Stdout => "标准输出",
            Self::Stderr => "标准错误",
        }
    }

    /// 读取线程名，保持 ASCII 便于诊断。
    const fn thread_name(self) -> &'static str {
        match self {
            Self::Stdout => "cron-script-stdout",
            Self::Stderr => "cron-script-stderr",
        }
    }

    /// 按流选择对应缓冲区。
    fn buffer_mut<'a>(
        self,
        stdout: &'a mut StreamBuffer,
        stderr: &'a mut StreamBuffer,
    ) -> &'a mut StreamBuffer {
        match self {
            Self::Stdout => stdout,
            Self::Stderr => stderr,
        }
    }
}

/// 读取线程上报的事件。
enum DrainEvent {
    /// 一块原始字节；预算裁剪由主线程统一执行。
    Chunk { stream: StreamKind, bytes: Vec<u8> },
    /// 该流已读到 EOF。
    Closed(StreamKind),
    /// 该流读取失败。
    Failed { stream: StreamKind, message: String },
}

/// 单条流的保留缓冲区。
struct StreamBuffer {
    stream: StreamKind,
    limit: usize,
    bytes: Vec<u8>,
    truncated: bool,
    closed: bool,
    read_error: Option<String>,
}

impl StreamBuffer {
    fn new(stream: StreamKind, limit: usize) -> Self {
        Self {
            stream,
            limit,
            bytes: Vec::new(),
            truncated: false,
            closed: false,
            read_error: None,
        }
    }

    /// 追加一块输出；超出上限的部分丢弃并标记截断。
    fn push(&mut self, chunk: &[u8]) {
        let remaining = self.limit.saturating_sub(self.bytes.len());
        if remaining >= chunk.len() {
            self.bytes.extend_from_slice(chunk);
        } else {
            self.bytes.extend_from_slice(&chunk[..remaining]);
            self.truncated = true;
        }
    }

    /// 严格按 UTF-8 解码；截断可能切开多字节字符，只允许裁掉末尾不完整序列。
    fn render_text(&self) -> Result<String, String> {
        let bytes = if self.truncated {
            trim_incomplete_utf8(&self.bytes)
        } else {
            self.bytes.as_slice()
        };
        let label = self.stream.label();
        let offset = std::str::from_utf8(bytes).map_err(|error| {
            let valid_up_to = error.valid_up_to();
            format!("脚本{label}不是有效的 UTF-8（字节偏移 {valid_up_to}）")
        })?;
        if self.truncated {
            let limit = self.limit;
            Ok(format!("{offset}\n[输出已截断：超过 {limit} 字节上限]"))
        } else {
            Ok(offset.to_owned())
        }
    }
}

/// 裁掉截断留下的 UTF-8 不完整尾序列；真实非法字节保持原样交给解码报错。
fn trim_incomplete_utf8(bytes: &[u8]) -> &[u8] {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes,
        Err(error) if error.error_len().is_none() => &bytes[..error.valid_up_to()],
        Err(_) => bytes,
    }
}

/// 从已排空的缓冲区里取一段尾部摘录；非法 UTF-8 或空输出时返回 `None`。
fn output_excerpt(buffer: &StreamBuffer) -> Option<String> {
    let text = buffer.render_text().ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let total = trimmed.chars().count();
    Some(
        trimmed
            .chars()
            .skip(total.saturating_sub(OUTPUT_EXCERPT_CHARS))
            .collect(),
    )
}

/// 带显式预算的执行入口。
fn execute_script_with_limits(
    script: &str,
    cwd: Option<&Path>,
    limits: ScriptLimits,
) -> Result<String, String> {
    let mut command = shell_command(script);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    axon_process::configure_managed_process_group(&mut command);

    let mut child = command
        .spawn()
        .map_err(|error| format!("启动脚本失败：{error}"))?;
    let pid = child.id();
    let mut tree = Some(axon_process::ManagedProcessTree::adopt(&child));
    let (stdout_pipe, stderr_pipe) = match (child.stdout.take(), child.stderr.take()) {
        (Some(stdout), Some(stderr)) => (stdout, stderr),
        _ => {
            terminate_child(&mut tree, &mut child);
            return Err("脚本输出管道初始化失败".to_owned());
        }
    };

    let (sender, receiver) = mpsc::channel();
    let stdout_reader = match spawn_stream_reader(StreamKind::Stdout, stdout_pipe, sender.clone()) {
        Ok(handle) => handle,
        Err(error) => {
            drop(sender);
            terminate_child(&mut tree, &mut child);
            return Err(format!("启动标准输出读取线程失败：{error}"));
        }
    };
    let stderr_reader = match spawn_stream_reader(StreamKind::Stderr, stderr_pipe, sender) {
        Ok(handle) => handle,
        Err(error) => {
            terminate_child(&mut tree, &mut child);
            let _ = stdout_reader.join();
            return Err(format!("启动标准错误读取线程失败：{error}"));
        }
    };

    let mut stdout_buffer = StreamBuffer::new(StreamKind::Stdout, limits.stream_limit);
    let mut stderr_buffer = StreamBuffer::new(StreamKind::Stderr, limits.stream_limit);
    let started = Instant::now();
    let mut exit_status: Option<ExitStatus> = None;
    let mut linger_started: Option<Instant> = None;
    let mut reclaimed_after_exit = false;

    loop {
        if exit_status.is_none() && started.elapsed() >= limits.timeout {
            terminate_child(&mut tree, &mut child);
            drain_until(
                &receiver,
                &mut stdout_buffer,
                &mut stderr_buffer,
                limits.drain_linger,
            );
            join_reader(stdout_reader, stdout_buffer.closed);
            join_reader(stderr_reader, stderr_buffer.closed);
            let timeout = describe_timeout(limits.timeout);
            let mut detail = String::new();
            if let Some(stderr) = output_excerpt(&stderr_buffer) {
                detail.push_str(&format!("；标准错误尾部：{stderr}"));
            }
            if let Some(stdout) = output_excerpt(&stdout_buffer) {
                detail.push_str(&format!("；标准输出尾部：{stdout}"));
            }
            return Err(format!(
                "脚本执行超时（上限 {timeout}），已回收整棵子进程树{detail}"
            ));
        }

        if exit_status.is_some() {
            if stdout_buffer.closed && stderr_buffer.closed {
                break;
            }
            let linger = linger_started.get_or_insert_with(Instant::now);
            if linger.elapsed() >= limits.drain_linger {
                if reclaimed_after_exit {
                    break;
                }
                reclaim_after_shell_exit(tree.take(), pid);
                reclaimed_after_exit = true;
                *linger = Instant::now();
            }
        }

        match receiver.recv_timeout(POLL_INTERVAL) {
            Ok(event) => {
                apply_event(event, &mut stdout_buffer, &mut stderr_buffer);
                // 排空此刻已到达的块：单轮只取一块会被 10ms 轮询节流到 ~800 KiB/s，
                // 高速输出会全部堆在无界通道里。缓冲区自有 64 KiB 上限，排空不放大内存。
                while let Ok(event) = receiver.try_recv() {
                    apply_event(event, &mut stdout_buffer, &mut stderr_buffer);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                stdout_buffer.closed = true;
                stderr_buffer.closed = true;
            }
        }

        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => exit_status = Some(status),
                Ok(None) => {}
                Err(error) => {
                    terminate_child(&mut tree, &mut child);
                    return Err(format!("等待脚本进程失败：{error}"));
                }
            }
        }
    }

    join_reader(stdout_reader, stdout_buffer.closed);
    join_reader(stderr_reader, stderr_buffer.closed);

    if let Some(message) = stdout_buffer.read_error.as_deref() {
        return Err(format!("读取脚本标准输出失败：{message}"));
    }
    if let Some(message) = stderr_buffer.read_error.as_deref() {
        return Err(format!("读取脚本标准错误失败：{message}"));
    }

    let stdout_text = stdout_buffer.render_text()?;
    let stderr_text = stderr_buffer.render_text()?;

    let Some(status) = exit_status else {
        return Err("脚本进程状态不可用".to_owned());
    };
    if status.success() {
        return Ok(stdout_text);
    }

    let detail = if !stderr_text.trim().is_empty() {
        stderr_text
    } else if !stdout_text.trim().is_empty() {
        stdout_text
    } else {
        "脚本没有任何输出".to_owned()
    };
    Err(format!("{}：{detail}", exit_description(&status)))
}

/// 构造平台 shell 命令。
fn shell_command(script: &str) -> Command {
    #[cfg(windows)]
    {
        let mut command = axon_process::non_interactive_command("pwsh");
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("{POWERSHELL_UTF8_PREAMBLE}\n{script}"));
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = axon_process::non_interactive_command("sh");
        command.arg("-c").arg(script);
        command
    }
}

/// 启动单条流的读取线程；spawn 后立即开始排空，避免管道写满阻塞脚本。
fn spawn_stream_reader(
    stream: StreamKind,
    mut pipe: impl Read + Send + 'static,
    sender: Sender<DrainEvent>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(stream.thread_name().to_owned())
        .spawn(move || {
            let mut chunk = [0u8; READ_CHUNK_BYTES];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        let event = DrainEvent::Chunk {
                            stream,
                            bytes: chunk[..read].to_vec(),
                        };
                        if sender.send(event).is_err() {
                            return;
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(error) => {
                        let _ = sender.send(DrainEvent::Failed {
                            stream,
                            message: error.to_string(),
                        });
                        return;
                    }
                }
            }
            let _ = sender.send(DrainEvent::Closed(stream));
        })
}

/// 把事件写入对应缓冲区。
fn apply_event(event: DrainEvent, stdout: &mut StreamBuffer, stderr: &mut StreamBuffer) {
    match event {
        DrainEvent::Chunk { stream, bytes } => stream.buffer_mut(stdout, stderr).push(&bytes),
        DrainEvent::Closed(stream) => stream.buffer_mut(stdout, stderr).closed = true,
        DrainEvent::Failed { stream, message } => {
            let buffer = stream.buffer_mut(stdout, stderr);
            buffer.closed = true;
            buffer.read_error = Some(message);
        }
    }
}

/// 在给定宽限期内继续收事件；超时由调用方接手回收。
fn drain_until(
    receiver: &Receiver<DrainEvent>,
    stdout: &mut StreamBuffer,
    stderr: &mut StreamBuffer,
    linger: Duration,
) {
    let started = Instant::now();
    while !(stdout.closed && stderr.closed) && started.elapsed() < linger {
        let remaining = linger.saturating_sub(started.elapsed());
        match receiver.recv_timeout(POLL_INTERVAL.min(remaining)) {
            Ok(event) => {
                apply_event(event, stdout, stderr);
                while let Ok(event) = receiver.try_recv() {
                    apply_event(event, stdout, stderr);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                stdout.closed = true;
                stderr.closed = true;
            }
        }
    }
}

/// 终止整棵进程树并等待直接子进程退出；等待有界，绝不挂死调用方。
fn terminate_child(tree: &mut Option<axon_process::ManagedProcessTree>, child: &mut Child) {
    if let Some(mut fence) = tree.take() {
        let _ = fence.terminate(child);
    }
    let _ = child.kill();
    let _ = reap_child_bounded(child, REAP_GRACE);
}

/// 以固定上限轮询直接子进程退出。
fn reap_child_bounded(child: &mut Child, grace: Duration) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => return None,
        }
        if started.elapsed() >= grace {
            return None;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// 父壳已退出但管道仍被后代占用时的回收路径。
///
/// Windows 侧关闭 Job 句柄即命中 `KILL_ON_JOB_CLOSE`，作业内残留进程由内核回收；
/// Unix 侧围栏为空，必须按进程组显式发信号；即使组长已退出，进程组信号仍能覆盖
/// 占着管道的后代。
fn reclaim_after_shell_exit(tree: Option<axon_process::ManagedProcessTree>, pid: u32) {
    // Windows：关闭 Job 句柄即命中 `KILL_ON_JOB_CLOSE`，作业内残留进程由内核回收。
    // Unix 侧围栏为空（ManagedProcessTree 无可析构字段），只能按进程组显式发信号。
    #[cfg(windows)]
    drop(tree);
    #[cfg(not(windows))]
    let _ = tree;
    #[cfg(unix)]
    {
        let _ = axon_process::terminate_managed_process_tree_by_pid(pid);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// 读取线程正常收尾；未关闭的线程直接分离，保证调用方在预算内返回。
fn join_reader(handle: JoinHandle<()>, closed: bool) {
    if closed {
        let _ = handle.join();
    }
}

/// 退出码或信号的人话描述。
#[cfg(unix)]
fn exit_description(status: &ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    match status.code() {
        Some(code) => format!("脚本退出码为 {code}"),
        None => status.signal().map_or_else(
            || "脚本异常终止".to_owned(),
            |signal| format!("脚本被信号 {signal} 终止"),
        ),
    }
}

/// 退出码或信号的人话描述。
#[cfg(not(unix))]
fn exit_description(status: &ExitStatus) -> String {
    status.code().map_or_else(
        || "脚本异常终止".to_owned(),
        |code| format!("脚本退出码为 {code}"),
    )
}

/// 超时上限的可读写法：整秒用秒，其余用毫秒。
fn describe_timeout(timeout: Duration) -> String {
    if timeout.subsec_millis() == 0 && timeout.as_secs() > 0 {
        format!("{} 秒", timeout.as_secs())
    } else {
        format!("{} 毫秒", timeout.as_millis())
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
