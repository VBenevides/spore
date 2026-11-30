"""Orchestrate the external parallel runner with durable batching and checkpoints."""

from __future__ import annotations

import os
import signal
import subprocess
import time
from collections.abc import Callable
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from benchmarks.pig_spore.checkpoint import (
    CheckpointError,
    MilestoneLog,
    atomic_write_json,
    now_iso,
    read_json,
    read_json_optional,
    run_lock,
)
from benchmarks.pig_spore.config import (
    Batch,
    BenchmarkConfig,
    ConfigError,
    config_digest,
    validate_run_id,
)
from benchmarks.pig_spore.external import (
    CheckReport,
    ExternalError,
    build_command,
    ensure_output_is_external,
    read_external_config,
    sha256_file,
    stage_external_config,
)

FINAL_STATES = frozenset({"graded", "failed"})
STOP_PHASES = frozenset({"rate_limited", "blocked", "failed", "interrupted"})
MILESTONES_FILE = "milestones.jsonl"
RUN_LOCK_FILE = ".runner.lock"
BatchEmitter = Callable[[str], None]


class ResumeBlocked(RuntimeError):
    """A checkpoint cannot be resumed without a deliberate operator decision."""


@dataclass
class ExecutionResult:
    exit_status: int | None
    timed_out: bool = False
    error: str | None = None


class SubprocessExecutor:
    """Run one external-lane command while calling a progress hook."""

    def run(
        self,
        command: list[str],
        *,
        cwd: Path,
        env: dict[str, str],
        stdout_path: Path,
        stderr_path: Path,
        on_poll: Callable[[], None],
        poll_seconds: float,
        timeout_seconds: float | None = None,
    ) -> ExecutionResult:
        stdout_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        with stdout_path.open("ab") as stdout, stderr_path.open("ab") as stderr:
            header = (f"\n===== external run at {now_iso()} ===== cwd={cwd}\n").encode()
            stdout.write(header)
            stderr.write(header)
            stdout.flush()
            stderr.flush()
            try:
                process = subprocess.Popen(
                    command,
                    cwd=str(cwd),
                    env=env,
                    stdin=subprocess.DEVNULL,
                    stdout=stdout,
                    stderr=stderr,
                    start_new_session=True,
                )
            except OSError as error:
                return ExecutionResult(
                    None, error=f"failed to start external runner: {error}"
                )

            started = time.monotonic()
            try:
                while True:
                    try:
                        exit_status = process.wait(timeout=poll_seconds)
                        break
                    except subprocess.TimeoutExpired:
                        if (
                            timeout_seconds is not None
                            and time.monotonic() - started > timeout_seconds
                        ):
                            _terminate(process)
                            return ExecutionResult(
                                124, timed_out=True, error="batch timed out"
                            )
                        on_poll()
                on_poll()
                return ExecutionResult(exit_status)
            except KeyboardInterrupt:
                _terminate(process)
                raise
            except BaseException:
                _terminate(process)
                raise


def _terminate(process: subprocess.Popen[Any]) -> None:
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=20)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        pass


def _expected_identities(
    tasks: tuple[str, ...] | list[str],
    harnesses: tuple[str, ...] | list[str],
    attempts: int,
) -> set[tuple[str, str, int]]:
    return {
        (task, harness, attempt)
        for task in tasks
        for harness in harnesses
        for attempt in range(1, attempts + 1)
    }


def _scan_state_records(
    records: dict[str, Any], expected: set[tuple[str, str, int]]
) -> tuple[set[tuple[str, str, int]], dict[str, str], list[dict[str, Any]], list[str]]:
    observed: set[tuple[str, str, int]] = set()
    statuses: dict[str, str] = {}
    rate_limits: list[dict[str, Any]] = []
    unexpected: list[str] = []
    for key, record in records.items():
        if not isinstance(record, dict):
            unexpected.append(str(key))
            continue
        identity = (
            record.get("task"),
            record.get("harness"),
            record.get("attempt"),
        )
        if identity not in expected or identity in observed:
            unexpected.append(str(key))
            continue
        observed.add(identity)
        statuses[str(identity)] = str(record.get("status", "unknown"))
        events = record.get("rate_limit_events") or []
        if events:
            rate_limits.append(
                {
                    "task": identity[0],
                    "harness": identity[1],
                    "attempt": identity[2],
                    "events": len(events),
                    "result": record.get("result"),
                }
            )
    return observed, statuses, rate_limits, unexpected


def _status_counts(statuses: dict[str, str]) -> dict[str, int]:
    counts = {"graded": 0, "failed": 0, "running": 0, "other": 0}
    for status in statuses.values():
        if status in ("graded", "failed", "running"):
            counts[status] += 1
        else:
            counts["other"] += 1
    return counts


def summarize_external_state(
    state: dict[str, Any] | None,
    *,
    tasks: tuple[str, ...] | list[str],
    harnesses: tuple[str, ...] | list[str],
    attempts: int,
) -> dict[str, Any]:
    expected = _expected_identities(tasks, harnesses, attempts)
    records = state.get("attempts", {}) if isinstance(state, dict) else {}
    if not isinstance(records, dict):
        records = {}
    observed, statuses, rate_limits, unexpected = _scan_state_records(records, expected)
    counts = _status_counts(statuses)
    all_final = observed == expected and all(
        status in FINAL_STATES for status in statuses.values()
    )
    all_graded = observed == expected and all(
        status == "graded" for status in statuses.values()
    )
    return {
        "expected": len(expected),
        "observed": len(observed),
        "pending": len(expected - observed),
        "graded": counts["graded"],
        "failed": counts["failed"],
        "running": counts["running"],
        "other": counts["other"],
        "all_final": all_final,
        "all_graded": all_graded,
        "rate_limit_attempts": rate_limits,
        "unexpected": unexpected,
        "statuses": statuses,
    }


def _batch_directory(run_dir: Path, batch: Batch) -> Path:
    return run_dir / "batches" / batch.name


def _batch_external(run_dir: Path, batch: Batch) -> Path:
    return _batch_directory(run_dir, batch) / "external"


def _batch_config_path(run_dir: Path, batch: Batch) -> Path:
    return _batch_directory(run_dir, batch) / "inputs" / "external-config.json"


def _batch_state_path(run_dir: Path, batch: Batch) -> Path:
    return _batch_external(run_dir, batch) / "state.json"


def _initial_progress() -> dict[str, int]:
    return {
        "expected": 0,
        "observed": 0,
        "graded": 0,
        "failed": 0,
        "running": 0,
        "pending": 0,
        "rate_limit_attempts": 0,
    }


def initial_checkpoint(
    config: BenchmarkConfig,
    *,
    run_id: str,
    digest: str,
    report: CheckReport,
    auth_file: Path,
) -> dict[str, Any]:
    external_source = report.facts.get("external_source") or {}
    if not external_source.get("fingerprint"):
        raise CheckReportMissing(
            "preflight did not record an external source fingerprint"
        )
    batches: dict[str, Any] = {}
    for batch in config.batches():
        expected = len(batch.tasks) * len(config.harnesses) * config.attempts
        batches[batch.name] = {
            "index": batch.index,
            "tasks": list(batch.tasks),
            "directory": f"batches/{batch.name}",
            "external": f"batches/{batch.name}/external",
            "config": f"batches/{batch.name}/inputs/external-config.json",
            "phase": "pending",
            "started_at": None,
            "finished_at": None,
            "exit_status": None,
            "error": None,
            "expected_attempts": expected,
            "progress": {
                **_initial_progress(),
                "expected": expected,
                "pending": expected,
            },
        }
    return {
        "schema_version": 1,
        "run_id": run_id,
        "created_at": now_iso(),
        "updated_at": now_iso(),
        "status": "running",
        "config_digest": digest,
        "external_fingerprint": external_source["fingerprint"],
        "external_commit": (report.facts.get("external_git") or {}).get("commit"),
        "dataset_revision": config.dataset_revision,
        "auth_file_sha256": _auth_path_digest(auth_file),
        "milestones": MILESTONES_FILE,
        "batches": batches,
        "progress": _overall_progress(batches),
    }


class CheckReportMissing(RuntimeError):
    pass


def _auth_path_digest(path: Path) -> str:
    import hashlib

    return hashlib.sha256(str(path.expanduser().resolve()).encode()).hexdigest()


def _overall_progress(batches: dict[str, Any]) -> dict[str, int]:
    progress = _initial_progress()
    for batch in batches.values():
        item = batch.get("progress") or {}
        for key in progress:
            progress[key] += int(item.get(key, 0) or 0)
    progress["batches"] = len(batches)
    progress["batches_complete"] = sum(
        batch.get("phase") == "complete" for batch in batches.values()
    )
    progress["batches_rate_limited"] = sum(
        batch.get("phase") == "rate_limited" for batch in batches.values()
    )
    return progress


def _write_manifest(
    path: Path,
    config: BenchmarkConfig,
    *,
    run_id: str,
    digest: str,
    report: CheckReport,
) -> None:
    external_source = report.facts.get("external_source") or {}
    manifest = {
        "schema_version": 1,
        "run_id": run_id,
        "created_at": now_iso(),
        "config_path": str(config.path),
        "config_digest": digest,
        "external": {
            "repo": str(config.external_repo),
            "config": str(config.external_config),
            "config_sha256": sha256_file(config.external_config),
            "source_fingerprint": external_source.get("fingerprint"),
            "source_files": external_source.get("files"),
            "assets": external_source.get("assets"),
            "git": report.facts.get("external_git"),
        },
        "dataset": report.facts.get("dataset"),
        "binaries": report.facts.get("binaries"),
        "tools": report.facts.get("tools"),
        "host": report.facts.get("host"),
        "auth": report.facts.get("auth"),
        "warnings": report.warnings,
    }
    atomic_write_json(path, manifest)


def _save_checkpoint(run_dir: Path, checkpoint: dict[str, Any]) -> None:
    checkpoint["updated_at"] = now_iso()
    checkpoint["progress"] = _overall_progress(checkpoint["batches"])
    atomic_write_json(run_dir / "checkpoint.json", checkpoint)


def _save_batch_progress(
    checkpoint: dict[str, Any],
    batch: Batch,
    state: dict[str, Any] | None,
    config: BenchmarkConfig,
) -> dict[str, Any]:
    summary = summarize_external_state(
        state,
        tasks=batch.tasks,
        harnesses=config.harnesses,
        attempts=config.attempts,
    )
    record = checkpoint["batches"][batch.name]
    record["progress"] = {
        "expected": summary["expected"],
        "observed": summary["observed"],
        "graded": summary["graded"],
        "failed": summary["failed"],
        "running": summary["running"],
        "pending": summary["pending"],
        "rate_limit_attempts": len(summary["rate_limit_attempts"]),
    }
    if summary["unexpected"]:
        record["unexpected_records"] = summary["unexpected"]
    return summary


def _emit_attempt_milestones(
    milestones: MilestoneLog,
    batch: Batch,
    identity: tuple[Any, Any, Any],
    record: dict[str, Any],
) -> None:
    status = record.get("status")
    if status in FINAL_STATES:
        event = "attempt_graded" if status == "graded" else "attempt_ungraded"
        exception = record.get("exception")
        milestones.emit(
            event,
            batch=batch.name,
            task=identity[0],
            harness=identity[1],
            attempt=identity[2],
            state_status=status,
            reward=record.get("reward"),
            exception_type=(
                exception.get("exception_type") if isinstance(exception, dict) else None
            ),
            evidence=record.get("result"),
        )
    events = record.get("rate_limit_events") or []
    if events:
        milestones.emit(
            "rate_limit_detected",
            batch=batch.name,
            task=identity[0],
            harness=identity[1],
            attempt=identity[2],
            events=len(events),
            evidence=str(Path("batches") / batch.name / "external" / "state.json"),
        )


def _emit_state_milestones(
    milestones: MilestoneLog,
    state: dict[str, Any] | None,
    batch: Batch,
    config: BenchmarkConfig,
) -> None:
    if not isinstance(state, dict):
        return
    records = state.get("attempts", {})
    if not isinstance(records, dict):
        return
    expected = _expected_identities(batch.tasks, config.harnesses, config.attempts)
    for record in records.values():
        if not isinstance(record, dict):
            continue
        identity = (record.get("task"), record.get("harness"), record.get("attempt"))
        if identity not in expected:
            continue
        _emit_attempt_milestones(milestones, batch, identity, record)


def _validate_resume(
    config: BenchmarkConfig,
    checkpoint: dict[str, Any],
    *,
    digest: str,
    report: CheckReport,
    auth_file: Path,
) -> None:
    if checkpoint.get("schema_version") != 1:
        raise CheckpointError("unsupported checkpoint schema")
    if checkpoint.get("config_digest") != digest:
        raise ResumeBlocked(
            "the benchmark config changed since this run started; use a new run directory"
        )
    current = (report.facts.get("external_source") or {}).get("fingerprint")
    if current != checkpoint.get("external_fingerprint"):
        raise ResumeBlocked(
            "the external benchmark source changed since this run started; "
            "use a new run directory or restore the recorded source fingerprint"
        )
    if checkpoint.get("dataset_revision") != config.dataset_revision:
        raise ResumeBlocked("dataset revision changed since this run started")
    if checkpoint.get("auth_file_sha256") != _auth_path_digest(auth_file):
        raise ResumeBlocked(
            "auth file path changed since this run started; rerun with the original path"
        )


def _classify_batch(
    summary: dict[str, Any],
    *,
    exit_status: int | None,
    timed_out: bool,
    state_available: bool,
) -> str:
    if timed_out:
        return "failed"
    if not state_available:
        return "blocked"
    if summary["unexpected"]:
        return "blocked"
    if summary["rate_limit_attempts"]:
        return "rate_limited"
    if summary["all_graded"]:
        return "complete"
    if summary["all_final"]:
        return "exhausted"
    if exit_status == 0:
        return "blocked"
    return "failed"


def execute_batch(
    config: BenchmarkConfig,
    run_dir: Path,
    checkpoint: dict[str, Any],
    batch: Batch,
    *,
    auth_file: Path,
    executor: SubprocessExecutor,
    milestones: MilestoneLog,
    resume_external: bool,
    echo: BatchEmitter = print,
) -> str:
    record = checkpoint["batches"][batch.name]
    batch_dir = _batch_directory(run_dir, batch)
    external_dir = _batch_external(run_dir, batch)
    config_path = _batch_config_path(run_dir, batch)
    inputs_dir = batch_dir / "inputs"
    logs_dir = batch_dir / "logs"
    external_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    inputs_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    logs_dir.mkdir(parents=True, exist_ok=True, mode=0o700)

    if not config_path.is_file():
        if resume_external:
            raise ResumeBlocked(
                f"batch {batch.name} has external state but no staged config"
            )
        base = read_external_config(config.external_config)
        staged = stage_external_config(
            base,
            config,
            batch,
            experiment=f"{config.experiment}/{checkpoint['run_id']}/{batch.name}",
        )
        atomic_write_json(config_path, staged)
        atomic_write_json(
            inputs_dir / "batch.json",
            {
                "batch": batch.name,
                "tasks": list(batch.tasks),
                "expected_attempts": len(batch.tasks)
                * len(config.harnesses)
                * config.attempts,
            },
        )

    record["phase"] = "running"
    if record.get("started_at") is None:
        record["started_at"] = now_iso()
    record["finished_at"] = None
    record["error"] = None
    _save_checkpoint(run_dir, checkpoint)
    milestones.emit(
        "batch_started",
        batch=batch.name,
        tasks=list(batch.tasks),
        expected=record.get("expected_attempts"),
    )

    state_path = _batch_state_path(run_dir, batch)
    state_exists = state_path.is_file()
    last_progress: dict[str, int] | None = None

    def on_poll() -> None:
        nonlocal last_progress
        state = read_json_optional(state_path)
        summary = _save_batch_progress(checkpoint, batch, state, config)
        _emit_state_milestones(milestones, state, batch, config)
        checkpoint["status"] = "running"
        _save_checkpoint(run_dir, checkpoint)
        current = {
            "observed": summary["observed"],
            "graded": summary["graded"],
            "failed": summary["failed"],
            "running": summary["running"],
            "pending": summary["pending"],
        }
        if current != last_progress and summary["observed"]:
            echo(
                f"  {batch.name}: {summary['graded']} graded, "
                f"{summary['failed']} ungraded, {summary['running']} running, "
                f"{summary['pending']} pending"
            )
        last_progress = current

    if state_exists:
        milestones.emit("batch_resumed", batch=batch.name, tasks=list(batch.tasks))
    command = build_command(
        config,
        staged_config=config_path,
        output=external_dir,
        auth_file=auth_file,
        workers_per_harness=config.workers_per_harness,
        resume=state_exists,
    )
    environment = os.environ.copy()
    current_path = environment.get("PYTHONPATH")
    environment["PYTHONPATH"] = (
        str(config.external_repo)
        if not current_path
        else str(config.external_repo) + os.pathsep + current_path
    )
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    environment["PYTHONUNBUFFERED"] = "1"

    echo(
        f"Batch {batch.name}: {len(batch.tasks)} task(s), "
        f"{record['expected_attempts']} expected attempt(s)"
    )
    result = executor.run(
        command,
        cwd=config.external_repo,
        env=environment,
        stdout_path=logs_dir / "stdout.log",
        stderr_path=logs_dir / "stderr.log",
        on_poll=on_poll,
        poll_seconds=config.poll_seconds,
        timeout_seconds=config.batch_timeout_seconds,
    )
    state = read_json_optional(state_path)
    summary = _save_batch_progress(checkpoint, batch, state, config)
    _emit_state_milestones(milestones, state, batch, config)
    phase = _classify_batch(
        summary,
        exit_status=result.exit_status,
        timed_out=result.timed_out,
        state_available=isinstance(state, dict),
    )
    record["phase"] = phase
    record["finished_at"] = now_iso()
    record["exit_status"] = result.exit_status
    if result.error:
        record["error"] = result.error
    elif result.exit_status not in (0, None):
        record["error"] = (
            f"external runner exited {result.exit_status}; see logs/stderr.log"
        )
    if summary["unexpected"]:
        record["unexpected_records"] = summary["unexpected"]
    _save_checkpoint(run_dir, checkpoint)
    milestones.emit(
        "batch_finished",
        batch=batch.name,
        phase=phase,
        exit_status=result.exit_status,
        graded=summary["graded"],
        ungraded=summary["failed"],
        error=record.get("error"),
    )
    echo(
        f"Batch {batch.name} finished: {phase} "
        f"({summary['graded']} graded, {summary['failed']} ungraded)"
    )
    return phase


def _final_status(checkpoint: dict[str, Any]) -> str:
    phases = [batch.get("phase") for batch in checkpoint["batches"].values()]
    if phases and all(phase == "complete" for phase in phases):
        return "complete"
    if "rate_limited" in phases:
        return "rate_limited"
    if "blocked" in phases:
        return "blocked"
    if "failed" in phases:
        return "failed"
    if "interrupted" in phases:
        return "interrupted"
    if any(phase in ("pending", "running") for phase in phases):
        return "incomplete"
    if phases and all(phase in ("complete", "exhausted") for phase in phases):
        return "ungraded"
    return "incomplete"


def _skip_finished_batch(batch: Batch, phase: Any, echo: BatchEmitter) -> bool:
    if phase in ("complete", "exhausted"):
        echo(f"Batch {batch.name}: already {phase}; skipping")
        return True
    return False


def _raise_stopped_batch(
    batch: Batch,
    phase: Any,
    record: dict[str, Any],
    checkpoint: dict[str, Any],
    run_dir: Path,
    *,
    resume: bool,
    retry_rate_limited: bool,
    state_exists: bool,
) -> None:
    if phase == "rate_limited" and not retry_rate_limited:
        checkpoint["status"] = "rate_limited"
        _save_checkpoint(run_dir, checkpoint)
        raise ResumeBlocked(
            f"batch {batch.name} hit a provider rate limit; review the trace and "
            "rerun with --retry-rate-limited only after the account is safe"
        )
    if phase == "blocked":
        checkpoint["status"] = "blocked"
        _save_checkpoint(run_dir, checkpoint)
        raise ResumeBlocked(
            f"batch {batch.name} is blocked; inspect its logs and external state"
        )
    if resume and not state_exists and phase not in ("pending",):
        record["phase"] = "blocked"
        record["error"] = "checkpoint has no external state to resume"
        checkpoint["status"] = "blocked"
        _save_checkpoint(run_dir, checkpoint)
        raise ResumeBlocked(record["error"])


def _mark_batch_interrupted(
    checkpoint: dict[str, Any],
    batch: Batch,
    run_dir: Path,
    milestones: MilestoneLog,
) -> None:
    record = checkpoint["batches"][batch.name]
    record["phase"] = "interrupted"
    record["finished_at"] = now_iso()
    checkpoint["status"] = "interrupted"
    _save_checkpoint(run_dir, checkpoint)
    milestones.emit("interrupted", batch=batch.name, evidence="runner received SIGINT")


def _batch_must_stop(phase: Any, config: BenchmarkConfig) -> bool:
    return phase in ("blocked", "failed", "interrupted") or (
        phase == "rate_limited" and config.stop_on_rate_limit
    )


def _run_batches(
    config: BenchmarkConfig,
    run_dir: Path,
    checkpoint: dict[str, Any],
    *,
    auth_file: Path,
    executor: SubprocessExecutor,
    milestones: MilestoneLog,
    resume: bool,
    retry_rate_limited: bool,
    echo: BatchEmitter,
) -> None:
    for batch in config.batches():
        record = checkpoint["batches"][batch.name]
        phase = record.get("phase")
        if _skip_finished_batch(batch, phase, echo):
            continue
        state_exists = _batch_state_path(run_dir, batch).is_file()
        _raise_stopped_batch(
            batch,
            phase,
            record,
            checkpoint,
            run_dir,
            resume=resume,
            retry_rate_limited=retry_rate_limited,
            state_exists=state_exists,
        )
        try:
            phase = execute_batch(
                config,
                run_dir,
                checkpoint,
                batch,
                auth_file=auth_file,
                executor=executor,
                milestones=milestones,
                resume_external=resume and state_exists,
                echo=echo,
            )
        except KeyboardInterrupt:
            _mark_batch_interrupted(checkpoint, batch, run_dir, milestones)
            raise
        if _batch_must_stop(phase, config):
            checkpoint["status"] = _final_status(checkpoint)
            _save_checkpoint(run_dir, checkpoint)
            echo(
                f"Stopping after batch {batch.name} ({phase}). "
                "Inspect the checkpoint and logs before resuming."
            )
            return
    checkpoint["status"] = _final_status(checkpoint)
    _save_checkpoint(run_dir, checkpoint)


def allocate_run_dir(config: BenchmarkConfig, run_id: str | None = None) -> Path:
    if run_id is not None:
        run_id = validate_run_id(run_id)
        run_dir = config.output_root / run_id
        if run_dir.exists():
            raise ConfigError(f"run directory already exists: {run_dir}")
        return run_dir
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    base = f"{stamp}-{config.experiment}"
    for suffix in range(1, 1000):
        name = base if suffix == 1 else f"{base}-{suffix}"
        candidate = config.output_root / name
        if not candidate.exists():
            return candidate
    raise ConfigError("could not allocate a unique run directory")


def _prepare_run_directory(
    config: BenchmarkConfig,
    run_dir: Path,
    *,
    run_id: str,
    digest: str,
    report: CheckReport,
    auth_file: Path,
) -> dict[str, Any]:
    ensure_output_is_external(config, run_dir)
    if run_dir.exists():
        entries = [entry for entry in run_dir.iterdir() if entry.name != RUN_LOCK_FILE]
        if entries:
            raise ConfigError(f"run directory is not empty: {run_dir}")
    else:
        run_dir.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        run_dir.mkdir(mode=0o700)
    inputs = run_dir / "inputs"
    inputs.mkdir(mode=0o700, exist_ok=True)
    atomic_write_json(inputs / "config.json", config.raw)
    _write_manifest(
        inputs / "manifest.json",
        config,
        run_id=run_id,
        digest=digest,
        report=report,
    )
    checkpoint = initial_checkpoint(
        config,
        run_id=run_id,
        digest=digest,
        report=report,
        auth_file=auth_file,
    )
    _save_checkpoint(run_dir, checkpoint)
    return checkpoint


def start_run(
    config: BenchmarkConfig,
    *,
    report: CheckReport,
    auth_file: Path,
    run_dir: Path | None = None,
    run_id: str | None = None,
    executor: SubprocessExecutor | None = None,
    echo: BatchEmitter = print,
) -> tuple[Path, dict[str, Any]]:
    if not report.ready:
        raise ExternalError("preflight is not ready; run check first")
    if auth_file is None:
        raise ConfigError("an auth file is required for a live run")
    if run_dir is None:
        run_dir = allocate_run_dir(config, run_id)
    else:
        run_dir = run_dir.expanduser().resolve()
        if run_id is not None and validate_run_id(run_id) != run_dir.name:
            raise ConfigError("--run-id must match the run directory name")
    run_id = run_id or run_dir.name
    validate_run_id(run_id)
    ensure_output_is_external(config, run_dir)
    if run_dir.exists():
        entries = [entry for entry in run_dir.iterdir() if entry.name != RUN_LOCK_FILE]
        if entries:
            raise ConfigError(f"run directory is not empty: {run_dir}")
    else:
        run_dir.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        run_dir.mkdir(mode=0o700)
    digest = config_digest(config)
    executor = executor or SubprocessExecutor()
    with run_lock(run_dir / RUN_LOCK_FILE):
        checkpoint = _prepare_run_directory(
            config,
            run_dir,
            run_id=run_id,
            digest=digest,
            report=report,
            auth_file=auth_file,
        )
        milestones = MilestoneLog(run_dir / MILESTONES_FILE)
        milestones.emit(
            "run_started",
            run_id=run_id,
            experiment=config.experiment,
            expected=config.expected_attempts,
            batches=len(config.batches()),
        )
        _run_batches(
            config,
            run_dir,
            checkpoint,
            auth_file=auth_file,
            executor=executor,
            milestones=milestones,
            resume=False,
            retry_rate_limited=False,
            echo=echo,
        )
        echo(
            f"Run {run_id}: {checkpoint['status']} "
            f"({checkpoint['progress']['graded']}/{checkpoint['progress']['expected']} graded)"
        )
        return run_dir, checkpoint


def resume_run(
    config: BenchmarkConfig,
    *,
    report: CheckReport,
    auth_file: Path,
    run_dir: Path,
    retry_rate_limited: bool = False,
    executor: SubprocessExecutor | None = None,
    echo: BatchEmitter = print,
) -> dict[str, Any]:
    run_dir = run_dir.expanduser().resolve()
    ensure_output_is_external(config, run_dir)
    checkpoint_path = run_dir / "checkpoint.json"
    if not checkpoint_path.is_file():
        raise CheckpointError(f"no checkpoint found: {checkpoint_path}")
    checkpoint = read_json(checkpoint_path)
    if not isinstance(checkpoint, dict):
        raise CheckpointError("checkpoint must be an object")
    digest = config_digest(config)
    _validate_resume(
        config,
        checkpoint,
        digest=digest,
        report=report,
        auth_file=auth_file,
    )
    if checkpoint.get("status") == "complete":
        echo(f"Run {checkpoint['run_id']} is already complete")
        return checkpoint
    executor = executor or SubprocessExecutor()
    with run_lock(run_dir / RUN_LOCK_FILE):
        checkpoint = read_json(checkpoint_path)
        _validate_resume(
            config,
            checkpoint,
            digest=digest,
            report=report,
            auth_file=auth_file,
        )
        milestones = MilestoneLog(run_dir / MILESTONES_FILE)
        milestones.emit(
            "run_resumed",
            run_id=checkpoint.get("run_id"),
            expected=config.expected_attempts,
        )
        _run_batches(
            config,
            run_dir,
            checkpoint,
            auth_file=auth_file,
            executor=executor,
            milestones=milestones,
            resume=True,
            retry_rate_limited=retry_rate_limited,
            echo=echo,
        )
        echo(
            f"Run {checkpoint['run_id']}: {checkpoint['status']} "
            f"({checkpoint['progress']['graded']}/{checkpoint['progress']['expected']} graded)"
        )
        return checkpoint


def plan_summary(
    config: BenchmarkConfig,
    *,
    report: CheckReport | None = None,
    run_dir: Path | None = None,
) -> dict[str, Any]:
    batches = [
        {
            "name": batch.name,
            "tasks": list(batch.tasks),
            "expected_attempts": len(batch.tasks)
            * len(config.harnesses)
            * config.attempts,
        }
        for batch in config.batches()
    ]
    summary = {
        "experiment": config.experiment,
        "provider": config.provider,
        "model": config.model,
        "reasoning": config.reasoning,
        "harnesses": list(config.harnesses),
        "tasks": list(config.tasks),
        "attempts": config.attempts,
        "expected_attempts": config.expected_attempts,
        "batching": config.batching,
        "external_repo": str(config.external_repo),
        "external_config": str(config.external_config),
        "dataset": {
            "path": str(config.dataset_path),
            "revision": config.dataset_revision,
        },
        "output_root": str(config.output_root),
        "run_dir": str(run_dir) if run_dir else None,
        "batches": batches,
        "paid_run_started": False,
    }
    if report is not None:
        summary["ready"] = report.ready
        summary["errors"] = list(report.errors)
        summary["warnings"] = list(report.warnings)
    return summary
