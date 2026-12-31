#!/usr/bin/env python3
"""Run the offline critical-path benchmarks three times and report JSON."""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
# One result line of a Go benchmark.
METRIC = re.compile(r"^(?P<label>Benchmark\S+?)(?:-\d+)?\s+\d+\s+(?P<ns>[0-9.]+) ns/op")
# Each sample of one benchmark, so the report has a median and a p95.
SAMPLES = 10
SUITES = {
    "critical_paths": "./internal/agent",
    "tui_render": "./internal/tui",
}


def suite_command(name: str) -> list[str]:
    return [
        "go",
        "test",
        "-tags",
        "grammar_subset,grammar_subset_bash",
        "-run",
        "^$",
        "-bench",
        ".",
        "-count",
        str(SAMPLES),
        SUITES[name],
    ]


def parse_metrics(output: str) -> list[dict[str, object]]:
    samples: dict[str, list[float]] = {}
    for line in output.splitlines():
        match = METRIC.match(line.strip())
        if match:
            samples.setdefault(match.group("label"), []).append(
                float(match.group("ns")) / 1e6
            )
    metrics: list[dict[str, object]] = []
    for label, values in samples.items():
        values.sort()
        metrics.append(
            {
                "label": label,
                "p50_ms": values[len(values) // 2],
                "p95_ms": values[min(len(values) - 1, len(values) * 95 // 100)],
            }
        )
    return metrics


def run_suite(name: str) -> dict[str, Any]:
    command = suite_command(name)
    started = time.perf_counter()
    try:
        result = subprocess.run(
            command,
            cwd=ROOT,
            check=False,
            capture_output=True,
            text=True,
            env=dict(os.environ),
            timeout=600,
        )
    except subprocess.TimeoutExpired as error:
        return {
            "suite": name,
            "command": command,
            "exit_code": None,
            "error": f"timeout after {error.timeout} seconds",
            "wall_ms": round((time.perf_counter() - started) * 1000.0, 3),
            "metrics": [],
        }
    elapsed = time.perf_counter() - started
    metrics = parse_metrics(result.stdout)
    return {
        "suite": name,
        "command": command,
        "exit_code": result.returncode,
        "wall_ms": round(elapsed * 1000.0, 3),
        "metrics": metrics,
        "stderr_tail": result.stderr.splitlines()[-3:],
    }


def startup_latency() -> dict[str, Any] | None:
    binary = ROOT / "build/go/spore-tui"
    if not binary.is_file():
        return None
    samples = []
    for _ in range(10):
        started = time.perf_counter()
        result = subprocess.run(
            [str(binary), "--help"],
            cwd=ROOT,
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
        )
        if result.returncode != 0:
            return {"binary": str(binary), "error": f"exit {result.returncode}"}
        samples.append((time.perf_counter() - started) * 1000.0)
    samples.sort()
    return {
        "binary": str(binary),
        "samples": len(samples),
        "p50_ms": round(samples[len(samples) // 2], 3),
        "p95_ms": round(samples[-1], 3),
    }


def summarize(runs: list[dict[str, Any]]) -> dict[str, Any]:
    grouped: dict[str, list[dict[str, Any]]] = {}
    for run in runs:
        for metric in run["metrics"]:
            grouped.setdefault(metric["label"], []).append(metric)
    summary: dict[str, Any] = {}
    for label, values in grouped.items():
        p50: list[float] = [value["p50_ms"] for value in values]
        p95: list[float] = [value["p95_ms"] for value in values]
        summary[label] = {
            "runs": len(values),
            "p50_ms": p50,
            "p50_spread_ms": round(max(p50) - min(p50), 3),
            "p95_ms": p95,
            "p95_spread_ms": round(max(p95) - min(p95), 3),
        }
    return summary


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    if args.output is not None:
        target = args.output.resolve()
        if target == ROOT or ROOT in target.parents:
            parser.error("--output must be outside the repository")
    runs = []
    for _ in range(args.runs):
        for name in SUITES:
            run = run_suite(name)
            if run["exit_code"] != 0:
                print(json.dumps(run, indent=2), file=sys.stderr)
                return 1
            runs.append(run)
    report = {
        "commit": subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=ROOT,
            check=False,
            capture_output=True,
            text=True,
        ).stdout.strip(),
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "python": platform.python_version(),
        },
        "cache_state": "not controlled; the harness keeps no cache between runs",
        "runs": runs,
        "summary": summarize(runs),
        "startup": startup_latency(),
    }
    text = json.dumps(report, indent=2) + "\n"
    if args.output is None:
        sys.stdout.write(text)
    else:
        args.output.write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
