//! `script` 模块的有界执行回归测试。
//!
//! 测试一律使用注入的短超时与低体积预算，避免触碰真实 30 分钟上限与 64 KiB 配置。

use std::time::{Duration, Instant};

use super::*;

/// 构造测试预算。
fn test_limits(timeout: Duration, stream_limit: usize) -> ScriptLimits {
    ScriptLimits {
        timeout,
        stream_limit,
        drain_linger: Duration::from_millis(200),
    }
}

#[test]
fn default_budget_is_64_kib_and_30_minutes() {
    let defaults = ScriptLimits::default();
    assert_eq!(defaults.stream_limit, DEFAULT_STREAM_LIMIT);
    assert_eq!(defaults.stream_limit, 64 * 1024);
    assert_eq!(defaults.timeout, DEFAULT_TIMEOUT);
    assert_eq!(defaults.timeout, Duration::from_secs(30 * 60));
}

#[test]
fn utf8_stdout_success_is_returned_verbatim() {
    #[cfg(windows)]
    let script = r#"$bytes = [System.Text.Encoding]::UTF8.GetBytes('你好，世界'); $stream = [Console]::OpenStandardOutput(); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush()"#;
    #[cfg(not(windows))]
    let script = r#"printf '你好，世界'"#;

    let output =
        execute_script_with_limits(script, None, test_limits(Duration::from_secs(30), 4096))
            .expect("UTF-8 脚本应成功");

    assert_eq!(output, "你好，世界");
}

#[test]
fn non_zero_exit_reports_code_and_stderr() {
    #[cfg(windows)]
    let script = r#"$bytes = [System.Text.Encoding]::UTF8.GetBytes('凭证缺失'); $stream = [Console]::OpenStandardError(); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush(); exit 7"#;
    #[cfg(not(windows))]
    let script = r#"printf '凭证缺失' >&2; exit 7"#;

    let error =
        execute_script_with_limits(script, None, test_limits(Duration::from_secs(30), 4096))
            .expect_err("非零退出必须失败");

    assert!(error.contains('7'), "错误必须携带退出码：{error}");
    assert!(error.contains("凭证缺失"), "错误必须携带 stderr：{error}");
}

#[test]
fn non_zero_with_empty_stderr_falls_back_to_stdout() {
    #[cfg(windows)]
    let script = r#"$bytes = [System.Text.Encoding]::UTF8.GetBytes('仅标准输出'); $stream = [Console]::OpenStandardOutput(); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush(); exit 9"#;
    #[cfg(not(windows))]
    let script = r#"printf '仅标准输出'; exit 9"#;

    let error =
        execute_script_with_limits(script, None, test_limits(Duration::from_secs(30), 4096))
            .expect_err("非零退出必须失败");

    assert!(error.contains('9'), "错误必须携带退出码：{error}");
    assert!(
        error.contains("仅标准输出"),
        "stderr 为空时必须回退 stdout：{error}"
    );
    assert!(
        !error.contains("没有任何输出"),
        "有 stdout 时不得声称没有输出：{error}"
    );
}

#[test]
fn stdout_over_budget_is_truncated_with_notice() {
    #[cfg(windows)]
    let script = r#"$bytes = [System.Text.Encoding]::ASCII.GetBytes('a' * 4096); $stream = [Console]::OpenStandardOutput(); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush()"#;
    #[cfg(not(windows))]
    let script = r#"awk 'BEGIN { for (i = 0; i < 4096; i++) printf "a" }'"#;

    let output =
        execute_script_with_limits(script, None, test_limits(Duration::from_secs(30), 1024))
            .expect("超量输出本身仍是成功执行");

    let notice_at = output.find('\n').expect("截断说明应以换行分隔");
    assert_eq!(notice_at, 1024, "只保留预算内字节：{notice_at}");
    assert!(
        output[notice_at..].contains("已截断"),
        "必须显式标注截断：{output}"
    );
    assert_eq!(output.matches('a').count(), 1024, "不得保留超量部分");
    assert!(output.len() < 4096, "结果不得等于原始输出长度");
}

#[test]
fn stderr_over_budget_is_truncated_with_notice() {
    #[cfg(windows)]
    let script = r#"$bytes = [System.Text.Encoding]::ASCII.GetBytes('b' * 4096); $stream = [Console]::OpenStandardError(); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush(); exit 3"#;
    #[cfg(not(windows))]
    let script = r#"awk 'BEGIN { for (i = 0; i < 4096; i++) printf "b" }' >&2; exit 3"#;

    let error =
        execute_script_with_limits(script, None, test_limits(Duration::from_secs(30), 1024))
            .expect_err("非零退出必须失败");

    assert!(error.contains('3'), "错误必须携带退出码：{error}");
    assert!(error.contains("已截断"), "stderr 超量必须显式标注：{error}");
    assert_eq!(error.matches('b').count(), 1024, "stderr 只保留预算内字节");
}

#[test]
fn invalid_utf8_output_is_rejected() {
    #[cfg(windows)]
    let script = r#"$bytes = [byte[]]@(102, 128, 111); $stream = [Console]::OpenStandardOutput(); $stream.Write($bytes, 0, $bytes.Length); $stream.Flush()"#;
    #[cfg(not(windows))]
    let script = r#"printf 'f\200o'"#;

    let error =
        execute_script_with_limits(script, None, test_limits(Duration::from_secs(30), 4096))
            .expect_err("无效 UTF-8 必须失败");

    assert!(error.contains("UTF-8"), "错误必须说明编码问题：{error}");
    assert!(!error.contains("�"), "不得做有损替换：{error}");
}

#[test]
fn timeout_reclaims_entire_process_tree() {
    let dir = tempfile::tempdir().expect("临时目录应可创建");
    let pid_path = dir.path().join("child.pid");
    let display = pid_path.display().to_string().replace('\'', "''");
    #[cfg(windows)]
    let script = format!(
        "$p = [System.Diagnostics.Process]::Start('cmd.exe','/c ping -n 31 127.0.0.1 >nul')\nSet-Content -LiteralPath '{display}' -Value $p.Id\nStart-Sleep -Seconds 30"
    );
    #[cfg(not(windows))]
    let script = format!("sleep 30 & echo $! > '{display}'; wait");
    // 超时必须覆盖「pwsh 冷启动 + .NET Process.Start + Set-Content 落盘」的最坏耗时：
    // 并行满载下 5 秒预算会被击穿（2026-12-14 全仓回归实测 PID 文件未写出），
    // 一旦击穿，超时回收就发生在落盘之前，断言必然失败，属于测试预算问题而非产品缺陷。
    #[cfg(windows)]
    let timeout = Duration::from_secs(12);
    #[cfg(not(windows))]
    let timeout = Duration::from_millis(800);

    let started = Instant::now();
    let error = execute_script_with_limits(&script, None, test_limits(timeout, 4096))
        .expect_err("超时脚本必须失败");
    let elapsed = started.elapsed();

    assert!(error.contains("超时"), "错误必须显式说明超时：{error}");
    assert!(
        elapsed < Duration::from_secs(25),
        "超时必须收敛，实际耗时 {elapsed:?}"
    );

    let pid_text = std::fs::read_to_string(&pid_path).expect("子进程应已写入 PID 文件");
    let pid: u32 = pid_text.trim().parse().expect("PID 文件应为整数");
    wait_until_dead(pid);
}

#[test]
fn orphaned_pipe_holder_does_not_block_return() {
    #[cfg(windows)]
    let script =
        r#"cmd.exe /c "start /b ping -n 31 127.0.0.1 >nul"; [Console]::Out.Write('started')"#;
    #[cfg(not(windows))]
    let script = r#"sleep 30 & printf 'started'"#;

    let started = Instant::now();
    let output = execute_script_with_limits(
        script,
        None,
        ScriptLimits {
            timeout: Duration::from_secs(10),
            stream_limit: 4096,
            drain_linger: Duration::from_millis(150),
        },
    )
    .expect("父壳退出后应正常收口");
    let elapsed = started.elapsed();

    assert!(output.contains("started"), "已产生的输出不应丢失：{output}");
    // 后代自然结束要 30 秒；上限留到 15 秒仍能区分「正常收口」与「被后代拖住」，
    // 同时给并行满载下的 taskkill 与两个 linger 周期留出余量。
    assert!(
        elapsed < Duration::from_secs(15),
        "占管道的后代不得拖住返回，实际耗时 {elapsed:?}"
    );
}

/// 判断进程是否仍存活。
fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let filter = format!("PID eq {pid}");
        std::process::Command::new("tasklist")
            .args(["/FI", filter.as_str(), "/NH", "/FO", "CSV"])
            .output()
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// 等待进程消失；超时回收失败时直接失败测试。
fn wait_until_dead(pid: u32) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if !process_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("超时回收后子进程 {pid} 仍然存活");
}
