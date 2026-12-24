"""Coverage threshold checks."""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class CoverageThresholdTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.report = Path(self.temp.name) / "coverage.xml"

    def run_check(self, minimum="35"):
        return subprocess.run(
            [
                sys.executable,
                str(ROOT / "scripts/check_coverage.py"),
                "--report",
                str(self.report),
                "--minimum",
                minimum,
            ],
            check=False,
            capture_output=True,
            text=True,
        )

    def write_report(self, covered, valid):
        self.report.write_text(
            f'<coverage lines-covered="{covered}" lines-valid="{valid}" />\n'
        )

    def test_report_at_or_above_the_baseline_passes(self):
        self.write_report(72, 100)
        result = self.run_check()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("72.0% (72/100 lines)", result.stdout)

    def test_report_below_the_baseline_fails(self):
        self.write_report(34, 100)
        result = self.run_check()
        self.assertEqual(result.returncode, 1)
        self.assertIn("below the baseline", result.stderr)

    def test_empty_or_missing_report_fails_closed(self):
        result = self.run_check()
        self.assertEqual(result.returncode, 2)
        self.write_report(0, 0)
        result = self.run_check()
        self.assertEqual(result.returncode, 2)
