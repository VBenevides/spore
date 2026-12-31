"""Offline checks for the coding benchmark harness. They never start an agent run."""

import importlib.util
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "coding_benchmark_harness", ROOT / "scripts" / "coding_benchmark.py"
)
assert SPEC is not None
assert SPEC.loader is not None
benchmark = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(benchmark)


def test_a_report_is_written_atomically(tmp_path):
    output = tmp_path / "report.json"
    benchmark.save(output, {"schema": 1, "results": {}})
    assert json.loads(output.read_text(encoding="utf-8"))["schema"] == 1
    assert not list(tmp_path.glob("*.tmp"))


def test_the_fingerprint_covers_revision_and_sources(tmp_path, monkeypatch):
    subprocess.run(["git", "init", "-q"], cwd=tmp_path, check=True)
    (tmp_path / "file.txt").write_text("data", encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=tmp_path, check=True)
    subprocess.run(
        [
            "git",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.test",
            "commit",
            "-qm",
            "i",
        ],
        cwd=tmp_path,
        check=True,
    )
    monkeypatch.setattr(benchmark, "ROOT", tmp_path)
    revision, digest = benchmark.fingerprint()
    assert len(revision) == 40
    assert len(digest) == 64
    (tmp_path / "file.txt").write_text("changed prompt", encoding="utf-8")
    _, changed = benchmark.fingerprint()
    assert changed != digest
    (tmp_path / "schema.json").write_text("{}", encoding="utf-8")
    assert benchmark.fingerprint()[1] != changed


def test_an_unsafe_output_path_is_refused(monkeypatch):
    monkeypatch.setattr(
        sys,
        "argv",
        ["benchmark", "--output", "/tmp/loose-report.json", "--deadline", "5"],
    )
    try:
        benchmark.main()
    except SystemExit:
        return
    raise AssertionError("an unsafe output path must be refused")


def test_an_out_of_range_deadline_is_refused(monkeypatch):
    monkeypatch.setattr(
        sys,
        "argv",
        ["benchmark", "--output", ".agent-work/report.json", "--deadline", "0"],
    )
    try:
        benchmark.main()
    except SystemExit:
        return
    raise AssertionError("a deadline outside 1 through 600 must be refused")


def test_a_task_that_runs_no_test_is_not_completed():
    output = b"testing: warning: no tests to run\nPASS\nok  pkg 0.01s\n"
    assert benchmark.score(0, output) == "failed"
    assert benchmark.score(0, b"--- PASS: TestX (0.00s)\nok\n") == "completed"
    assert benchmark.score(1, b"--- PASS: TestX (0.00s)\n") == "failed"


def test_interruption_never_becomes_completion():
    for code in (0, 1, -9, -15, 124, 130, 137):
        assert (
            benchmark.score(code, b"--- PASS: TestX\n", interrupted=True)
            == "interrupted"
        )


def test_timeout_keeps_one_attempt_and_unknown_costs(monkeypatch):
    calls = []

    class Process:
        pid = 424242

        def __init__(self, *args, **kwargs):
            calls.append("start")
            kwargs["stdout"].write(b"partial synthetic-secret-value\n")

        def wait(self, timeout=None):
            if timeout is not None:
                raise subprocess.TimeoutExpired("fixture", timeout)
            return -9

    monkeypatch.setattr(subprocess, "Popen", Process)
    monkeypatch.setattr(
        benchmark.os, "killpg", lambda pid, sig: calls.append((pid, sig))
    )
    result = benchmark.run_task("edit", 1)
    assert result["status"] == "interrupted"
    assert result["tokens"] is None and result["cost_usd"] is None
    assert result["captured_bytes"] == len(b"partial synthetic-secret-value\n")
    assert "synthetic-secret-value" not in json.dumps(result)
    assert len(result["output_sha256"]) == 64
    assert calls == ["start", (424242, benchmark.signal.SIGKILL)]


def test_changed_identity_cannot_resume_a_report(tmp_path):
    output = tmp_path / "report.json"
    benchmark.save(output, {"identity": "old"})
    parser = benchmark.argparse.ArgumentParser()
    try:
        benchmark._initial_report(output, "new", "revision", "source", {}, parser)
    except SystemExit:
        return
    raise AssertionError("changed identity resumed an old report")


def test_reports_are_private_and_do_not_store_raw_output(tmp_path):
    output = tmp_path / "report.json"
    benchmark.save(
        output, {"tokens": None, "cost_usd": None, "output_sha256": "synthetic-digest"}
    )
    assert output.stat().st_mode & 0o077 == 0
    assert "synthetic-secret-value" not in output.read_text()
    assert "stdout" not in json.loads(output.read_text())


def test_live_provider_options_are_refused(monkeypatch):
    monkeypatch.setattr(
        sys,
        "argv",
        ["benchmark", "--output", ".agent-work/fixture.json", "--provider", "live"],
    )
    try:
        benchmark._parse_arguments()
    except SystemExit:
        return
    raise AssertionError("offline runner accepted a live provider")
