"""Analyze recorded attempts without inventing results, milestones or cache savings."""

from __future__ import annotations

import csv
import json
import math
import os
import re
import shlex
import tempfile
from collections.abc import Callable, Iterable
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path, PurePosixPath
from statistics import mean
from typing import Any

from benchmarks.pig_spore.checkpoint import read_milestones

FINAL_STATES = frozenset({"graded", "failed"})
TOOL_COUNTERS = ("fired", "succeeded", "failed", "unfinished")
TOKEN_KEYS = (
    "prompt_total",
    "input_uncached",
    "cache_read",
    "cache_write",
    "output",
    "total_tokens",
    "reasoning",
)
CACHE_ROW_KEYS = ("prompt_total", "cache_read", "cache_write", "input_uncached")
THINKING_KEYS = ("thinking_chars", "thinking_events")
STATE_FILE = "state.json"
TOOL_FAILURE_CLASSES = (
    "no_match",
    "sigpipe",
    "range_denied",
    "real_failure",
    "timeout",
)
TEST_PATH_PREFIXES = frozenset({"test", "tests", "test-space"})

_EXIT_CODE_RE = re.compile(r"\bexit[_ ]?code\s*:\s*(-?\d+)", re.IGNORECASE)
_COMMAND_EXIT_RE = re.compile(
    r"\b(?:command\s+)?exited with (?:code|status)\s+(-?\d+)", re.IGNORECASE
)
_STATUS_RE = re.compile(r"\bstatus\s*:\s*([a-z][a-z0-9_-]*)", re.IGNORECASE)
_SEARCH_COMMAND_RE = re.compile(
    r"(?:^|[\s;&|()])(?:grep|egrep|fgrep|rg|ag|ack|find)(?:[\s;&|()]|$)",
    re.IGNORECASE,
)
_TIMEOUT_RE = re.compile(r"\b(?:timed? out|timeout|deadline exceeded)\b", re.IGNORECASE)

CHECKPOINT = "checkpoint.json"


class AnalysisError(RuntimeError):
    """The requested input is not a usable benchmark result directory."""


@dataclass
class BatchSource:
    name: str
    root: Path
    state_path: Path
    tasks: tuple[str, ...]


@dataclass
class AnalysisInput:
    root: Path
    config: dict[str, Any]
    tasks: tuple[str, ...]
    harnesses: tuple[str, ...]
    attempts: int
    batches: list[BatchSource]
    milestones: list[dict[str, Any]]
    sources: list[str]
    managed: bool
    warnings: list[str] = field(default_factory=list)
    integrity_errors: list[str] = field(default_factory=list)


def _number(value: Any) -> int | float | None:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    if not math.isfinite(value) or value < 0:
        return None
    return value


def _empty_failure_classes() -> dict[str, int]:
    return dict.fromkeys(TOOL_FAILURE_CLASSES, 0)


def _normalize_failure_classes(value: Any) -> dict[str, int] | None:
    if not isinstance(value, dict):
        return None
    counts = _empty_failure_classes()
    for key in TOOL_FAILURE_CLASSES:
        count = value.get(key)
        if isinstance(count, int) and not isinstance(count, bool):
            counts[key] = count
    return counts


def _content_text(value: Any) -> str:
    """Extract display text from a tool result or message content block."""
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return "".join(_content_text(item) for item in value)
    if not isinstance(value, dict):
        return ""
    for key in ("text", "thinking", "output"):
        text = value.get(key)
        if isinstance(text, str):
            return text
    content = value.get("content")
    if content is not None:
        return _content_text(content)
    return ""


def _thinking_text(value: Any) -> str:
    if not isinstance(value, dict):
        return ""
    for key in ("text", "delta", "thinking", "content"):
        text = value.get(key)
        if isinstance(text, str):
            return text
    return ""


def _thinking_delta_text(value: Any) -> str:
    """Extract text from a normalized reasoning/thinking delta payload."""
    if not isinstance(value, dict):
        return ""
    text = _thinking_text(value)
    if text:
        return text
    for key in ("data", "assistantMessageEvent"):
        nested = value.get(key)
        if isinstance(nested, dict):
            text = _thinking_text(nested)
            if text:
                return text
    return ""


def _exit_code(text: str) -> int | None:
    for pattern in (_EXIT_CODE_RE, _COMMAND_EXIT_RE):
        match = pattern.search(text)
        if match is not None:
            try:
                return int(match.group(1))
            except ValueError:
                return None
    return None


def _result_status(text: str) -> str | None:
    match = _STATUS_RE.search(text)
    return match.group(1).lower() if match is not None else None


def _is_search_command(command: Any) -> bool:
    return isinstance(command, str) and _SEARCH_COMMAND_RE.search(command) is not None


def _tool_failed(text: str, is_error: bool | None) -> bool:
    if is_error is True:
        return True
    if _exit_code(text) not in (None, 0):
        return True
    status = _result_status(text)
    if status in ("no_match", "sigpipe", "timeout", "timed_out"):
        return True
    lower = text.lower()
    if "execution failed" in lower or "execution denied" in lower:
        return True
    return is_error is None and _TIMEOUT_RE.search(text) is not None


def _classify_tool_failure(
    *,
    command: Any,
    text: str,
    is_error: bool | None,
) -> str | None:
    """Return one failure class for a failed tool call, or ``None`` on success."""
    if not _tool_failed(text, is_error):
        return None
    lower = text.lower()
    if _TIMEOUT_RE.search(text) is not None:
        return "timeout"
    if "read range" in lower or "read receipt" in lower or "read-range" in lower:
        return "range_denied"
    status = _result_status(text)
    code = _exit_code(text)
    if status == "sigpipe" or code == 141:
        return "sigpipe"
    if status in ("no_match", "no-match", "nomatch"):
        return "no_match"
    if code not in (None, 0):
        if code == 1 and _is_search_command(command):
            return "no_match"
        return "real_failure"
    return "real_failure"


def _diff_paths(lines: list[str]) -> list[str]:
    paths: list[str] = []
    seen: set[str] = set()
    for line in lines:
        if not line.startswith("diff --git "):
            continue
        try:
            parts = shlex.split(line.removeprefix("diff --git ").strip())
        except ValueError:
            continue
        if len(parts) < 2:
            continue
        candidate = parts[-1]
        if candidate == "/dev/null":
            candidate = parts[0]
        candidate = candidate.removeprefix("a/").removeprefix("b/")
        if not candidate or candidate in seen:
            continue
        seen.add(candidate)
        paths.append(candidate)
    return paths


def _split_paths(paths: list[str]) -> tuple[list[str], list[str]]:
    product: list[str] = []
    test: list[str] = []
    for item in paths:
        normalized = item.removeprefix("./")
        first = PurePosixPath(normalized).parts[0] if normalized else ""
        if first in TEST_PATH_PREFIXES:
            test.append(normalized)
        else:
            product.append(normalized)
    return sorted(product), sorted(test)


def _changed_files_from_diff(path: Path) -> tuple[list[str], list[str]] | None:
    """Split unified-diff paths into product and test files."""
    try:
        lines = path.read_text(errors="replace").splitlines()
    except OSError:
        return None
    return _split_paths(_diff_paths(lines))


def _redact(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: _redact(item)
            for key, item in value.items()
            if key not in ("auth_file", "api_key", "access", "refresh", "credential")
        }
    if isinstance(value, list):
        return [_redact(item) for item in value]
    return value


def _safe_relative(root: Path, value: Any) -> str | None:
    if not isinstance(value, str) or not value:
        return None
    candidate = (root / value).resolve()
    if candidate != root and not candidate.is_relative_to(root):
        return None
    return str(candidate.relative_to(root))


def _safe_path(root: Path, value: Any) -> Path | None:
    if not isinstance(value, str) or not value:
        return None
    candidate = (root / value).resolve()
    if candidate != root and not candidate.is_relative_to(root):
        return None
    return candidate


def _rate_limit_event(
    event: dict[str, Any], message: dict[str, Any] | None = None
) -> bool:
    kind = event.get("type")
    payload: Any
    if (
        kind == "message_end"
        and isinstance(message, dict)
        and message.get("role") == "assistant"
    ):
        if message.get("stopReason") != "error" and not message.get("errorMessage"):
            return False
        payload = {
            "errorMessage": message.get("errorMessage"),
            "content": message.get("content"),
        }
    elif kind in ("error", "retry", "rate_limit"):
        payload = {
            key: event.get(key)
            for key in ("error", "message", "reason", "status", "statusCode", "code")
        }
    else:
        return False
    try:
        text = json.dumps(payload).lower()
    except (TypeError, ValueError):
        return False
    return any(
        pattern in text for pattern in ("rate_limit", "rate limit", "too many requests")
    ) or (
        isinstance(payload, dict)
        and (payload.get("status") == 429 or payload.get("statusCode") == 429)
    )


def _parse_trace_line(line: str, result: dict[str, Any]) -> dict[str, Any] | None:
    """Return one parsed JSONL event, or None when the line is unusable."""
    try:
        event = json.loads(line)
    except json.JSONDecodeError:
        event = None
    if not isinstance(event, dict):
        result["malformed_lines"] += 1
        result["valid_json"] = False
        return None
    return event


def _add_thinking(result: dict[str, Any], text: str | None) -> None:
    if text:
        result["thinking_events"] += 1
        result["thinking_chars"] += len(text)


def _apply_message_end(
    result: dict[str, Any],
    sums: dict[str, int | float],
    event: dict[str, Any],
    assistant_records: list[dict[str, Any]],
) -> dict[str, Any] | None:
    message = event.get("message")
    if not isinstance(message, dict) or message.get("role") != "assistant":
        return None
    result["assistant_messages"] += 1
    assistant_records.append(message)
    result["final_stop_reason"] = message.get("stopReason")
    if _rate_limit_event(event, message):
        result["rate_limit_events"] += 1
    usage = message.get("usage")
    if not isinstance(usage, dict):
        return message
    for key in sums:
        value = _number(usage.get(key))
        if value is not None:
            sums[key] += value
            result["usage_counts"][key] += 1
    return message


def _apply_tool_start(
    result: dict[str, Any],
    event: dict[str, Any],
    number: int,
    started: dict[str, str],
    started_commands: dict[str, Any],
) -> None:
    identifier = str(event.get("toolCallId") or f"line-{number}")
    name = event.get("toolName")
    started[identifier] = str(name) if name is not None else "unknown"
    started_commands[identifier] = (
        event.get("args") or event.get("arguments") or event.get("input")
    )
    result["tool_starts"] += 1


def _apply_tool_end(
    result: dict[str, Any],
    event: dict[str, Any],
    number: int,
    started: dict[str, str],
    finished: dict[str, bool | None],
    started_commands: dict[str, Any],
    classified_failures: set[str],
) -> None:
    identifier = str(event.get("toolCallId") or f"line-{number}")
    is_error = event.get("isError")
    error_flag = is_error if isinstance(is_error, bool) else None
    finished[identifier] = error_flag
    result["tool_ends"] += 1
    if identifier not in started:
        result["orphan_tool_ends"] += 1
    text = (
        _content_text(event.get("result"))
        or _content_text(event.get("content"))
        or _content_text(event.get("output"))
    )
    failure = _classify_tool_failure(
        command=started_commands.get(identifier),
        text=text,
        is_error=error_flag,
    )
    if failure is not None and identifier not in classified_failures:
        classified_failures.add(identifier)
        result["failed_tool_calls"] += 1
        result["tool_failure_classes"][failure] += 1


def _apply_trace_event(
    result: dict[str, Any],
    sums: dict[str, int | float],
    event: dict[str, Any],
    number: int,
    started: dict[str, str],
    finished: dict[str, bool | None],
    started_commands: dict[str, Any],
    classified_failures: set[str],
    assistant_records: list[dict[str, Any]],
) -> dict[str, Any] | None:
    """Apply one event. Return the assistant message for a message_end event."""
    kind = event.get("type")
    if kind == "agent_end":
        result["agent_end"] = True
        result["agent_ended"] = True
    elif kind == "message_end":
        return _apply_message_end(result, sums, event, assistant_records)
    elif kind == "request_started":
        result["requests"] += 1
    elif kind in ("reasoning_delta", "thinking_delta"):
        _add_thinking(result, _thinking_delta_text(event))
    elif kind == "message_update":
        update = event.get("assistantMessageEvent")
        if isinstance(update, dict) and update.get("type") == "thinking_delta":
            _add_thinking(result, _thinking_delta_text(update))
    elif kind == "tool_execution_start":
        _apply_tool_start(result, event, number, started, started_commands)
    elif kind == "tool_execution_end":
        _apply_tool_end(
            result,
            event,
            number,
            started,
            finished,
            started_commands,
            classified_failures,
        )
    elif kind in ("error", "retry", "rate_limit") and _rate_limit_event(event):
        result["rate_limit_events"] += 1
    return None


def _fallback_thinking(
    result: dict[str, Any], assistant_records: list[dict[str, Any]]
) -> None:
    """Count thinking from message content when no delta events reported it."""
    for message in assistant_records:
        content = message.get("content")
        if not isinstance(content, list):
            continue
        for block in content:
            if isinstance(block, dict) and block.get("type") == "thinking":
                _add_thinking(result, _thinking_text(block))


def _summarize_trace_tools(
    started: dict[str, str], finished: dict[str, bool | None]
) -> dict[str, dict[str, Any]]:
    tools: dict[str, dict[str, Any]] = {}
    for identifier, name in started.items():
        entry = tools.setdefault(
            name, {"fired": 0, "succeeded": 0, "failed": 0, "unfinished": 0}
        )
        entry["fired"] += 1
        if identifier not in finished:
            entry["unfinished"] += 1
        elif finished[identifier] is True:
            entry["failed"] += 1
        elif finished[identifier] is False:
            entry["succeeded"] += 1
        else:
            entry["unfinished"] += 1
    for entry in tools.values():
        completed = entry["succeeded"] + entry["failed"]
        entry["success_rate"] = entry["succeeded"] / completed if completed else None
    return tools


def _trace_warnings(
    result: dict[str, Any],
    final_stop_reason: Any,
    final_error: Any,
    usage_counts_complete: bool,
) -> None:
    messages = result["assistant_messages"]
    if result["malformed_lines"]:
        result["warnings"].append(
            f"trace has {result['malformed_lines']} malformed/truncated line(s); "
            "the JSONL stream is not valid and usage is not complete"
        )
    if messages and not result["agent_end"]:
        result["warnings"].append(
            "trace has no agent_end event; the recorded run is not proven complete"
        )
    if messages and not result["final_stop_ok"]:
        if final_error:
            result["warnings"].append(
                f"final assistant message reports an error: {final_error!r}"
            )
        else:
            result["warnings"].append(
                "final assistant stopReason is "
                f"{final_stop_reason!r}, not a clean 'stop'; usage is not complete"
            )
    if messages and not usage_counts_complete:
        result["warnings"].append(
            f"trace does not report complete token usage for all {messages} "
            "assistant message(s)"
        )


def _finalize_trace(
    result: dict[str, Any],
    sums: dict[str, int | float],
    assistant_records: list[dict[str, Any]],
    started: dict[str, str],
    finished: dict[str, bool | None],
    final_message: dict[str, Any] | None,
) -> None:
    messages = result["assistant_messages"]
    if result["requests"] == 0:
        result["requests"] = messages
    if result["thinking_events"] == 0:
        _fallback_thinking(result, assistant_records)
    for key, value in sums.items():
        result["usage"][key] = value if result["usage_counts"][key] else None
    final_stop_reason = final_message.get("stopReason") if final_message else None
    final_error = final_message.get("errorMessage") if final_message else None
    result["final_stop_ok"] = final_stop_reason == "stop" and not final_error
    usage_counts_complete = bool(messages) and all(
        result["usage_counts"][key] == messages
        for key in ("input", "output", "cacheRead", "cacheWrite")
    )
    result["usage_complete"] = (
        result["valid_json"]
        and result["agent_end"]
        and result["final_stop_ok"]
        and usage_counts_complete
    )
    _trace_warnings(result, final_stop_reason, final_error, usage_counts_complete)
    if started:
        result["tools"] = _summarize_trace_tools(started, finished)


def parse_trace(path: Path) -> dict[str, Any]:
    """Parse normalized adapter JSONL.

    Usage is complete only when the trace is valid JSONL, reached ``agent_end``,
    ended with a clean final assistant ``stopReason`` of ``stop``, and reported
    every token counter for every assistant message. Partial traces are still
    returned so their available observations stay visible, but they are never
    marked complete.
    """
    result: dict[str, Any] = {
        "available": True,
        "valid_json": True,
        "agent_end": False,
        "agent_ended": False,
        "final_stop_ok": False,
        "assistant_messages": 0,
        "usage": dict.fromkeys(
            ("input", "output", "cacheRead", "cacheWrite", "reasoning"), None
        ),
        "usage_counts": dict.fromkeys(
            ("input", "output", "cacheRead", "cacheWrite", "reasoning"), 0
        ),
        "usage_complete": False,
        "tools": None,
        "tool_starts": 0,
        "tool_ends": 0,
        "orphan_tool_ends": 0,
        "failed_tool_calls": 0,
        "tool_failure_classes": _empty_failure_classes(),
        "requests": 0,
        "thinking_chars": 0,
        "thinking_events": 0,
        "malformed_lines": 0,
        "rate_limit_events": 0,
        "final_stop_reason": None,
        "warnings": [],
    }
    started: dict[str, str] = {}
    finished: dict[str, bool | None] = {}
    started_commands: dict[str, Any] = {}
    classified_failures: set[str] = set()
    assistant_records: list[dict[str, Any]] = []
    sums: dict[str, int | float] = dict.fromkeys(result["usage"], 0)
    final_message: dict[str, Any] | None = None
    try:
        size = path.stat().st_size
    except OSError as error:
        result.update(
            available=False,
            valid_json=False,
            warnings=[f"trace is unreadable: {error}"],
        )
        return result
    if size > 256 * 1024 * 1024:
        result.update(
            available=False,
            valid_json=False,
            warnings=["trace exceeds the 256 MiB analysis limit"],
        )
        return result
    try:
        stream = path.open("r", errors="replace")
    except OSError as error:
        result.update(
            available=False,
            valid_json=False,
            warnings=[f"trace is unreadable: {error}"],
        )
        return result
    with stream:
        for number, line in enumerate(stream, 1):
            if not line.strip():
                continue
            event = _parse_trace_line(line, result)
            if event is None:
                continue
            message = _apply_trace_event(
                result,
                sums,
                event,
                number,
                started,
                finished,
                started_commands,
                classified_failures,
                assistant_records,
            )
            if message is not None:
                final_message = message
    _finalize_trace(result, sums, assistant_records, started, finished, final_message)
    return result


def _raw_frame(line: str, state: dict[str, Any]) -> dict[str, Any] | None:
    try:
        frame = json.loads(line)
    except json.JSONDecodeError:
        frame = None
    if not isinstance(frame, dict):
        state["malformed"] += 1
        state["valid_json"] = False
        return None
    return frame


def _raw_usage_event(data: dict[str, Any], state: dict[str, Any]) -> None:
    keys = {
        "input": ("input_tokens", True),
        "output": ("output_tokens", True),
        # Spore treats cache counters as optional; an absent counter is
        # protocol-defined zero rather than unknown usage.
        "cacheRead": ("cache_read_tokens", False),
        "cacheWrite": ("cache_write_tokens", False),
    }
    event_missing_required = False
    for key, (source, required) in keys.items():
        raw_value = data.get(source)
        value: int | float
        if raw_value is None:
            if required:
                event_missing_required = True
                continue
            value = 0
        else:
            parsed = _number(raw_value)
            if parsed is None:
                if required:
                    event_missing_required = True
                continue
            value = parsed
        state["totals"][key] += value
        state["counts"][key] += 1
    if event_missing_required:
        state["missing_required"] += 1
    state["events"] += 1


def _raw_tool_finished(data: dict[str, Any], state: dict[str, Any]) -> None:
    identifier = str(data.get("id") or "")
    is_error = data.get("is_error")
    failure = _classify_tool_failure(
        command=state["started_commands"].get(identifier),
        text=_content_text(data.get("output")),
        is_error=is_error if isinstance(is_error, bool) else None,
    )
    if failure is not None and identifier not in state["classified_failures"]:
        state["classified_failures"].add(identifier)
        state["failed_tool_calls"] += 1
        state["tool_failure_classes"][failure] += 1


def _raw_request_started(data: Any, state: dict[str, Any]) -> None:
    state["requests"] += 1


def _raw_reasoning_delta(data: Any, state: dict[str, Any]) -> None:
    if not isinstance(data, dict):
        return
    text = data.get("text")
    if isinstance(text, str) and text:
        state["thinking_events"] += 1
        state["thinking_chars"] += len(text)


def _raw_tool_started(data: Any, state: dict[str, Any]) -> None:
    if not isinstance(data, dict):
        return
    identifier = str(data.get("id") or "")
    state["started_commands"][identifier] = data.get("arguments")


def _raw_tool_finished_event(data: Any, state: dict[str, Any]) -> None:
    if isinstance(data, dict):
        _raw_tool_finished(data, state)


def _raw_usage_event_entry(data: Any, state: dict[str, Any]) -> None:
    if isinstance(data, dict):
        _raw_usage_event(data, state)


def _raw_turn_finished(data: Any, state: dict[str, Any]) -> None:
    state["turn_finished"] = True
    state["turn_finished_status"] = (
        data.get("status") if isinstance(data, dict) else None
    )


_RAW_HANDLERS: dict[str, Callable[[Any, dict[str, Any]], None]] = {
    "request_started": _raw_request_started,
    "reasoning_delta": _raw_reasoning_delta,
    "tool_started": _raw_tool_started,
    "tool_finished": _raw_tool_finished_event,
    "usage": _raw_usage_event_entry,
    "turn_finished": _raw_turn_finished,
}


def _raw_event(frame: dict[str, Any], state: dict[str, Any]) -> None:
    params = frame.get("params")
    if not isinstance(params, dict):
        return
    event = params.get("event")
    handler = _RAW_HANDLERS.get(event) if isinstance(event, str) else None
    if handler is None:
        return
    handler(params.get("data"), state)


def _raw_warnings(state: dict[str, Any]) -> list[str]:
    warnings: list[str] = []
    if not state["events"]:
        warnings.append("raw Spore log has no usage events")
    if state["missing_required"]:
        warnings.append(
            f"raw Spore log has {state['missing_required']} usage event(s) without "
            "required numeric input_tokens/output_tokens; usage is not complete"
        )
    if state["malformed"]:
        warnings.append(
            f"raw Spore log has {state['malformed']} malformed line(s); the JSONL "
            "stream is not valid and usage is not complete"
        )
    if not state["turn_finished"]:
        warnings.append(
            "raw Spore log has no terminal turn_finished event; usage is not complete"
        )
    elif state["turn_finished_status"] != "completed":
        warnings.append(
            "raw Spore log terminal turn_finished status is "
            f"{state['turn_finished_status']!r}, not 'completed'; usage is not complete"
        )
    return warnings


def parse_spore_raw(path: Path) -> dict[str, Any]:
    """Parse a raw Spore JSON-RPC log.

    Raw usage is trusted only when the whole JSONL stream is valid and a
    completed ``turn_finished`` terminal event proves the run ended. Without
    that evidence, totals may be missing or truncated and must not be summed as
    complete.
    """
    totals: dict[str, int | float] = {
        "input": 0,
        "output": 0,
        "cacheRead": 0,
        "cacheWrite": 0,
    }
    state: dict[str, Any] = {
        "totals": totals,
        "counts": dict.fromkeys(totals, 0),
        "malformed": 0,
        "events": 0,
        "missing_required": 0,
        "valid_json": True,
        "turn_finished": False,
        "turn_finished_status": None,
        "requests": 0,
        "thinking_events": 0,
        "thinking_chars": 0,
        "failed_tool_calls": 0,
        "tool_failure_classes": _empty_failure_classes(),
        "started_commands": {},
        "classified_failures": set(),
    }
    try:
        stream = path.open("r", errors="replace")
    except OSError as error:
        return {
            "available": False,
            "valid_json": False,
            "turn_finished": False,
            "turn_finished_status": None,
            "terminal_complete": False,
            "warnings": [f"raw Spore log unreadable: {error}"],
        }
    with stream:
        for line in stream:
            if not line.strip():
                continue
            frame = _raw_frame(line, state)
            if frame is not None:
                _raw_event(frame, state)
    terminal_complete = bool(
        state["turn_finished"] and state["turn_finished_status"] == "completed"
    )
    warnings = _raw_warnings(state)
    base = {
        "valid_json": state["valid_json"],
        "turn_finished": state["turn_finished"],
        "turn_finished_status": state["turn_finished_status"],
        "terminal_complete": terminal_complete,
        "events": state["events"],
        "malformed_lines": state["malformed"],
        "requests": state["requests"],
        "thinking_events": state["thinking_events"],
        "thinking_chars": state["thinking_chars"],
        "failed_tool_calls": state["failed_tool_calls"],
        "tool_failure_classes": state["tool_failure_classes"],
        "warnings": warnings,
    }
    if not (
        state["valid_json"]
        and state["events"]
        and terminal_complete
        and not state["missing_required"]
    ):
        return {"available": False, **base}
    raw_input = totals["input"]
    cached = totals["cacheRead"]
    written = totals["cacheWrite"]
    if cached + written > raw_input:
        return {
            "available": False,
            **base,
            "warnings": [
                *warnings,
                "raw Spore usage has cache tokens greater than input tokens",
            ],
        }
    usage = {
        "input": raw_input - cached - written,
        "output": totals["output"],
        "cacheRead": cached,
        "cacheWrite": written,
        "reasoning": None,
    }
    return {
        "available": True,
        **base,
        "usage": usage,
        "prompt_total": raw_input,
        "usage_counts": state["counts"],
    }


def metrics_from_json(path: Path) -> dict[str, Any] | None:
    try:
        data = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError):
        return None
    if not isinstance(data, dict):
        return None
    usage = {
        "input": _number(data.get("input_tokens")),
        "output": _number(data.get("output_tokens")),
        "cacheRead": _number(data.get("cache_read_tokens")),
        "cacheWrite": _number(data.get("cache_write_tokens")),
        "reasoning": _number(data.get("reasoning_tokens")),
    }
    prompt_total = _number(data.get("total_input_tokens"))
    input_uncached = usage["input"]
    cache_read = usage["cacheRead"]
    cache_write = usage["cacheWrite"]
    if (
        prompt_total is None
        and input_uncached is not None
        and cache_read is not None
        and cache_write is not None
    ):
        prompt_total = input_uncached + cache_read + cache_write
    tools = data.get("tools")
    return {
        "usage": usage,
        "prompt_total": prompt_total,
        "tools": tools if isinstance(tools, dict) else None,
        "warnings": [],
        "assistant_messages": data.get("assistant_messages"),
    }


def result_stats(result: dict[str, Any] | None) -> dict[str, Any] | None:
    if not isinstance(result, dict):
        return None
    agent = result.get("agent_result")
    if not isinstance(agent, dict):
        agent = result.get("stats")
    if not isinstance(agent, dict):
        return None
    prompt_total = _number(agent.get("n_input_tokens"))
    output = _number(agent.get("n_output_tokens"))
    cache_read = _number(agent.get("n_cache_tokens"))
    if prompt_total is None and output is None and cache_read is None:
        return None
    input_uncached = None
    if prompt_total is not None and cache_read is not None:
        input_uncached = max(0, prompt_total - cache_read)
    return {
        "usage": {
            "input": input_uncached,
            "output": output,
            "cacheRead": cache_read,
            "cacheWrite": None,
            "reasoning": None,
        },
        "prompt_total": prompt_total,
        "tools": None,
        "warnings": [
            (
                "metrics reconstructed from Harbor result stats; cache write is unknown "
                "and uncached input is estimated"
            )
        ],
        "assistant_messages": None,
    }


def _metrics_from_usage(
    usage: dict[str, Any],
    *,
    prompt_total: float | None,
    complete: bool,
    source: str,
    warnings: list[str],
) -> dict[str, Any]:
    input_uncached = _number(usage.get("input"))
    cache_read = _number(usage.get("cacheRead"))
    cache_write = _number(usage.get("cacheWrite"))
    output = _number(usage.get("output"))
    reasoning = _number(usage.get("reasoning"))
    if (
        prompt_total is None
        and input_uncached is not None
        and cache_read is not None
        and cache_write is not None
    ):
        prompt_total = input_uncached + cache_read + cache_write
    total = (
        prompt_total + output
        if prompt_total is not None and output is not None
        else None
    )
    return {
        "source": source,
        "complete": complete,
        "prompt_total": prompt_total,
        "input_uncached": input_uncached,
        "cache_read": cache_read,
        "cache_write": cache_write,
        "output": output,
        "total_tokens": total,
        "reasoning": reasoning,
        "warnings": warnings,
        "tools": None,
    }


def _terminal_flags(
    trace: dict[str, Any] | None, raw: dict[str, Any] | None
) -> tuple[bool, bool]:
    trace_terminal = bool(
        trace is not None
        and trace.get("available")
        and trace.get("valid_json")
        and trace.get("agent_end")
        and trace.get("final_stop_ok")
    )
    raw_terminal = bool(
        raw is not None
        and raw.get("available")
        and raw.get("valid_json")
        and raw.get("terminal_complete")
    )
    return trace_terminal, raw_terminal


def _fallback_complete(fallback_metrics: dict[str, Any] | None) -> bool:
    usage = (fallback_metrics or {}).get("usage") or {}
    return bool(
        fallback_metrics is not None
        and fallback_metrics.get("prompt_total") is not None
        and all(
            _number(usage.get(key)) is not None
            for key in ("input", "output", "cacheRead", "cacheWrite")
        )
    )


def _trace_metrics(
    trace: dict[str, Any] | None, warnings: list[str]
) -> dict[str, Any] | None:
    if trace is None:
        return None
    warnings.extend(trace.get("warnings") or [])
    usage = trace.get("usage") or {}
    input_uncached = _number(usage.get("input"))
    cache_read = _number(usage.get("cacheRead"))
    cache_write = _number(usage.get("cacheWrite"))
    prompt_total = None
    if (
        input_uncached is not None
        and cache_read is not None
        and cache_write is not None
    ):
        prompt_total = input_uncached + cache_read + cache_write
    usable = trace.get("assistant_messages", 0) > 0 and any(
        value is not None for value in usage.values()
    )
    if not usable:
        return None
    return _metrics_from_usage(
        usage,
        prompt_total=prompt_total,
        complete=bool(trace.get("usage_complete")),
        source="trace",
        warnings=list(trace.get("warnings") or []),
    )


def _metrics_from_fallback_usage(
    fallback_metrics: dict[str, Any],
    warnings: list[str],
    terminal: bool,
    numeric_complete: bool,
) -> dict[str, Any]:
    warnings.extend(fallback_metrics.get("warnings") or [])
    metrics_warnings = list(fallback_metrics.get("warnings") or [])
    if not terminal:
        fallback_warning = (
            "metrics.json fallback has no terminal evidence "
            "(agent_end/turn_finished); token metrics are incomplete"
        )
        warnings.append(fallback_warning)
        metrics_warnings.append(fallback_warning)
    if not numeric_complete:
        fallback_warning = (
            "metrics.json fallback is missing numeric input/output/cacheRead/"
            "cacheWrite/promptTotal counters; token metrics are incomplete"
        )
        warnings.append(fallback_warning)
        metrics_warnings.append(fallback_warning)
    return _metrics_from_usage(
        fallback_metrics["usage"],
        prompt_total=fallback_metrics.get("prompt_total"),
        complete=bool(terminal and numeric_complete),
        source="metrics_json",
        warnings=metrics_warnings,
    )


def _metrics_from_result_stats(
    result: dict[str, Any] | None, warnings: list[str]
) -> dict[str, Any] | None:
    fallback = result_stats(result)
    if fallback is None:
        return None
    warnings.extend(fallback.get("warnings") or [])
    return _metrics_from_usage(
        fallback["usage"],
        prompt_total=fallback.get("prompt_total"),
        complete=False,
        source="result_stats",
        warnings=list(fallback.get("warnings") or []),
    )


def _usage_mismatches(trace: dict[str, Any] | None, raw: dict[str, Any]) -> list[str]:
    trace_usage = trace.get("usage") if trace is not None else {}
    if not isinstance(trace_usage, dict):
        trace_usage = {}
    raw_usage = raw["usage"]
    mismatches: list[str] = []
    for key in ("input", "output", "cacheRead", "cacheWrite"):
        trace_value = _number(trace_usage.get(key))
        raw_value = _number(raw_usage.get(key))
        if trace_value is None or raw_value is None or trace_value != raw_value:
            mismatches.append(key)
    return mismatches


def _spore_raw_cross_check(
    raw: dict[str, Any],
    raw_terminal: bool,
    trace: dict[str, Any] | None,
    metrics: dict[str, Any],
    warnings: list[str],
) -> None:
    if not raw_terminal:
        raw_reasons = "; ".join(
            str(item) for item in (raw.get("warnings") or []) if item
        )
        warning = (
            "normalized trace claims complete usage but the raw Spore log "
            "does not confirm a complete run"
            + (f": {raw_reasons}" if raw_reasons else "")
            + "; token metrics are marked incomplete"
        )
        warnings.append(warning)
        metrics["warnings"].append(warning)
        metrics["spore_raw_cross_check"] = "raw_incomplete"
        metrics["complete"] = False
        return
    mismatches = _usage_mismatches(trace, raw)
    if not mismatches:
        metrics["spore_raw_cross_check"] = "match"
        return
    warning = (
        "Spore normalized trace usage differs from raw protocol usage for: "
        + ", ".join(mismatches)
        + "; token metrics are marked incomplete"
    )
    warnings.append(warning)
    metrics["warnings"].append(warning)
    metrics["spore_raw_cross_check"] = "mismatch"
    metrics["complete"] = False


def _attach_tools(
    metrics: dict[str, Any],
    trace: dict[str, Any] | None,
    fallback_metrics: dict[str, Any] | None,
) -> None:
    trace_tools = trace.get("tools") if trace is not None else None
    fallback_tools = (
        fallback_metrics.get("tools") if fallback_metrics is not None else None
    )
    metrics["tools"] = trace_tools if trace_tools is not None else fallback_tools
    tools_source = None
    if trace_tools is not None:
        tools_source = "trace"
    elif fallback_tools is not None:
        tools_source = "metrics_json"
    metrics["tools_source"] = tools_source


def _attach_counters(
    metrics: dict[str, Any], trace: dict[str, Any] | None, raw: dict[str, Any] | None
) -> None:
    metrics["rate_limit_events"] = trace.get("rate_limit_events", 0) if trace else 0
    metrics["final_stop_reason"] = trace.get("final_stop_reason") if trace else None
    metrics["trace_available"] = trace is not None and trace.get("available", False)
    observation = trace if trace is not None else raw
    if observation is None:
        return
    for key in (
        "thinking_chars",
        "thinking_events",
        "requests",
        "failed_tool_calls",
        "tool_failure_classes",
    ):
        value = observation.get(key)
        if value is not None:
            metrics[key] = value


def _attach_changes(metrics: dict[str, Any], agent_dir: Path) -> None:
    changed = _changed_files_from_diff(agent_dir / "git.diff")
    if changed is None:
        return
    metrics["product_files_changed"], metrics["test_files_changed"] = changed


def _attach_observation(
    metrics: dict[str, Any],
    trace: dict[str, Any] | None,
    raw: dict[str, Any] | None,
    fallback_metrics: dict[str, Any] | None,
    agent_dir: Path,
) -> None:
    _attach_tools(metrics, trace, fallback_metrics)
    _attach_counters(metrics, trace, raw)
    _attach_changes(metrics, agent_dir)


def _load_trace(agent_dir: Path) -> dict[str, Any] | None:
    path = agent_dir / "stdout.jsonl"
    return parse_trace(path) if path.is_file() else None


def _load_metrics_json(agent_dir: Path) -> dict[str, Any] | None:
    path = agent_dir / "metrics.json"
    return metrics_from_json(path) if path.is_file() else None


def _load_raw(agent_dir: Path, harness: str) -> dict[str, Any] | None:
    if harness != "spore":
        return None
    path = agent_dir / "spore-rpc.jsonl"
    return parse_spore_raw(path) if path.is_file() else None


def _select_metrics(
    trace: dict[str, Any] | None,
    raw: dict[str, Any] | None,
    fallback_metrics: dict[str, Any] | None,
    trace_terminal: bool,
    raw_terminal: bool,
    result: dict[str, Any] | None,
    warnings: list[str],
) -> tuple[dict[str, Any] | None, str | None]:
    trace_metrics = _trace_metrics(trace, warnings)
    raw_available = raw is not None and raw.get("available")
    trace_complete = trace_metrics is not None and trace_metrics.get("complete") is True
    if trace_metrics is not None and (trace_complete or not raw_available):
        return trace_metrics, "trace"
    # A partial trace must not win over an available raw Spore log.
    if raw is not None and raw_available:
        warnings.extend(raw.get("warnings") or [])
        metrics = _metrics_from_usage(
            raw["usage"],
            prompt_total=raw.get("prompt_total"),
            complete=raw_terminal,
            source="spore_raw",
            warnings=list(raw.get("warnings") or []),
        )
        return metrics, "spore_raw"
    if fallback_metrics is not None:
        metrics = _metrics_from_fallback_usage(
            fallback_metrics,
            warnings,
            trace_terminal or raw_terminal,
            _fallback_complete(fallback_metrics),
        )
        return metrics, "metrics_json"
    fallback = _metrics_from_result_stats(result, warnings)
    if fallback is None:
        return None, None
    return fallback, "result_stats"


def load_attempt_metrics(
    agent_dir: Path,
    *,
    harness: str,
    result: dict[str, Any] | None,
    warnings: list[str],
) -> tuple[dict[str, Any] | None, str | None]:
    trace = _load_trace(agent_dir)
    fallback_metrics = _load_metrics_json(agent_dir)
    raw = _load_raw(agent_dir, harness)
    trace_terminal, raw_terminal = _terminal_flags(trace, raw)
    metrics, source = _select_metrics(
        trace,
        raw,
        fallback_metrics,
        trace_terminal,
        raw_terminal,
        result,
        warnings,
    )
    if metrics is None:
        return None, None
    _attach_observation(metrics, trace, raw, fallback_metrics, agent_dir)
    if harness == "spore" and raw is not None and metrics.get("source") == "trace":
        _spore_raw_cross_check(raw, raw_terminal, trace, metrics, warnings)
    return metrics, source


def _load_json_optional(path: Path, warnings: list[str], label: str) -> Any | None:
    try:
        return json.loads(path.read_text())
    except FileNotFoundError:
        return None
    except (OSError, json.JSONDecodeError) as error:
        warnings.append(f"{label} is unreadable: {error}")
        return None


def _batch_source(
    run_dir: Path, name: str, record: Any, integrity: list[str]
) -> BatchSource | None:
    if not isinstance(record, dict):
        integrity.append(f"batch {name} is not an object")
        return None
    relative = record.get("external")
    if not isinstance(relative, str):
        integrity.append(f"batch {name} has no external directory")
        return None
    external = _safe_path(run_dir, relative)
    if external is None:
        integrity.append(f"batch {name} external path escapes the run directory")
        return None
    batch_tasks = tuple(record.get("tasks") or ())
    if not all(isinstance(task, str) for task in batch_tasks):
        integrity.append(f"batch {name} has invalid tasks")
        return None
    return BatchSource(
        name=name,
        root=external,
        state_path=external / STATE_FILE,
        tasks=batch_tasks,
    )


def _load_batch_sources(
    run_dir: Path, checkpoint: dict[str, Any], integrity: list[str]
) -> tuple[list[BatchSource], list[str]]:
    batch_records = checkpoint.get("batches")
    if not isinstance(batch_records, dict):
        raise AnalysisError("checkpoint has no batches")
    batches: list[BatchSource] = []
    covered: list[str] = []
    for name, record in batch_records.items():
        source = _batch_source(run_dir, str(name), record, integrity)
        if source is None:
            continue
        covered.extend(source.tasks)
        batches.append(source)
    return batches, covered


def _goal_dimensions(
    config: dict[str, Any], message: str
) -> tuple[tuple[str, ...], tuple[str, ...], int]:
    tasks = tuple((config.get("dataset") or {}).get("pilot_tasks") or ())
    harnesses = tuple(config.get("harnesses") or ())
    attempts = config.get("attempts")
    if not tasks or not harnesses or not isinstance(attempts, int) or attempts < 1:
        raise AnalysisError(message)
    return tasks, harnesses, attempts


def _milestones(
    run_dir: Path, checkpoint: dict[str, Any], integrity: list[str]
) -> list[dict[str, Any]]:
    path = run_dir / str(checkpoint.get("milestones") or "milestones.jsonl")
    if not path.resolve().is_relative_to(run_dir):
        integrity.append("milestone journal path escapes the run directory")
        return []
    return read_milestones(path)


def _managed_input(
    run_dir: Path, warnings: list[str], integrity: list[str]
) -> AnalysisInput:
    checkpoint_path = run_dir / CHECKPOINT
    checkpoint = _load_json_optional(checkpoint_path, warnings, "checkpoint")
    if not isinstance(checkpoint, dict):
        raise AnalysisError(f"checkpoint is not an object: {checkpoint_path}")
    config_path = run_dir / "inputs" / "config.json"
    config = _load_json_optional(config_path, warnings, "config snapshot")
    if not isinstance(config, dict):
        raise AnalysisError(f"missing config snapshot: {config_path}")
    tasks, harnesses, attempts = _goal_dimensions(
        config, "config snapshot has no valid tasks/harnesses/attempts"
    )
    batches, covered = _load_batch_sources(run_dir, checkpoint, integrity)
    if sorted(covered) != sorted(tasks):
        integrity.append(
            "batch task coverage does not match the config snapshot exactly"
        )
    sources = [
        "inputs/config.json",
        "inputs/manifest.json",
        CHECKPOINT,
        "milestones.jsonl",
        *(f"batches/{batch.name}/external/state.json" for batch in batches),
    ]
    return AnalysisInput(
        root=run_dir,
        config=config,
        tasks=tasks,
        harnesses=harnesses,
        attempts=attempts,
        batches=batches,
        milestones=_milestones(run_dir, checkpoint, integrity),
        sources=sources,
        managed=True,
        warnings=warnings,
        integrity_errors=integrity,
    )


def _external_input(input_path: Path, warnings: list[str]) -> AnalysisInput:
    state = _load_json_optional(input_path, warnings, "external state")
    if not isinstance(state, dict):
        raise AnalysisError(f"external state is not an object: {input_path}")
    config = state.get("config")
    if not isinstance(config, dict):
        raise AnalysisError("external state has no saved config")
    tasks, harnesses, attempts = _goal_dimensions(
        config, "external state config has no valid tasks/harnesses/attempts"
    )
    root = input_path.parent
    return AnalysisInput(
        root=root,
        config=config,
        tasks=tasks,
        harnesses=harnesses,
        attempts=attempts,
        batches=[
            BatchSource(
                name="external",
                root=root,
                state_path=input_path,
                tasks=tasks,
            )
        ],
        milestones=[],
        sources=[str(input_path.relative_to(root))],
        managed=False,
        warnings=warnings,
        integrity_errors=[],
    )


def _load_analysis_input(run_dir: Path) -> AnalysisInput:
    run_dir = run_dir.expanduser().resolve()
    warnings: list[str] = []
    integrity: list[str] = []
    if (run_dir / CHECKPOINT).is_file():
        return _managed_input(run_dir, warnings, integrity)
    input_path = run_dir / STATE_FILE if run_dir.is_dir() else run_dir
    if not input_path.is_file():
        raise AnalysisError(
            f"no checkpoint.json and no external state.json under {run_dir}"
        )
    return _external_input(input_path, warnings)


def _outcome(
    *,
    state_status: str,
    reward: float | None,
    exception: Any,
    rate_limited: bool,
) -> tuple[str, bool, bool]:
    if state_status == "running":
        return "running", False, False
    if state_status in ("missing", "interrupted", "blocked"):
        return state_status, False, False
    if reward not in (None, 0, 1):
        return "invalid_reward", False, False
    if reward is None:
        if rate_limited:
            return "rate_limited", False, False
        if exception:
            return "exception", False, False
        return "ungraded", False, False
    if reward == 1 and exception is None:
        return "passed", True, True
    if reward == 0 and exception is None:
        return "verifier_failed", False, True
    return "exception", False, True


def _result_evidence(
    data: AnalysisInput,
    batch: BatchSource,
    record: dict[str, Any],
    task: str,
    harness: str,
    attempt: int,
    warnings: list[str],
    integrity_errors: list[str],
) -> tuple[Path | None, dict[str, Any] | None, str | None]:
    relative = record.get("result")
    if not isinstance(relative, str):
        return None, None, None
    path = _safe_path(batch.root, relative)
    if path is None:
        integrity_errors.append(
            f"{task}/{harness}/{attempt}: result path escapes its batch directory"
        )
        return None, None, None
    evidence = (
        str(path.relative_to(data.root))
        if path.is_relative_to(data.root)
        else str(path)
    )
    if not path.is_file():
        warnings.append("record points to a missing result.json")
        return path, None, evidence
    loaded = _load_json_optional(path, warnings, "result")
    return path, (loaded if isinstance(loaded, dict) else None), evidence


def _reward_from_verifier(result: dict[str, Any]) -> int | None:
    verifier = (result.get("verifier_result") or {}).get("rewards") or {}
    reward = verifier.get("reward")
    return reward if reward in (0, 1, None) else None


def _attempt_metrics(
    agent_dir: Path | None,
    harness: str,
    result: dict[str, Any] | None,
    warnings: list[str],
) -> tuple[dict[str, Any] | None, str | None]:
    if agent_dir is None or not agent_dir.is_dir():
        return None, None
    try:
        return load_attempt_metrics(
            agent_dir, harness=harness, result=result, warnings=warnings
        )
    except Exception as error:  # noqa: BLE001 - one bad trace must not hide others
        warnings.append(f"metrics analysis failed: {error}")
        return None, None


def _exception_type(exception: Any) -> str | None:
    if isinstance(exception, dict):
        return exception.get("exception_type")
    if exception:
        return type(exception).__name__
    return None


def _row_record_facts(
    data: AnalysisInput,
    batch: BatchSource,
    record: dict[str, Any] | None,
    task: str,
    harness: str,
    attempt: int,
    row_warnings: list[str],
    integrity_errors: list[str],
) -> tuple[str, Any, Any, dict[str, Any] | None, Path | None, str | None, int]:
    if record is None:
        row_warnings.append("expected attempt is missing from all batch states")
        return "missing", None, None, None, None, None, 0
    state_status = str(record.get("status", "unknown"))
    raw_reward = record.get("reward")
    reward = raw_reward if raw_reward in (0, 1, None) else None
    if raw_reward not in (0, 1, None):
        row_warnings.append(f"non-binary reward recorded: {raw_reward!r}")
    exception = record.get("exception")
    events = record.get("rate_limit_events") or []
    rate_limit_events = len(events) if isinstance(events, list) else int(events or 0)
    result_path, result, evidence = _result_evidence(
        data, batch, record, task, harness, attempt, row_warnings, integrity_errors
    )
    if result is not None and reward is None:
        reward = _reward_from_verifier(result)
    return (
        state_status,
        reward,
        exception,
        result,
        result_path,
        evidence,
        rate_limit_events,
    )


def _row_changed_files(agent_dir: Path | None) -> tuple[list[str], list[str]]:
    if agent_dir is None:
        return [], []
    changed = _changed_files_from_diff(agent_dir / "git.diff")
    if changed is None:
        return [], []
    return changed


def _build_row(
    data: AnalysisInput,
    batch: BatchSource,
    record: dict[str, Any] | None,
    *,
    task: str,
    harness: str,
    attempt: int,
    warnings: list[str],
    integrity_errors: list[str],
) -> dict[str, Any]:
    row_warnings: list[str] = []
    (
        state_status,
        reward,
        exception,
        result,
        result_path,
        evidence,
        rate_limit_events,
    ) = _row_record_facts(
        data, batch, record, task, harness, attempt, row_warnings, integrity_errors
    )

    if exception is not None and reward is not None:
        row_warnings.append(
            f"reward {reward!r} is recorded alongside an exception; "
            "the attempt is treated as an exception, not a clean pass/fail"
        )

    agent_dir = result_path.parent / "agent" if result_path is not None else None
    metrics, metrics_source = _attempt_metrics(agent_dir, harness, result, row_warnings)
    if metrics is None:
        row_warnings.append("no token/tool metrics available")
    if metrics is not None:
        rate_limit_events = max(
            rate_limit_events, int(metrics.get("rate_limit_events") or 0)
        )

    outcome, passed, graded = _outcome(
        state_status=state_status,
        reward=reward,
        exception=exception,
        rate_limited=rate_limit_events > 0,
    )
    exception_type = _exception_type(exception)
    if outcome in ("passed", "verifier_failed") and state_status != "graded":
        # The state says failed/ungraded but a durable verifier result exists.
        # Keep the verifier outcome and make the inconsistency visible.
        row_warnings.append(
            f"state status {state_status!r} disagrees with a binary verifier reward"
        )
    if outcome == "running" and metrics is not None:
        # A live trace is intentionally not aggregated as a completed result.
        row_warnings.append("live running trace is not included in aggregate metrics")
        metrics = None
        metrics_source = None

    warnings.extend(row_warnings)
    product_files, test_files = _row_changed_files(agent_dir)
    return {
        "task": task,
        "harness": harness,
        "attempt": attempt,
        "batch": batch.name,
        "state_status": state_status,
        "outcome": outcome,
        "reward": reward,
        "passed": passed,
        "graded": graded,
        "rate_limited": rate_limit_events > 0 and not graded,
        "rate_limit_events": rate_limit_events,
        "exception_type": exception_type,
        "evidence": evidence,
        "seconds": (
            (result or {}).get("agent_execution_time_sec")
            or (result or {}).get("execution_time_sec")
            or _agent_seconds(agent_dir)
        ),
        "metrics": metrics,
        "metrics_source": metrics_source,
        "product_files_changed": product_files,
        "test_files_changed": test_files,
        "warnings": row_warnings,
    }


def _agent_seconds(agent_dir: Path | None) -> float | None:
    if agent_dir is None:
        return None
    timing = agent_dir / "timing.json"
    try:
        value = json.loads(timing.read_text())
    except (OSError, json.JSONDecodeError):
        return None
    seconds = value.get("seconds") if isinstance(value, dict) else None
    return (
        float(seconds)
        if isinstance(seconds, (int, float)) and not isinstance(seconds, bool)
        else None
    )


def _empty_expected_rows(
    data: AnalysisInput,
    observed: dict[tuple[str, str, int], dict[str, Any]],
    warnings: list[str],
    integrity_errors: list[str],
) -> list[dict[str, Any]]:
    rows = []
    for task in data.tasks:
        for harness in data.harnesses:
            for attempt in range(1, data.attempts + 1):
                identity = (task, harness, attempt)
                if identity in observed:
                    continue
                batch = BatchSource(
                    "missing", data.root, data.root / STATE_FILE, (task,)
                )
                rows.append(
                    _build_row(
                        data,
                        batch,
                        None,
                        task=task,
                        harness=harness,
                        attempt=attempt,
                        warnings=warnings,
                        integrity_errors=integrity_errors,
                    )
                )
    return rows


def _record_identity(
    batch: BatchSource, key: Any, record: dict[str, Any]
) -> tuple[tuple[str, str, int] | None, str | None]:
    task = record.get("task")
    harness = record.get("harness")
    attempt = record.get("attempt")
    if (
        not isinstance(task, str)
        or not isinstance(harness, str)
        or not isinstance(attempt, int)
    ):
        return None, f"batch {batch.name} record {key!r} lacks task/harness/attempt"
    return (task, harness, attempt), None


def _collect_batch_records(
    data: AnalysisInput,
    batch: BatchSource,
    records: dict[str, Any],
    observed: dict[tuple[str, str, int], dict[str, Any]],
    warnings: list[str],
    integrity: list[str],
) -> None:
    expected = {
        (t, h, a)
        for t in data.tasks
        for h in data.harnesses
        for a in range(1, data.attempts + 1)
    }
    for key, record in records.items():
        if not isinstance(record, dict):
            integrity.append(f"batch {batch.name} record {key!r} is not an object")
            continue
        identity, problem = _record_identity(batch, key, record)
        if identity is None:
            integrity.append(str(problem))
            continue
        if identity not in expected:
            integrity.append(
                f"batch {batch.name} contains unexpected attempt {identity!r}"
            )
            continue
        if identity in observed:
            integrity.append(f"duplicate attempt identity across batches: {identity!r}")
            continue
        observed[identity] = _build_row(
            data,
            batch,
            record,
            task=identity[0],
            harness=identity[1],
            attempt=identity[2],
            warnings=warnings,
            integrity_errors=integrity,
        )


def _collect_rows(data: AnalysisInput) -> tuple[list[dict[str, Any]], list[str]]:
    warnings = list(data.warnings)
    integrity = list(data.integrity_errors)
    observed: dict[tuple[str, str, int], dict[str, Any]] = {}
    for batch in data.batches:
        state = _load_json_optional(
            batch.state_path, warnings, f"state for batch {batch.name}"
        )
        if not isinstance(state, dict):
            warnings.append(f"batch {batch.name} has no readable external state")
            continue
        records = state.get("attempts")
        if records is None:
            records = {}
        if not isinstance(records, dict):
            integrity.append(f"batch {batch.name} attempts is not an object")
            continue
        _collect_batch_records(data, batch, records, observed, warnings, integrity)
    missing = _empty_expected_rows(data, observed, warnings, integrity)
    rows = list(observed.values()) + missing
    order = {task: index for index, task in enumerate(data.tasks)}
    harness_order = {harness: index for index, harness in enumerate(data.harnesses)}
    rows.sort(
        key=lambda row: (
            order[row["task"]],
            harness_order[row["harness"]],
            row["attempt"],
        )
    )
    return rows, integrity


def _sum_values(
    rows: Iterable[dict[str, Any]], key: str
) -> tuple[int | float | None, int]:
    values = [
        row["metrics"].get(key)
        for row in rows
        if row.get("metrics") is not None and row["metrics"].get(key) is not None
    ]
    return (sum(values) if values else None), len(values)


def _add_tool_counters(
    totals: dict[str, dict[str, Any]], tools: dict[str, Any]
) -> None:
    for name, entry in tools.items():
        if not isinstance(entry, dict):
            continue
        target = totals.setdefault(name, dict.fromkeys(TOOL_COUNTERS, 0))
        for key in TOOL_COUNTERS:
            value = entry.get(key)
            if isinstance(value, int) and not isinstance(value, bool):
                target[key] += value


def _tool_totals(rows: list[dict[str, Any]]) -> tuple[dict[str, Any] | None, int]:
    observed = [
        row["metrics"]["tools"]
        for row in rows
        if row.get("metrics") is not None
        and isinstance(row["metrics"].get("tools"), dict)
    ]
    if not observed:
        return None, 0
    totals: dict[str, dict[str, Any]] = {}
    for tools in observed:
        _add_tool_counters(totals, tools)
    for entry in totals.values():
        completed = entry["succeeded"] + entry["failed"]
        entry["success_rate"] = entry["succeeded"] / completed if completed else None
    return totals, len(observed)


def _task_summary(rows: list[dict[str, Any]], task: str) -> dict[str, Any]:
    task_rows = [row for row in rows if row["task"] == task]
    all_graded = bool(task_rows) and all(row["graded"] for row in task_rows)
    all_passed = bool(task_rows) and all(
        row["outcome"] == "passed" for row in task_rows
    )
    return {
        "attempts": len(task_rows),
        "graded": sum(row["graded"] for row in task_rows),
        "passed": sum(row["outcome"] == "passed" for row in task_rows),
        "all_graded": all_graded,
        "all_passed": all_passed,
        "outcomes": [row["outcome"] for row in task_rows],
    }


def _cache_share(complete_rows: list[dict[str, Any]]) -> tuple[float | None, int]:
    cache_rows = [
        row
        for row in complete_rows
        if row["metrics"].get("prompt_total") is not None
        and row["metrics"].get("cache_read") is not None
        and row["metrics"]["prompt_total"] > 0
    ]
    cache_read = sum(row["metrics"]["cache_read"] for row in cache_rows)
    prompt_for_cache = sum(row["metrics"]["prompt_total"] for row in cache_rows)
    share = cache_read / prompt_for_cache if prompt_for_cache else None
    return share, len(cache_rows)


def _failure_totals(rows: list[dict[str, Any]]) -> dict[str, int]:
    totals = _empty_failure_classes()
    for row in rows:
        counts = _normalize_failure_classes(row["metrics"].get("tool_failure_classes"))
        if counts is None:
            continue
        for key, value in counts.items():
            totals[key] += value
    return totals


def _count_keys(rows: list[dict[str, Any]], key: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    for row in rows:
        if row.get(key):
            counts[row[key]] = counts.get(row[key], 0) + 1
    return counts


def summarize_harness(
    rows: list[dict[str, Any]], data: AnalysisInput, harness: str
) -> dict[str, Any]:
    selected = [
        row for row in rows if row["harness"] == harness and row["task"] in data.tasks
    ]
    expected = len(data.tasks) * data.attempts
    graded = sum(row["graded"] for row in selected)
    passed = sum(row["outcome"] == "passed" for row in selected)
    task_summaries = {task: _task_summary(selected, task) for task in data.tasks}
    fully_solved = sum(
        summary["all_graded"] and summary["all_passed"]
        for summary in task_summaries.values()
    )
    metrics_rows = [row for row in selected if row.get("metrics") is not None]
    complete_rows = [
        row for row in metrics_rows if row["metrics"].get("complete") is True
    ]
    token_sums = {key: _sum_values(complete_rows, key) for key in TOKEN_KEYS}
    cache_share, cache_share_attempts = _cache_share(complete_rows)
    tools, tool_attempts = _tool_totals(selected)
    thinking_chars = sum(
        int(row["metrics"].get("thinking_chars") or 0) for row in metrics_rows
    )
    thinking_events = sum(
        int(row["metrics"].get("thinking_events") or 0) for row in metrics_rows
    )
    requests = sum(int(row["metrics"].get("requests") or 0) for row in metrics_rows)
    failed_tool_calls = sum(
        int(row["metrics"].get("failed_tool_calls") or 0) for row in metrics_rows
    )
    product_files = sorted(
        {path for row in selected for path in row.get("product_files_changed", [])}
    )
    test_files = sorted(
        {path for row in selected for path in row.get("test_files_changed", [])}
    )
    outcomes = _count_keys(selected, "outcome")
    source_counts = _count_keys(selected, "metrics_source")
    rates = [row for row in selected if row["rate_limit_events"]]
    return {
        "expected_attempts": expected,
        "observed_attempts": sum(row["state_status"] != "missing" for row in selected),
        "graded_attempts": graded,
        "passed_attempts": passed,
        "attempt_pass_rate": passed / graded if graded else None,
        "tasks_fully_solved": fully_solved,
        "tasks_with_graded_attempts": sum(
            summary["graded"] > 0 for summary in task_summaries.values()
        ),
        "total_tasks": len(data.tasks),
        "outcomes": outcomes,
        "task_results": task_summaries,
        "metrics_attempts": len(complete_rows),
        "metrics_observed_attempts": len(metrics_rows),
        "incomplete_metrics_attempts": sum(
            not row["metrics"].get("complete") for row in metrics_rows
        ),
        "token_sums": {
            key: {"sum": value, "observed_attempts": count}
            for key, (value, count) in token_sums.items()
        },
        "cache_read_share_of_prompt": cache_share,
        "cache_share_observed_attempts": cache_share_attempts,
        "tools": tools,
        "tool_attempts": tool_attempts,
        "thinking_chars": thinking_chars,
        "thinking_events": thinking_events,
        "requests": requests,
        "failed_tool_calls": failed_tool_calls,
        "tool_failure_classes": _failure_totals(metrics_rows),
        "product_files_changed": product_files,
        "test_files_changed": test_files,
        "rate_limit_attempts": len(rates),
        "rate_limit_events": sum(row["rate_limit_events"] for row in selected),
        "metrics_sources": source_counts,
        "unavailable_metrics_attempts": sum(
            row.get("metrics") is None
            for row in selected
            if row["state_status"] != "missing"
        ),
    }


def _outcome_label(passed: bool, graded: bool) -> str:
    """Return the outcome label for one side of a paired comparison."""
    if passed:
        return "passed"
    return "failed" if graded else "not_graded"


def _side_outcome(rows: list[dict[str, Any]]) -> tuple[bool, bool]:
    """Return the graded and passed flags for one harness on one task."""
    graded = bool(rows) and all(row["graded"] for row in rows)
    passed = graded and all(row["outcome"] == "passed" for row in rows)
    return graded, passed


def _paired_comparisons(
    rows: list[dict[str, Any]], data: AnalysisInput
) -> dict[str, Any]:
    result: dict[str, Any] = {}
    if len(data.harnesses) != 2:
        return result
    left, right = data.harnesses
    task_results: dict[str, Any] = {}
    differences: list[float] = []
    for task in data.tasks:
        left_rows = [
            row for row in rows if row["task"] == task and row["harness"] == left
        ]
        right_rows = [
            row for row in rows if row["task"] == task and row["harness"] == right
        ]
        left_graded, left_passed = _side_outcome(left_rows)
        right_graded, right_passed = _side_outcome(right_rows)
        comparable = left_graded and right_graded
        if comparable:
            differences.append(float(left_passed) - float(right_passed))
        task_results[task] = {
            "left_outcome": _outcome_label(left_passed, left_graded),
            "right_outcome": _outcome_label(right_passed, right_graded),
            "comparable": comparable,
        }
    result[f"{left} vs {right}"] = {
        "left": left,
        "right": right,
        "tasks": task_results,
        "paired_tasks": len(differences),
        "left_wins": sum(value > 0 for value in differences),
        "right_wins": sum(value < 0 for value in differences),
        "ties": sum(value == 0 for value in differences),
        "mean_difference": mean(differences) if differences else None,
    }
    return result


def _format_number(value: Any) -> str:
    if value is None:
        return "n/a"
    if isinstance(value, float):
        return f"{value:,.3f}".rstrip("0").rstrip(".")
    if isinstance(value, int):
        return f"{value:,}"
    return str(value)


def _percent(value: float | None) -> str:
    return "n/a" if value is None else f"{value:.1%}"


def _cell(value: Any) -> str:
    return str(value).replace("|", "\\|").replace("\n", " ")


def _results_rows(summary: dict[str, Any]) -> list[str]:
    lines: list[str] = []
    for harness in summary["config"]["harnesses"]:
        item = summary["harnesses"][harness]
        lines.append(
            f"| {_cell(harness)} | {item['observed_attempts']} / {item['expected_attempts']} "
            f"| {item['graded_attempts']} | {item['passed_attempts']} "
            f"| {_percent(item['attempt_pass_rate'])} "
            f"| {item['tasks_fully_solved']} / {item['total_tasks']} "
            f"| {item['rate_limit_attempts']} | {item['metrics_attempts']} |"
        )
    return lines


def _paired_section(summary: dict[str, Any]) -> list[str]:
    pair = next(iter(summary["paired_comparisons"].values()), None)
    if pair is None:
        return ["| n/a | n/a | n/a | n/a |"]
    lines = [
        f"| {_cell(task)} | {item['left_outcome']} | {item['right_outcome']} "
        f"| {'yes' if item['comparable'] else 'no'} |"
        for task, item in pair["tasks"].items()
    ]
    lines += [
        "",
        (
            f"Comparable tasks: {pair['paired_tasks']}; left wins: {pair['left_wins']}; "
            f"right wins: {pair['right_wins']}; ties: {pair['ties']}; "
            f"mean difference: {_format_number(pair['mean_difference'])}."
        ),
    ]
    return lines


def _token_rows(summary: dict[str, Any]) -> list[str]:
    lines: list[str] = []
    for harness in summary["config"]["harnesses"]:
        item = summary["harnesses"][harness]
        sums = item["token_sums"]
        lines.append(
            f"| {_cell(harness)} | {item['metrics_attempts']} "
            f"| {_format_number(sums['prompt_total']['sum'])} "
            f"| {_format_number(sums['input_uncached']['sum'])} "
            f"| {_format_number(sums['cache_read']['sum'])} "
            f"| {_format_number(sums['cache_write']['sum'])} "
            f"| {_percent(item['cache_read_share_of_prompt'])} "
            f"| {_format_number(sums['output']['sum'])} "
            f"| {_format_number(sums['total_tokens']['sum'])} "
            f"| {_format_number(sums['reasoning']['sum'])} |"
        )
    return lines


def _efficiency_rows(summary: dict[str, Any]) -> list[str]:
    lines: list[str] = []
    for harness in summary["config"]["harnesses"]:
        item = summary["harnesses"][harness]
        failures = item["tool_failure_classes"]
        lines.append(
            f"| {_cell(harness)} | {_format_number(item['requests'])} "
            f"| {_format_number(item['thinking_chars'])} "
            f"| {_format_number(item['failed_tool_calls'])} "
            f"| {failures['no_match']} | {failures['sigpipe']} "
            f"| {failures['range_denied']} | {failures['real_failure']} "
            f"| {failures['timeout']} "
            f"| {len(item['product_files_changed'])} "
            f"| {len(item['test_files_changed'])} |"
        )
    return lines


def _tool_rows(summary: dict[str, Any]) -> list[str]:
    lines: list[str] = []
    for harness in summary["config"]["harnesses"]:
        tools = summary["harnesses"][harness]["tools"] or {}
        for name, entry in sorted(
            tools.items(), key=lambda item: (-item[1]["fired"], item[0])
        ):
            lines.append(
                f"| {_cell(harness)} | {_cell(name)} | {entry['fired']} "
                f"| {entry['succeeded']} | {entry['failed']} | {entry['unfinished']} "
                f"| {_percent(entry['success_rate'])} |"
            )
    return lines or ["| n/a | n/a | n/a | n/a | n/a | n/a | n/a |"]


def _issue_lines(summary: dict[str, Any]) -> list[str]:
    issues: list[str] = []
    for harness in summary["config"]["harnesses"]:
        item = summary["harnesses"][harness]
        if item["rate_limit_attempts"]:
            issues.append(
                f"{harness}: {item['rate_limit_attempts']} attempt(s) with "
                f"{item['rate_limit_events']} rate-limit event(s)"
            )
    for row in summary["attempts"]:
        if row["outcome"] in (
            "running",
            "missing",
            "interrupted",
            "blocked",
            "ungraded",
        ):
            issues.append(
                f"{row['task']} / {row['harness']} / attempt {row['attempt']}: "
                f"{row['outcome']}"
            )
    if not issues:
        return ["- None observed."]
    return [f"- {_cell(issue)}" for issue in issues]


def _milestone_lines(summary: dict[str, Any]) -> list[str]:
    if not summary["milestones"]:
        return [
            "No checkpoint milestone journal was supplied for this input; the timeline is unavailable."
        ]
    lines = [
        "| Time | Event | Batch | Task | Harness | Attempt | Evidence |",
        "|---|---|---|---|---|---:|---|",
    ]
    for item in summary["milestones"]:
        if item.get("malformed"):
            lines.append(
                f"| n/a | malformed_milestone | n/a | n/a | n/a | n/a | line {item.get('line')} |"
            )
            continue
        lines.append(
            f"| {_cell(item.get('at', 'n/a'))} | {_cell(item.get('event', 'n/a'))} "
            f"| {_cell(item.get('batch', 'n/a'))} | {_cell(item.get('task', 'n/a'))} "
            f"| {_cell(item.get('harness', 'n/a'))} "
            f"| {_cell(item.get('attempt', 'n/a'))} "
            f"| {_cell(item.get('evidence', 'n/a'))} |"
        )
    return lines


def format_report(summary: dict[str, Any]) -> str:
    complete = summary["graded_complete"]
    title = "# Pig-plugins minimal vs Spore minimal"
    if not complete:
        title += " — INTERIM"
    lines = [
        title,
        "",
        f"Generated: {summary['generated_at']}",
        "",
        (
            f"Model: `{summary['config']['provider']}/{summary['config']['model']}` "
            f"with reasoning `{summary['config']['reasoning']}`."
        ),
        (
            f"Attempts: {summary['graded_attempts']} graded, "
            f"{summary['observed_attempts']} observed, "
            f"{summary['expected_attempts']} expected."
        ),
        "",
    ]
    if not complete:
        lines += [
            (
                "This is an interim report. Ungraded, running, missing or rate-limited "
                "attempts are not counted as failures or successes."
            ),
            "",
        ]
    lines += [
        "## Results",
        "",
        "| Harness | Observed / expected | Graded | Passed | Attempt pass rate (graded) | Fully solved tasks | Attempts with rate-limit events | Token-coverage attempts |",
        "|---|---:|---:|---:|---:|---:|---:|---:|",
    ]
    lines += _results_rows(summary)
    lines += [
        "",
        (
            "`Fully solved tasks` requires every scheduled attempt for that task to be "
            "graded and pass. Ungraded attempts are excluded from the pass-rate denominator."
        ),
        "",
        "## Paired task outcomes",
        "",
        "| Task | pig-plugins minimal | Spore minimal | Comparable |",
        "|---|---|---|---|",
    ]
    lines += _paired_section(summary)
    lines += [
        "",
        "## Tokens and cache",
        "",
        "| Harness | Complete token attempts | Prompt total | Uncached input | Cache read | Cache write | Cached-read share | Output | Total tokens | Reasoning |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    lines += _token_rows(summary)
    lines += [
        "",
        (
            "Prompt total = uncached input + cache read + cache write. Cache read and write "
            "are provider-reported per-request token counters, not unique context, and they "
            "are not a dollar estimate. Missing counters stay `n/a`; no zero is invented. "
            "Cache share uses only attempts where both prompt total and cache read exist."
        ),
        "",
        "## Efficiency observations",
        "",
        "| Harness | Requests | Thinking chars | Failed tools | No match | SIGPIPE | Range denied | Real failure | Timeout | Product files | Test files |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    lines += _efficiency_rows(summary)
    lines += [
        "",
        (
            "Observations come from attempts with available trace metrics. Requests are "
            "provider round trips; thinking chars are provider-exposed reasoning text; "
            "product/test files are split from the captured diff by path prefix."
        ),
        "",
        "## Tool calls",
        "",
        "| Harness | Tool | Fired | Succeeded | Failed | Unfinished | Success rate |",
        "|---|---|---:|---:|---:|---:|---:|",
    ]
    lines += _tool_rows(summary)
    lines += [
        "",
        (
            "Success rate = succeeded / (succeeded + failed); unfinished calls are excluded. "
            "A successful tool call only means the harness reported completion, not that the "
            "change was correct."
        ),
        "",
        "## Rate limits and unavailable results",
        "",
    ]
    lines += _issue_lines(summary)
    lines += [
        "",
        "## Run milestones (observed only)",
        "",
        (
            "Only durable runner events and final attempt states are listed. No agent "
            "behavioral milestones are inferred, and no milestone is invented from tool output."
        ),
        "",
    ]
    lines += _milestone_lines(summary)
    lines += [
        "",
        "## Sources",
        "",
        *(f"- `{_cell(source)}`" for source in summary["sources"]),
        "",
        "## Limitations",
        "",
        "- Sample size is small; this report does not establish a general harness ranking.",
        "- Batching and per-harness lanes change concurrency and can change latency and token counts.",
        "- Token sums cover only attempts with complete usage records. Incomplete traces, running attempts and result-only fallbacks do not contribute to comparable token totals. Cached tokens are cumulative per request and can overlap; they are not deduplicated context and do not prove a discount.",
        "- Cache write is unavailable in some fallback sources; the report leaves it `n/a` instead of guessing.",
        "- Spore does not expose the full system prompt or model transcript, so no input-token source breakdown is fabricated. Pig usage may expose a system prompt but this report does not estimate billing categories.",
        "- Ungraded, running, missing and rate-limited attempts are not treated as failures or successes.",
        "- Harbor owns the disposable task container and its network policy. Spore runs with `--backend none`, `--profile yolo`, `--permission-mode yolo`, `--tools-profile minimal` and `--no-delegate`; this is safe only inside the disposable benchmark container.",
        "",
    ]
    if summary["integrity_errors"]:
        lines += ["## Integrity errors", ""]
        lines.extend(f"- {_cell(item)}" for item in summary["integrity_errors"])
        lines.append("")
    if summary["warnings"]:
        lines += ["## Analysis warnings", ""]
        lines.extend(f"- {_cell(item)}" for item in summary["warnings"])
        lines.append("")
    return "\n".join(lines)


def _atomic_write_text(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    temporary = Path(temporary_name)
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "w") as stream:
            stream.write(text)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
    finally:
        try:
            temporary.unlink()
        except FileNotFoundError:
            pass


def analyze(
    run: str | os.PathLike[str], output: str | os.PathLike[str] | None = None
) -> dict[str, Any]:
    data = _load_analysis_input(Path(run))
    rows, integrity_errors = _collect_rows(data)
    warnings = list(data.warnings)
    for row in rows:
        warnings.extend(row.get("warnings") or [])
    summaries = {
        harness: summarize_harness(rows, data, harness) for harness in data.harnesses
    }
    expected_attempts = len(data.tasks) * len(data.harnesses) * data.attempts
    graded_attempts = sum(row["graded"] for row in rows)
    observed_attempts = sum(row["state_status"] != "missing" for row in rows)
    scheduled_complete = (
        not integrity_errors
        and len(rows) == expected_attempts
        and all(
            row["outcome"]
            in ("passed", "verifier_failed", "ungraded", "rate_limited", "exception")
            for row in rows
        )
    )
    graded_complete = (
        not integrity_errors
        and len(rows) == expected_attempts
        and all(row["graded"] for row in rows)
    )
    summary = {
        "schema_version": 1,
        "generated_at": datetime.now(UTC).isoformat(timespec="seconds"),
        "input": str(data.root),
        "config": _redact(data.config),
        "expected_attempts": expected_attempts,
        "observed_attempts": observed_attempts,
        "graded_attempts": graded_attempts,
        "scheduled_complete": scheduled_complete,
        "graded_complete": graded_complete,
        "complete": graded_complete,
        "harnesses": summaries,
        "paired_comparisons": _paired_comparisons(rows, data),
        "attempts": rows,
        "milestones": data.milestones,
        "sources": data.sources,
        "warnings": sorted(set(warnings)),
        "integrity_errors": integrity_errors,
        "cache_semantics": {
            "prompt_total": "uncached input + cache read + cache write",
            "cache_share": "cache read / prompt total over attempts where both are available",
            "unique_context": False,
            "billing_estimate": False,
            "missing_values": "left null; not replaced with zero",
        },
        "milestone_policy": "only durable checkpoint/journal events and final attempt states",
    }
    if output is not None:
        output_path = Path(output)
    elif data.managed:
        output_path = data.root / "analysis"
    else:
        stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
        output_path = (
            Path(__file__).resolve().parent
            / "runs"
            / f"analysis-{(data.root.name or 'external')}-{stamp}"
        )
    output_path = output_path.expanduser().resolve()
    output_path.mkdir(parents=True, exist_ok=True, mode=0o700)
    from .checkpoint import atomic_write_json

    atomic_write_json(output_path / "summary.json", summary)
    _atomic_write_text(output_path / "report.md", format_report(summary))
    _write_attempts_csv(output_path / "attempts.csv", rows)
    _write_tools_csv(output_path / "tools.csv", rows)
    return {
        "summary": summary,
        "output": str(output_path),
        "report": format_report(summary),
    }


def _write_attempts_csv(path: Path, rows: list[dict[str, Any]]) -> None:
    fields = [
        "task",
        "harness",
        "attempt",
        "batch",
        "outcome",
        "state_status",
        "reward",
        "passed",
        "graded",
        "rate_limited",
        "rate_limit_events",
        "seconds",
        "input_uncached",
        "cache_read",
        "cache_write",
        "prompt_total",
        "output",
        "total_tokens",
        "reasoning",
        "thinking_chars",
        "thinking_events",
        "requests",
        "failed_tool_calls",
        "no_match",
        "sigpipe",
        "range_denied",
        "real_failure",
        "timeout",
        "product_files_changed",
        "test_files_changed",
        "metrics_source",
        "metrics_complete",
        "spore_raw_cross_check",
        "exception_type",
        "evidence",
    ]
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with path.open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            metrics = row.get("metrics") or {}
            metrics_complete = metrics.get("complete") if metrics else None
            writer.writerow(
                {
                    **{key: row.get(key) for key in fields},
                    **{
                        key: metrics.get(key) if metrics_complete is True else None
                        for key in (
                            "input_uncached",
                            "cache_read",
                            "cache_write",
                            "prompt_total",
                            "output",
                            "total_tokens",
                            "reasoning",
                        )
                    },
                    "metrics_complete": metrics_complete,
                    "thinking_chars": metrics.get("thinking_chars"),
                    "thinking_events": metrics.get("thinking_events"),
                    "requests": metrics.get("requests"),
                    "failed_tool_calls": metrics.get("failed_tool_calls"),
                    "no_match": (metrics.get("tool_failure_classes") or {}).get(
                        "no_match"
                    ),
                    "sigpipe": (metrics.get("tool_failure_classes") or {}).get(
                        "sigpipe"
                    ),
                    "range_denied": (metrics.get("tool_failure_classes") or {}).get(
                        "range_denied"
                    ),
                    "real_failure": (metrics.get("tool_failure_classes") or {}).get(
                        "real_failure"
                    ),
                    "timeout": (metrics.get("tool_failure_classes") or {}).get(
                        "timeout"
                    ),
                    "product_files_changed": ";".join(
                        row.get("product_files_changed") or []
                    ),
                    "test_files_changed": ";".join(row.get("test_files_changed") or []),
                    "spore_raw_cross_check": metrics.get("spore_raw_cross_check"),
                }
            )


def _write_tools_csv(path: Path, rows: list[dict[str, Any]]) -> None:
    fields = [
        "harness",
        "task",
        "attempt",
        "tool",
        "fired",
        "succeeded",
        "failed",
        "unfinished",
        "success_rate",
        "tools_source",
    ]
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with path.open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            tools = (row.get("metrics") or {}).get("tools")
            if not isinstance(tools, dict):
                continue
            for name, entry in tools.items():
                writer.writerow(
                    {
                        "harness": row["harness"],
                        "task": row["task"],
                        "attempt": row["attempt"],
                        "tool": name,
                        **{key: entry.get(key) for key in TOOL_COUNTERS},
                        "success_rate": entry.get("success_rate"),
                        "tools_source": (row.get("metrics") or {}).get("tools_source"),
                    }
                )
