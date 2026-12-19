//! 跨轮次上下文装载性能、缓存前缀命中率与 token 费用压测。
//!
//! 口径：
//! - 每轮经真实 `ContextAssemblerRuntime::assemble_input` 装配完整 payload；
//! - 逐轮把 payload 的 messages 与 tools 投影成 canonical 字节序列，测量与上一轮的公共前缀占比；
//! - token 费用以 `estimated_history_tokens + estimated_tool_definition_tokens` 估算：
//!   * 基线（无缓存）每轮全量计费 = total_tokens；
//!   * 缓存后全价输入 = total_tokens - common_prefix_tokens；
//!   * 缓存读按 0.1x 计费的保守总成本 = 全价输入 + 0.1 * common_prefix_tokens。
//!
//! 运行：`cargo test --release -p axon-agent-runtime --test context_loading_perf_bench -- --ignored --nocapture`

use std::time::Instant;

use axon_agent_runtime::{
    AgentContextSnapshotInput, AgentModelMessage, AgentModelPayloadRuntime, AgentPaneGitState,
    AgentPaneProjection, AgentPaneProjectionInput, ContextAssemblerConfig, ContextAssemblerInput,
    ContextAssemblerRuntime, PromptCacheProviderWireFormat, RecentCommandState,
    estimated_history_tokens, estimated_tool_definition_tokens,
};
use axon_domain::{
    PaneId, PaneSecurityBadge, PaneSecurityBadgeLevel, PermissionSnapshotId, TokenBudget,
};

fn percentile(mut values: Vec<u128>, percent: usize) -> u128 {
    values.sort_unstable();
    let rank = (values.len() * percent).div_ceil(100).max(1);
    values[rank - 1]
}

fn pane_projection() -> AgentPaneProjection {
    AgentPaneProjection::from_input(AgentPaneProjectionInput {
        pane_id: PaneId(7),
        cwd: "E:\\zbg\\axon-code".to_owned(),
        shell_kind: "powershell".to_owned(),
        git_state: Some(AgentPaneGitState {
            branch: "master".to_owned(),
            dirty: true,
        }),
        recent_command: Some(RecentCommandState::new("cargo check", Some(101))),
        permission_snapshot_id: PermissionSnapshotId(42),
        backend_badge: PaneSecurityBadge {
            level: PaneSecurityBadgeLevel::Normal,
            label: "normal".to_owned(),
            reasons: Vec::new(),
        },
        runtime_cell: None,
        response: None,
        apply_execution: None,
    })
}

fn snapshot_input() -> AgentContextSnapshotInput {
    let shell_history = (0..24)
        .map(|index| {
            RecentCommandState::new(
                format!("cargo test --release -p axon-agent-runtime --lib module_{index}"),
                Some(if index % 7 == 0 { 101 } else { 0 }),
            )
        })
        .collect();
    AgentContextSnapshotInput {
        pane_id: PaneId(7),
        cwd: "E:\\zbg\\axon-code".to_owned(),
        git_state: Some(AgentPaneGitState {
            branch: "master".to_owned(),
            dirty: true,
        }),
        shell_history,
        command_activity: None,
        apply_history: Vec::new(),
        chat_history: Vec::new(),
        total_limit: TokenBudget::new(128_000).expect("budget"),
        reserved_for_tools: TokenBudget::new(4_096).expect("budget"),
    }
}

fn stable_context_messages() -> Vec<AgentModelMessage> {
    let soul = format!(
        "身份与分寸感：{}\n",
        "知性敏锐，工程与审美双重在线，严谨周全。"
    )
    .repeat(40);
    let agents = format!(
        "全局规则：- 不越权；- 最小改动；- 门禁全绿。{}\n",
        "【约束】"
    )
    .repeat(40);
    vec![
        AgentModelMessage::context(
            "system",
            format!("<assistant-profile-context>\n{soul}\n</assistant-profile-context>"),
        ),
        AgentModelMessage::context(
            "developer",
            format!("<user-agents-context>\n{agents}\n</user-agents-context>"),
        ),
    ]
}

fn workspace_stable_messages() -> Vec<AgentModelMessage> {
    let catalog = format!("- skill: 名称 / 触发场景 / 只读说明\n",).repeat(60);
    vec![AgentModelMessage::context(
        "developer",
        format!("<available-skills-context>\n{catalog}\n</available-skills-context>"),
    )]
}

/// 把 provider 可见输入投影为 canonical 字节序列，用于测公共前缀长度。
fn canonical_wire_bytes(
    messages: &[AgentModelMessage],
    tools: &[axon_agent_runtime::ModelToolDefinition],
) -> Vec<u8> {
    let mut out = Vec::new();
    // Provider 请求里 tools 与 system 同属静态前缀，位于会话消息之前；
    // 把 tools 放末尾会错误地把不变的静态前缀算成每轮断裂。
    for tool in tools {
        out.extend_from_slice(tool.qualified_name.as_bytes());
        out.push(b'\0');
        out.extend_from_slice(tool.description.as_bytes());
        out.push(b'\0');
        out.extend_from_slice(tool.schema_hash.as_bytes());
        out.push(b'\0');
        if let Ok(schema) = serde_json::to_vec(&tool.input_schema) {
            out.extend_from_slice(&schema);
        }
        out.push(b'\n');
    }
    out.push(b'\xff');
    for message in messages {
        out.extend_from_slice(message.role.as_bytes());
        out.push(b'\0');
        out.extend_from_slice(message.content.as_bytes());
        out.push(b'\n');
    }
    out
}

fn common_prefix_len(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right.iter())
        .take_while(|(a, b)| a == b)
        .count()
}

#[test]
#[ignore = "跨轮次上下文装载压测：cargo test --release -p axon-agent-runtime --test context_loading_perf_bench -- --ignored --nocapture"]
fn cross_turn_context_loading_perf() {
    let turns: usize = std::env::var("AXON_CTX_TURNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24);
    let stable_prefix = AgentModelPayloadRuntime.compile_stable_prefix();
    let stable_context = stable_context_messages();
    let workspace_stable = workspace_stable_messages();
    let mut history: Vec<AgentModelMessage> = Vec::new();

    let mut assembly_us = Vec::with_capacity(turns);
    let mut hit_rates = Vec::with_capacity(turns);
    let mut total_tokens_per_turn = Vec::with_capacity(turns);
    let mut uncached_tokens_per_turn = Vec::with_capacity(turns);
    let mut injected_per_turn = Vec::with_capacity(turns);
    let mut previous_wire: Option<Vec<u8>> = None;
    let mut baseline_cost_units: u64 = 0;
    let mut full_price_units: u64 = 0;
    let mut cache_read_cost_units: u64 = 0;

    for turn in 0..turns {
        let dynamic_context_messages = vec![AgentModelMessage::text(
            "user",
            format!("环境补充：当前时刻 2026-12-19T12:{:02}:00+08:00", turn),
        )];
        let input = ContextAssemblerInput {
            config: ContextAssemblerConfig {
                selected_skill_name: None,
                workspace_instruction_paths: Vec::new(),
            },
            snapshot_input: snapshot_input(),
            memory_recall_input: None,
            ledger_context: None,
            stable_prefix: stable_prefix.clone(),
            stable_context_messages: stable_context.clone(),
            workspace_stable_messages: workspace_stable.clone(),
            dynamic_context_messages,
            environment_context: None,
            history_messages: history.clone(),
            repo_structure: None,
            user_prompt: format!("第 {turn} 轮：继续推进上下文装载压测并复核前缀稳定性"),
            runtime_constraints: Some("execution_mode=direct; permission_snapshot=42".to_owned()),
            pane_projection: pane_projection(),
            additional_fragments: Vec::new(),
        };
        let started = Instant::now();
        let result = ContextAssemblerRuntime
            .assemble_input(input)
            .expect("assemble");
        assembly_us.push(started.elapsed().as_micros());
        injected_per_turn.push(result.payload.injected_context_messages.len());
        if turn < 3 {
            let markers = result
                .payload
                .injected_context_messages
                .iter()
                .map(|m| {
                    m.content
                        .trim_start()
                        .split('\n')
                        .next()
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>();
            println!("CTX turn={turn} injected_markers={markers:?}");
        }

        let wire = canonical_wire_bytes(&result.payload.messages, &result.payload.model_tools);
        let estimator_tokens = estimated_history_tokens(&result.payload.messages)
            + estimated_tool_definition_tokens(
                &result.payload.model_tools,
                PromptCacheProviderWireFormat::OpenAiCompatibleChat,
            );
        // 前缀字节与计费 token 必须用同一把尺子：canonical wire 字节 / 4 向上取整，
        // 否则把 estimator 的每消息固定开销和 canonical 字节混减会凭空造出每轮约 900 token 的假增量。
        let total_tokens = wire.len().div_ceil(4) as u64;
        baseline_cost_units += total_tokens;
        if let Some(previous) = previous_wire.as_ref() {
            let common = common_prefix_len(previous, &wire);
            let common_tokens = common.div_ceil(4) as u64;
            let uncached = total_tokens.saturating_sub(common_tokens);
            hit_rates.push((common * 10_000 / previous.len().max(1)) as u64);
            total_tokens_per_turn.push(total_tokens);
            uncached_tokens_per_turn.push(uncached);
            full_price_units += uncached;
            cache_read_cost_units += uncached + common_tokens / 10;
            if turn == 1 {
                println!(
                    "CTX estimator_sanity turn=1 estimator={estimator_tokens} canonical={total_tokens}"
                );
            }
        }
        previous_wire = Some(wire);

        history.extend(result.payload.injected_context_messages.iter().cloned());
        history.push(AgentModelMessage::text(
            "user",
            format!("第 {turn} 轮：继续推进上下文装载压测并复核前缀稳定性"),
        ));
        history.push(AgentModelMessage::text(
            "assistant",
            format!(
                "第 {turn} 轮已完成分析与装配，上下文快照分节数={}，保持缓存前缀稳定。{}",
                result.payload.context_section_count, "已核对工具表与稳定上下文顺序。"
            ),
        ));
    }

    let mean_hit_bp = hit_rates.iter().sum::<u64>() / hit_rates.len().max(1) as u64;
    let min_hit_bp = hit_rates.iter().copied().min().unwrap_or(0);
    println!(
        "CTX assembly_us p50={} p95={} turns={}",
        percentile(assembly_us.clone(), 50),
        percentile(assembly_us, 95),
        turns
    );
    println!(
        "CTX prefix_hit mean_bp={mean_hit_bp} min_bp={min_hit_bp} mean_pct={:.4} min_pct={:.4}",
        mean_hit_bp as f64 / 100.0,
        min_hit_bp as f64 / 100.0
    );
    println!(
        "CTX tokens total_per_turn_p50={} uncached_per_turn_p50={}",
        percentile(
            total_tokens_per_turn.iter().map(|v| *v as u128).collect(),
            50
        ),
        percentile(
            uncached_tokens_per_turn
                .iter()
                .map(|v| *v as u128)
                .collect(),
            50
        )
    );
    println!(
        "CTX injected_per_turn_min={} max={}",
        injected_per_turn.iter().copied().min().unwrap_or(0),
        injected_per_turn.iter().copied().max().unwrap_or(0)
    );
    println!(
        "CTX cost baseline={baseline_cost_units} full_price={full_price_units} ratio={:.2}x cache_read_0p1={cache_read_cost_units} ratio={:.2}x",
        baseline_cost_units as f64 / full_price_units.max(1) as f64,
        baseline_cost_units as f64 / cache_read_cost_units.max(1) as f64,
    );
    assert!(
        min_hit_bp >= 9_900,
        "跨轮缓存前缀命中率低于 99%：min_bp={min_hit_bp}"
    );
    assert!(
        baseline_cost_units >= full_price_units.saturating_mul(100),
        "全价输入 token 降费未达 100x：baseline={baseline_cost_units} full_price={full_price_units}"
    );
}
