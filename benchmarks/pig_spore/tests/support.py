"""Shared offline fixtures for the pig_spore unittest suite.

Everything here only writes under temporary directories supplied by the tests.
No network, provider or subprocess calls are made.
"""

from __future__ import annotations

import json
import os
from collections.abc import Iterable
from pathlib import Path
from typing import Any

PIG_MINIMAL = "pig-plugins (minimal)"
SPORE = "spore"
DEFAULT_TASKS = ("task-a", "task-b")


def write_json(path: Path, value: Any) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")
    return path


def write_text(path: Path, value: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(value)
    return path


def write_jsonl(path: Path, lines: Iterable[dict[str, Any] | str]) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    rendered = [
        line if isinstance(line, str) else json.dumps(line, sort_keys=True)
        for line in lines
    ]
    path.write_text("\n".join(rendered) + ("\n" if rendered else ""))
    return path


def base_config(
    *,
    tasks: Iterable[str] = DEFAULT_TASKS,
    attempts: int = 1,
    external_repo: str | Path = "external",
) -> dict[str, Any]:
    """A minimally valid benchmark.json shape for an offline test."""

    return {
        "schema_version": 1,
        "experiment": "pig-spore-offline-test",
        "provider": "opencode-go",
        "model": "test-model",
        "reasoning": "medium",
        "harnesses": [PIG_MINIMAL, SPORE],
        "attempts": attempts,
        "batching": {
            "task_batch_size": 1,
            "workers_per_harness": 1,
            "poll_seconds": 5,
            "stop_on_rate_limit": True,
            "batch_timeout_seconds": None,
        },
        "dataset": {
            "repository": "https://example.test/dataset.git",
            "revision": "abcdef0",
            "path": "dataset",
            "pilot_tasks": list(tasks),
        },
        "external": {
            "repo": str(external_repo),
            "config": "config.json",
        },
        "auth": {
            "file_env": "PIG_SPORE_TEST_AUTH",
            "min_login_hours": 0,
        },
        "output_root": "runs",
    }


def config_snapshot(
    *,
    tasks: Iterable[str] = ("task-a",),
    harnesses: Iterable[str] = (SPORE,),
    attempts: int = 1,
) -> dict[str, Any]:
    """The subset of saved config that analysis consumes."""

    return {
        "schema_version": 1,
        "experiment": "pig-spore-offline-test",
        "provider": "opencode-go",
        "model": "test-model",
        "reasoning": "medium",
        "harnesses": list(harnesses),
        "attempts": attempts,
        "dataset": {"pilot_tasks": list(tasks)},
    }


def attempt_record(
    task: str,
    harness: str,
    attempt: int,
    *,
    status: str = "graded",
    reward: int | None = 1,
    result: str | None = None,
    exception: dict[str, Any] | None = None,
    rate_limit_events: list[dict[str, Any]] | None = None,
) -> dict[str, Any]:
    record: dict[str, Any] = {
        "task": task,
        "harness": harness,
        "attempt": attempt,
        "status": status,
        "reward": reward,
    }
    if result is not None:
        record["result"] = result
    if exception is not None:
        record["exception"] = exception
    if rate_limit_events is not None:
        record["rate_limit_events"] = rate_limit_events
    return record


def attempt_key(task: str, harness: str, attempt: int) -> str:
    return f"{task}::{harness}::{attempt}"


def make_managed_run(
    root: Path,
    *,
    tasks: Iterable[str] = ("task-a",),
    harnesses: Iterable[str] = (SPORE,),
    attempts: int = 1,
    records: dict[str, dict[str, Any]] | None = None,
    milestones: Iterable[dict[str, Any]] | None = None,
) -> tuple[dict[str, Any], dict[str, Any], Path]:
    """Create a managed run directory with one batch.

    Returns ``(config_snapshot, checkpoint, external_batch_root)``.
    """

    root = Path(root)
    snapshot = config_snapshot(tasks=tasks, harnesses=harnesses, attempts=attempts)
    write_json(root / "inputs" / "config.json", snapshot)
    external = root / "batches" / "001" / "external"
    external.mkdir(parents=True, exist_ok=True)
    write_json(external / "state.json", {"attempts": dict(records or {})})
    checkpoint = {
        "schema_version": 1,
        "run_id": "offline-run",
        "milestones": "milestones.jsonl",
        "batches": {
            "001": {
                "tasks": list(tasks),
                "external": "batches/001/external",
            }
        },
    }
    write_json(root / "checkpoint.json", checkpoint)
    if milestones is not None:
        write_jsonl(root / "milestones.jsonl", milestones)
    return snapshot, checkpoint, external


def write_artifacts(
    external: Path,
    relative_result: str,
    *,
    result: dict[str, Any] | None = None,
    trace: Iterable[dict[str, Any] | str] | None = None,
    raw: Iterable[dict[str, Any] | str] | None = None,
    metrics: dict[str, Any] | None = None,
) -> tuple[Path, Path]:
    """Write one attempt's result.json plus optional agent artifacts."""

    result_path = Path(external) / relative_result
    if result is not None:
        write_json(result_path, result)
    agent = result_path.parent / "agent"
    if any(value is not None for value in (trace, raw, metrics)):
        agent.mkdir(parents=True, exist_ok=True)
    if trace is not None:
        write_jsonl(agent / "stdout.jsonl", trace)
    if raw is not None:
        write_jsonl(agent / "spore-rpc.jsonl", raw)
    if metrics is not None:
        write_json(agent / "metrics.json", metrics)
    return result_path, agent


def message_end(
    usage: dict[str, Any] | None = None,
    *,
    role: str = "assistant",
    stop_reason: str = "stop",
) -> dict[str, Any]:
    message: dict[str, Any] = {"role": role, "stopReason": stop_reason}
    if usage is not None:
        message["usage"] = usage
    return {"type": "message_end", "message": message}


def agent_end() -> dict[str, Any]:
    """The normalized adapter's terminal event."""

    return {"type": "agent_end"}


def usage(
    *,
    input: float | None = None,
    output: float | None = None,
    cache_read: float | None = None,
    cache_write: float | None = None,
    reasoning: float | None = None,
) -> dict[str, Any]:
    values = {
        "input": input,
        "output": output,
        "cacheRead": cache_read,
        "cacheWrite": cache_write,
        "reasoning": reasoning,
    }
    return {key: value for key, value in values.items() if value is not None}


def tool_start(tool_call_id: str, name: str) -> dict[str, Any]:
    return {
        "type": "tool_execution_start",
        "toolCallId": tool_call_id,
        "toolName": name,
    }


def tool_end(tool_call_id: str, *, is_error: bool | None = False) -> dict[str, Any]:
    event: dict[str, Any] = {"type": "tool_execution_end", "toolCallId": tool_call_id}
    if is_error is not None:
        event["isError"] = is_error
    return event


def raw_usage_event(
    *,
    input_tokens: float | None = 0,
    output_tokens: float | None = 0,
    cache_read_tokens: float | None = 0,
    cache_write_tokens: float | None = 0,
) -> dict[str, Any]:
    data: dict[str, Any] = {}
    for key, value in (
        ("input_tokens", input_tokens),
        ("output_tokens", output_tokens),
        ("cache_read_tokens", cache_read_tokens),
        ("cache_write_tokens", cache_write_tokens),
    ):
        if value is not None:
            data[key] = value
    return {
        "jsonrpc": "2.0",
        "method": "event",
        "params": {"event": "usage", "data": data},
    }


def raw_turn_finished(status: str = "completed") -> dict[str, Any]:
    """The raw Spore protocol's terminal event."""

    return {
        "jsonrpc": "2.0",
        "method": "event",
        "params": {"event": "turn_finished", "data": {"status": status}},
    }


def relative_to(root: Path, target: Path) -> str:
    """A path string that traverses from ``root`` to ``target``."""

    return os.path.relpath(target, root)
