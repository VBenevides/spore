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
