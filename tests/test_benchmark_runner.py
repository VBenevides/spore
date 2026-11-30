"""Exit-code checks for the coding benchmark runner. They never start a real run."""

import importlib.util
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "benchmark_runner", ROOT / "benchmarks" / "run.py"
)
assert SPEC is not None
assert SPEC.loader is not None
runner = importlib.util.module_from_spec(SPEC)
# The dataclass decorations in the module need a registered entry.
sys.modules[SPEC.name] = runner
SPEC.loader.exec_module(runner)


def _argv(monkeypatch, *values: str) -> None:
    monkeypatch.setattr(sys, "argv", ["run.py", *values])


def test_a_run_with_no_available_harness_reports_failure(tmp_path, monkeypatch):
    output = tmp_path / "results.json"
    _argv(
        monkeypatch,
        "--harness",
        "ghost=/nonexistent/ghost-command",
        "--startup",
        "--json-out",
        str(output),
    )

    assert runner.main() == 1
    assert json.loads(output.read_text(encoding="utf-8"))["startup"] == []


def test_a_run_that_collects_a_sample_reports_success(tmp_path, monkeypatch):
    output = tmp_path / "results.json"
    monkeypatch.setattr(runner, "probe", lambda harness: None)
    monkeypatch.setattr(
        runner, "startup_benchmark", lambda harness, runs: {"median_ms": 1.0}
    )
    _argv(
        monkeypatch,
        "--harness",
        "ghost=/bin/true",
        "--startup",
        "--runs",
        "1",
        "--json-out",
        str(output),
    )

    assert runner.main() == 0
    assert len(json.loads(output.read_text(encoding="utf-8"))["startup"]) == 1
