#!/usr/bin/env python3
"""按会话汇总 prompt cache 命中情况。

输入是运行时落盘的 `data/prompt-cache-metrics/samples-YYYY-MM-DD.jsonl` 分片，每行一次
provider 请求的缓存形状与实测用量。脚本只做聚合，不写任何文件：

* 累计命中率 = Σ cachedInputTokens / Σ totalInputTokens（口径与 usage 归一化一致）；
* 前缀稳定率 = 非断裂原因（first_request / history_appended / exact_replay）的请求占比；
* 断点覆盖 = cacheBreakpointCoverageBasisPoints 的均值，反映有多少历史落在断点之前；
* 首调命中也 = 会话最早一次请求的 cachedInputTokens / totalInputTokens，对应
  `first_call_warm_ratio`：3 到 5 步的短会话如果首调全冷，累计命中率有固定上限。

会话按 `sessionFingerprint` 聚合（16 位指纹，原文不落盘）；没有该字段的旧样本归入
"(无会话指纹)" 一组，仍参与总计。
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from collections import defaultdict
from pathlib import Path

STABLE_REASONS = frozenset({"first_request", "history_appended", "exact_replay"})
UNKNOWN_SESSION = "(无会话指纹)"
DEFAULT_SUBDIR = Path("data") / "prompt-cache-metrics"


def default_metrics_dir() -> Path:
    """返回默认遥测目录：运行态根下的 data/prompt-cache-metrics。"""
    root = os.environ.get("AXON_RUNTIME_ROOT")
    if root:
        return Path(root) / DEFAULT_SUBDIR
    return Path.home() / ".axon" / DEFAULT_SUBDIR


def iter_samples(directory: Path):
    """按文件名顺序逐行读取全部样本分片，跳过损坏行。"""
    for path in sorted(directory.glob("samples-*.jsonl")):
        with path.open("r", encoding="utf-8") as handle:
            for line in handle:
                line = line.strip()
                if not line:
                    continue
                try:
                    yield json.loads(line)
                except json.JSONDecodeError:
                    continue


def within_window(sample: dict, since_ms: int) -> bool:
    if since_ms <= 0:
        return True
    return int(sample.get("sampledAtMs") or 0) >= since_ms


def new_bucket() -> dict:
    return {
        "requests": 0,
        "total_input_tokens": 0,
        "cached_input_tokens": 0,
        "stable_requests": 0,
        "coverage_basis_points_sum": 0,
        "coverage_rows": 0,
        "first_sampled_at_ms": None,
        "first_total_input_tokens": 0,
        "first_cached_input_tokens": 0,
        "static_prefix_tokens_sum": 0,
        "conversation_tokens_sum": 0,
        "composition_rows": 0,
        "system_blocks": defaultdict(int),
        "breaks": defaultdict(int),
    }


def add_sample(bucket: dict, sample: dict) -> None:
    bucket["requests"] += 1
    total_input_tokens = int(sample.get("totalInputTokens") or 0)
    cached_input_tokens = int(sample.get("cachedInputTokens") or 0)
    bucket["total_input_tokens"] += total_input_tokens
    bucket["cached_input_tokens"] += cached_input_tokens
    sampled_at_ms = int(sample.get("sampledAtMs") or 0)
    if bucket["first_sampled_at_ms"] is None or sampled_at_ms < bucket["first_sampled_at_ms"]:
        bucket["first_sampled_at_ms"] = sampled_at_ms
        bucket["first_total_input_tokens"] = total_input_tokens
        bucket["first_cached_input_tokens"] = cached_input_tokens
    reason = str(sample.get("cacheBreakReason") or "unknown")
    bucket["breaks"][reason] += 1
    if reason in STABLE_REASONS:
        bucket["stable_requests"] += 1
    coverage = sample.get("cacheBreakpointCoverageBasisPoints")
    if coverage is not None:
        bucket["coverage_basis_points_sum"] += int(coverage)
        bucket["coverage_rows"] += 1
    prefix = sample.get("staticPrefixTokens")
    conversation = sample.get("conversationTokens")
    if prefix is not None and conversation is not None:
        bucket["static_prefix_tokens_sum"] += int(prefix)
        bucket["conversation_tokens_sum"] += int(conversation)
        bucket["composition_rows"] += 1
    blocks = sample.get("systemBlockFingerprints")
    if isinstance(blocks, list) and blocks:
        bucket["system_blocks"][tuple(blocks)] += 1


def hit_rate(bucket: dict) -> float:
    total = bucket["total_input_tokens"]
    return 0.0 if total <= 0 else bucket["cached_input_tokens"] * 100.0 / total


def stability_rate(bucket: dict) -> float:
    requests = bucket["requests"]
    return 0.0 if requests <= 0 else bucket["stable_requests"] * 100.0 / requests


def coverage_rate(bucket: dict) -> float:
    rows = bucket["coverage_rows"]
    return 0.0 if rows <= 0 else bucket["coverage_basis_points_sum"] / rows / 100.0


def first_call_warm(bucket: dict) -> float:
    total = bucket["first_total_input_tokens"]
    return 0.0 if total <= 0 else bucket["first_cached_input_tokens"] * 100.0 / total


def mean_static_prefix(bucket: dict) -> int:
    rows = bucket["composition_rows"]
    return 0 if rows <= 0 else bucket["static_prefix_tokens_sum"] // rows


def mean_conversation(bucket: dict) -> int:
    rows = bucket["composition_rows"]
    return 0 if rows <= 0 else bucket["conversation_tokens_sum"] // rows


def drifted_blocks(bucket: dict) -> str:
    """返回发生过变化的静态块下标，用于把前缀漂移定位到具体静态段。"""
    tuples = list(bucket["system_blocks"].keys())
    if len(tuples) < 2:
        return "-"
    lengths = {len(item) for item in tuples}
    if len(lengths) > 1:
        return "块数变化"
    base = tuples[0]
    changed = [
        str(index)
        for index in range(len(base))
        if any(item[index] != base[index] for item in tuples[1:])
    ]
    return ",".join(changed) if changed else "-"


def break_summary(bucket: dict) -> str:
    items = sorted(bucket["breaks"].items(), key=lambda item: (-item[1], item[0]))
    return ", ".join(f"{reason}={count}" for reason, count in items)


def render(sessions: dict, total: dict) -> None:
    print(
        f"{'会话':<20}{'请求':>6}{'输入token':>14}{'缓存token':>14}"
        f"{'累计命中':>10}{'首调命中也':>12}{'前缀稳定':>10}{'断点覆盖':>10}"
        f"{'平均前缀':>10}{'平均对话':>10}{'漂移块':>10}"
    )
    for name in sorted(sessions):
        bucket = sessions[name]
        print(
            f"{name:<20}{bucket['requests']:>6}{bucket['total_input_tokens']:>14}"
            f"{bucket['cached_input_tokens']:>14}{hit_rate(bucket):>9.2f}%"
            f"{first_call_warm(bucket):>11.2f}%"
            f"{stability_rate(bucket):>9.2f}%{coverage_rate(bucket):>9.2f}%"
            f"{mean_static_prefix(bucket):>10}{mean_conversation(bucket):>10}"
            f"{drifted_blocks(bucket):>10}"
        )
    print(
        f"{'合计':<20}{total['requests']:>6}{total['total_input_tokens']:>14}"
        f"{total['cached_input_tokens']:>14}{hit_rate(total):>9.2f}%"
        f"{'-':>12}"
        f"{stability_rate(total):>9.2f}%{coverage_rate(total):>9.2f}%"
        f"{mean_static_prefix(total):>10}{mean_conversation(total):>10}"
        f"{'-':>10}"
    )
    print()
    print(f"断点分布：{break_summary(total)}")


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    parser = argparse.ArgumentParser(description="按会话汇总 prompt cache 命中情况")
    parser.add_argument(
        "--dir",
        type=Path,
        default=None,
        help="样本目录，缺省为运行态根下的 data/prompt-cache-metrics",
    )
    parser.add_argument(
        "--since-hours",
        type=float,
        default=0.0,
        help="只看最近 N 小时的样本，0 表示全部",
    )
    args = parser.parse_args()

    directory = args.dir or default_metrics_dir()
    if not directory.is_dir():
        print(f"样本目录不存在：{directory}", file=sys.stderr)
        return 2

    since_ms = 0
    if args.since_hours > 0:
        import time

        since_ms = int((time.time() - args.since_hours * 3600) * 1000)

    sessions: dict[str, dict] = {}
    total = new_bucket()
    for sample in iter_samples(directory):
        if not within_window(sample, since_ms):
            continue
        name = str(sample.get("sessionFingerprint") or UNKNOWN_SESSION)
        bucket = sessions.get(name)
        if bucket is None:
            bucket = new_bucket()
            sessions[name] = bucket
        add_sample(bucket, sample)
        add_sample(total, sample)

    if total["requests"] == 0:
        print(f"{directory} 下没有可用样本", file=sys.stderr)
        return 1

    render(sessions, total)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
