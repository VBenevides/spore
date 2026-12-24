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
    def test_parses_metrics_and_peak_memory(self):
        metrics, peak = baseline.parse_metrics(
            "session_list count=300 samples=15 median_ms=9.046 p95_ms=10.522\n"
            "tui_frame lines=10000 samples=30 median_ms=0.935 p95_ms=1.201 min_ms=0.9 max_ms=1.3\n"
            "peak_rss_kb=11828\n"
        )
        self.assertEqual(peak, 11828)
        self.assertEqual(
            [item["label"] for item in metrics],
            ["session_list count=300", "tui_frame lines=10000"],
        )
        self.assertEqual(metrics[0]["p50_ms"], 9.046)
        self.assertEqual(metrics[1]["p95_ms"], 1.201)

    def test_unavailable_peak_memory_is_not_a_number(self):
        metrics, peak = baseline.parse_metrics("peak_rss_kb=unavailable\n")
        self.assertEqual(metrics, [])
        self.assertIsNone(peak)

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
