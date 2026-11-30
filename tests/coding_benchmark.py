"""Offline benchmark scorer and durable report regression checks."""

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "benchmark", Path(__file__).resolve().parents[1] / "scripts/coding_benchmark.py"
)
assert SPEC is not None and SPEC.loader is not None
BENCHMARK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BENCHMARK)


class BenchmarkTests(unittest.TestCase):
    def test_scoring_requires_one_actual_fixture(self):
        success = b"test result: ok. 1 passed; 0 failed; 0 ignored;"
        self.assertEqual(BENCHMARK.score(0, success), "completed")
        self.assertEqual(BENCHMARK.score(1, success), "failed")
        self.assertEqual(
            BENCHMARK.score(0, b"test result: ok. 0 passed; 0 failed;"), "failed"
        )
        self.assertEqual(BENCHMARK.score(-9, b"", True), "interrupted")

    def test_report_is_atomically_saved_and_private(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "report.json"
            BENCHMARK.save(path, {"status": "interrupted"})
            BENCHMARK.save(path, {"status": "failed", "exit_code": 1})
            self.assertEqual(
                json.loads(path.read_text()), {"status": "failed", "exit_code": 1}
            )
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            self.assertEqual(list(Path(directory).iterdir()), [path])

    def test_failed_and_interrupted_processes_are_recorded(self):
        with patch.object(
            BENCHMARK,
            "command",
            return_value=[sys.executable, "-c", "raise SystemExit(7)"],
        ):
            result = BENCHMARK.run_task("search", 2)
            self.assertEqual(result["status"], "failed")
            self.assertEqual(result["exit_code"], 7)
        with patch.object(
            BENCHMARK,
            "command",
            return_value=[sys.executable, "-c", "import time; time.sleep(30)"],
        ):
            result = BENCHMARK.run_task("search", 0.05)
            self.assertEqual(result["status"], "interrupted")
            self.assertLess(result["latency_seconds"], 3)

    def test_tasks_are_fixed_offline_exact_tests(self):
        self.assertEqual(
            set(BENCHMARK.TASKS),
            {"search", "edit", "diagnostics", "recovery", "context_pressure"},
        )
        for task in BENCHMARK.TASKS:
            command = BENCHMARK.command(task)
            self.assertIn("--offline", command)
            self.assertIn("--locked", command)
            self.assertEqual(command[-2:], ["--", "--exact"])


if __name__ == "__main__":
    unittest.main()
