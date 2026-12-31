"""Parser checks for the offline critical-path benchmark harness."""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location(
    "bench_baseline", HERE.parent / "baseline.py"
)
if spec is None or spec.loader is None:
    raise RuntimeError("cannot load benchmarks/baseline.py")
baseline = importlib.util.module_from_spec(spec)
sys.modules["bench_baseline"] = baseline
spec.loader.exec_module(baseline)


class BaselineParserTests(unittest.TestCase):
    def test_parses_go_benchmark_samples(self):
        metrics = baseline.parse_metrics(
            "goos: linux\n"
            "BenchmarkViewportWarmFrame-8   \t 1000\t 2000000 ns/op\n"
            "BenchmarkViewportWarmFrame-8   \t 1000\t 1000000 ns/op\t 0 B/op\n"
            "BenchmarkComposer 5000 7.5 ns/op\n"
            "PASS\n"
        )
        self.assertEqual(
            [item["label"] for item in metrics],
            ["BenchmarkViewportWarmFrame", "BenchmarkComposer"],
        )
        self.assertEqual(metrics[0]["p50_ms"], 2.0)
        self.assertEqual(metrics[0]["p95_ms"], 2.0)
        self.assertEqual(metrics[1]["p50_ms"], 7.5e-6)

    def test_output_without_a_benchmark_has_no_metric(self):
        self.assertEqual(baseline.parse_metrics("PASS\nok  pkg 0.1s\n"), [])

    def test_summary_reports_spread_for_each_run(self):
        summary = baseline.summarize(
            [
                {"metrics": [{"label": "one", "p50_ms": 1.0, "p95_ms": 2.0}]},
                {"metrics": [{"label": "one", "p50_ms": 1.5, "p95_ms": 2.5}]},
            ]
        )
        self.assertEqual(summary["one"]["runs"], 2)
        self.assertEqual(summary["one"]["p50_spread_ms"], 0.5)
        self.assertEqual(summary["one"]["p95_ms"], [2.0, 2.5])
