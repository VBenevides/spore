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
METRIC = re.compile(
    r"^(?P<label>.+?) samples=\d+ median_ms=(?P<median>[0-9.]+) "
    r"p95_ms=(?P<p95>[0-9.]+)(?:\s|$)"
)
PEAK = re.compile(r"^peak_rss_kb=(?P<peak>\d+|unavailable)$")
SUITES = {
    "critical_paths": [
        "cargo",
        "test",
        "-p",
        "spore-harness",
        "--test",
        "performance",
        "--profile",
        "{profile}",
        "--locked",
        "--offline",
        "--",
        "--ignored",
        "--nocapture",
        "critical_paths_baseline",
    ],
    "tui_render": [
        "cargo",
        "test",
        "-p",
        "spore-tui",
        "--test",
        "performance",
        "--profile",
        "{profile}",
        "--locked",
        "--offline",
        "--",
        "--ignored",
        "--nocapture",
    ],
}


def parse_metrics(output: str) -> tuple[list[dict[str, object]], int | None]:
    metrics: list[dict[str, object]] = []
    peak: int | None = None
    for line in output.splitlines():
        match = METRIC.match(line.strip())
        if match:
            metrics.append(
                {
                    "label": match.group("label").strip(),
                    "p50_ms": float(match.group("median")),
                    "p95_ms": float(match.group("p95")),
                }
            )
            continue
        match = PEAK.match(line.strip())
        if match and match.group("peak").isdigit():
            peak = int(match.group("peak"))
    return metrics, peak


def run_suite(name: str, profile: str) -> dict[str, Any]:
    command = [part.format(profile=profile) for part in SUITES[name]]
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
            "peak_rss_kb": None,
        }
    elapsed = time.perf_counter() - started
    metrics, peak = parse_metrics(result.stdout + result.stderr)
    return {
        "suite": name,
        "command": command,
        "exit_code": result.returncode,
        "wall_ms": round(elapsed * 1000.0, 3),
        "metrics": metrics,
        "peak_rss_kb": peak,
        "stderr_tail": result.stderr.splitlines()[-3:],
    }


def startup_latency(profile: str) -> dict[str, Any] | None:
    binary = ROOT / "target" / profile / "spore-tui"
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
    parser.add_argument("--profile", choices=("release", "debug"), default="release")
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
            run = run_suite(name, args.profile)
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
        "profile": args.profile,
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpu_count": os.cpu_count(),
            "python": platform.python_version(),
        },
        "cache_state": "not controlled; the harness keeps no cache between runs",
        "runs": runs,
        "summary": summarize(runs),
        "startup": startup_latency(args.profile),
    }
    text = json.dumps(report, indent=2) + "\n"
    if args.output is None:
        sys.stdout.write(text)
    else:
        args.output.write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
