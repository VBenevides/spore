"""Checks for the harness that compares the Rust and Go builds."""

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

# The import isolates HOME. Restore it for the other tests in this process.
with mock.patch.dict(os.environ):
    import parity

TESTS = Path(__file__).resolve().parent


def harness(code, **variables):
    """Import the harness in a new process and run code."""
    return subprocess.run(
        [sys.executable, "-B", "-c", "import acceptance, os; " + code],
        cwd=TESTS,
        env={**os.environ, **variables},
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )


class Selection(unittest.TestCase):
    def test_an_absent_binary_fails_with_its_path(self):
        for variable in ("SPORE_TEST_SERVER", "SPORE_TEST_TUI"):
            result = harness("pass", **{variable: "/absent/spore"})
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(f"{variable}: no executable at /absent/spore", result.stderr)

    def test_each_side_is_selected_alone(self):
        with tempfile.TemporaryDirectory() as directory:
            other = str(Path(directory).resolve() / "other-server")
            shutil.copy2(shutil.which("true"), other)
            result = harness(
                "print(acceptance.SERVER); print(acceptance.TUI)",
                SPORE_TEST_SERVER=other,
                SPORE_TEST_TUI="",
            )
        server, tui = result.stdout.split()
        self.assertEqual(server, other)
        self.assertTrue(tui.endswith("build/go/spore-tui"), tui)

    def test_the_real_home_and_state_are_not_used(self):
        result = harness(
            "print(os.environ['HOME']); print(os.environ.get('SPORE_STATE_DIR'))",
            HOME="/real/home",
            SPORE_STATE_DIR="/real/state",
        )
        home, state = result.stdout.split()
        self.assertNotEqual(home, "/real/home")
        self.assertEqual(state, "None")


class Normalize(unittest.TestCase):
    def test_noise_is_removed(self):
        first = {"created_at": 1, "text": "/shell/x/spore-reduced-AbC123/raw.json"}
        second = {"created_at": 2, "text": "/shell/x/spore-reduced-zZ9876/raw.json"}
        self.assertEqual(parity.normalize(first, []), parity.normalize(second, []))

    def test_timing_is_removed_but_phase_names_remain(self):
        self.assertEqual(
            parity.normalize(["History load", 0], []),
            parity.normalize(["History load", 9], []),
        )
        self.assertNotEqual(
            parity.normalize(["History load", 0], []),
            parity.normalize(["Provider setup", 0], []),
        )

    def test_real_differences_remain(self):
        for first, second in (
            ({"text": "return 40"}, {"text": "return 42"}),
            ({"input_tokens": 5}, {"input_tokens": 6}),
            ({"status": "completed"}, {"status": "failed"}),
            ([1, 2], [2, 1]),
            ({"a": None}, {}),
        ):
            self.assertNotEqual(
                parity.normalize(first, []), parity.normalize(second, [])
            )


if __name__ == "__main__":
    unittest.main()
