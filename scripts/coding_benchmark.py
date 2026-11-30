#!/usr/bin/env python3
"""Offline coding-contract benchmark. Never connects to a model account."""

import argparse
import fcntl
import hashlib
import json
import os
import resource
import signal
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TASKS = {
    "search": (
        "spore-tools",
        "search",
        "search_finds_unicode_text_without_crossing_workspace_roots",
    ),
    "edit": (
        "spore-tools",
        "files",
        "read_write_and_exact_edit_use_the_execution_environment",
    ),
    "diagnostics": (
        "spore-harness",
        None,
        "diagnostics::tests::successful_edits_distinguish_new_and_existing_diagnostics",
    ),
    "recovery": (
        "spore-harness",
        "recovery",
        "explicit_inspection_and_reconciliation_never_replay_or_rewrite_original_records",
    ),
    "context_pressure": (
        "spore-harness",
        "context",
        "automatic_compaction_retains_the_complete_current_interaction",
    ),
}


def command(task):
    package, target, test = TASKS[task]
    args = ["cargo", "test", "-p", package, "--locked", "--offline"]
    args += ["--test", target] if target else ["--lib"]
    return args + [test, "--", "--exact"]


def score(returncode, output, interrupted=False):
    if interrupted:
        return "interrupted"
    if returncode != 0:
        return "failed"
    # A filtered or missing fixture is not a successful task.
    return (
        "completed" if b"test result: ok. 1 passed; 0 failed;" in output else "failed"
    )


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with tempfile.NamedTemporaryFile(dir=path.parent, mode="w", delete=False) as stream:
        temporary = Path(stream.name)
        json.dump(value, stream, indent=2, sort_keys=True)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
    if os.name == "posix":
        descriptor = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)


def fingerprint():
    revision = (
        subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT).decode().strip()
    )
    digest = hashlib.sha256(revision.encode())
    # Include maintained source and untracked source so edits invalidate resume.
    names = subprocess.check_output(
        ["git", "ls-files", "-co", "--exclude-standard", "-z"], cwd=ROOT
    )
    for name in sorted(set(names.split(b"\0")) - {b""}):
        path = ROOT / os.fsdecode(name)
        digest.update(name)
        if path.is_file() and not path.is_symlink():
            with path.open("rb") as stream:
                while chunk := stream.read(65536):
                    digest.update(chunk)
        else:
            digest.update(b"missing-or-symlink")
    return revision, digest.hexdigest()


def run_task(task, deadline):
    start = time.monotonic()
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    interrupted = False
    # Keep large subprocess output off the Python heap.
    with tempfile.TemporaryFile() as capture:
        process = subprocess.Popen(
            command(task),
            cwd=ROOT,
            stdout=capture,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        try:
            returncode = process.wait(timeout=deadline)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            interrupted = True
            os.killpg(process.pid, signal.SIGKILL)
            returncode = process.wait()
        capture.seek(0)
        output = capture.read(2_000_001)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    overflow = len(output) > 2_000_000
    return {
        "status": score(returncode, output, interrupted) if not overflow else "failed",
        "latency_seconds": round(time.monotonic() - start, 6),
        "exit_code": returncode,
        "output_overflow": overflow,
        "captured_bytes": len(output),
        "output_sha256": hashlib.sha256(output).hexdigest(),
        "tokens": None,
        "cost_usd": None,
        "child_cpu_seconds": round(
            after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime, 6
        ),
        "cumulative_child_maxrss_native_units": after.ru_maxrss,
        "resource_measurement": "child CPU delta; process-lifetime cumulative child max RSS in platform units",
        "command": command(task),
    }


def _parse_arguments() -> tuple[argparse.ArgumentParser, argparse.Namespace]:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--deadline", type=int, default=120)
    parser.add_argument("--task", choices=TASKS, action="append")
    args = parser.parse_args()
    if os.name != "posix" or not 1 <= args.deadline <= 600:
        parser.error(
            "offline benchmark requires POSIX and a deadline from 1 through 600 seconds"
        )
    output = args.output.resolve()
    # Reports are agent artifacts, never maintained source files.
    if not output.is_relative_to(ROOT / ".agent-work") or output.is_symlink():
        parser.error("output must be a nonsymlink report under .agent-work")
    args.output = output
    return parser, args


def _lock_report(output: Path, parser: argparse.ArgumentParser) -> int:
    output.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    lock = os.open(str(output) + ".lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        os.close(lock)
        parser.error("another benchmark owns this report")
    return lock


def _initial_report(
    output: Path,
    identity: str,
    revision: str,
    source: str,
    settings: dict[str, object],
    parser: argparse.ArgumentParser,
) -> dict:
    report = {
        "schema": 1,
        "identity": identity,
        "revision": revision,
        "source_sha256": source,
        "settings": settings,
        "results": {},
        "prior_attempts": [],
    }
    if not output.exists():
        return report
    previous = json.loads(output.read_text())
    if previous.get("identity") != identity:
        parser.error("source or settings changed; select a new report path")
    return previous


def _run_tasks(report: dict, tasks: list[str], deadline: int, output: Path) -> None:
    for task in tasks:
        if report["results"].get(task, {}).get("status") == "completed":
            continue
        if task in report["results"]:
            report.setdefault("prior_attempts", []).append(
                {"task": task, "result": report["results"][task]}
            )
        report["results"][task] = {
            "status": "interrupted",
            "reason": "started without a durable outcome",
        }
        save(output, report)
        report["results"][task] = run_task(task, deadline)
        save(output, report)


def main():
    parser, args = _parse_arguments()
    output = args.output
    lock = _lock_report(output, parser)
    # The lock stays open until the process exits.
    _ = lock
    revision, source = fingerprint()
    settings = {
        "mode": "offline_contract_fixture",
        "model": "scripted/local fixtures",
        "backend": "none",
        "network": "no live provider requests",
        "deadline_seconds": args.deadline,
    }
    identity = hashlib.sha256(
        json.dumps([source, settings, TASKS], sort_keys=True).encode()
    ).hexdigest()
    report = _initial_report(output, identity, revision, source, settings, parser)
    tasks = args.task or TASKS
    _run_tasks(report, tasks, args.deadline, output)
    print(
        json.dumps(
            {task: result["status"] for task, result in report["results"].items()},
            sort_keys=True,
        )
    )
    return (
        0
        if all(report["results"][task]["status"] == "completed" for task in tasks)
        else 1
    )


if __name__ == "__main__":
    raise SystemExit(main())
