"""Offline tests for the Spore adapter in benchmarks/run.py.

A scripted fake server replaces spore-server, so no model call happens.
"""

from __future__ import annotations

import importlib.util
import json
import shutil
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
FAKE = HERE / "fake_server.py"

spec = importlib.util.spec_from_file_location("bench_run", HERE.parent / "run.py")
if spec is None or spec.loader is None:
    raise RuntimeError("cannot load benchmarks/run.py")
run = importlib.util.module_from_spec(spec)
sys.modules["bench_run"] = run
spec.loader.exec_module(run)


def drive(scenario: str, timeout: float = 5.0) -> dict:
    """Run one scripted turn through _run_turn and return the observed result."""
    work = Path(tempfile.mkdtemp(prefix="bench-test-work-"))
    state = Path(tempfile.mkdtemp(prefix="bench-test-state-"))
    try:
        process = run._start_server([sys.executable, str(FAKE), scenario], work)
        stderr_lines: list[str] = []
        reader = threading.Thread(
            target=run._drain_stderr, args=(process, stderr_lines), daemon=True
        )
        reader.start()
        tokens = {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0}
        trail: dict = {}
        started = run.time.perf_counter()
        text, error, elapsed = run._run_turn(
            process,
            "do it",
            timeout,
            tokens,
            started,
            reader,
            stderr_lines,
            state,
            trail,
        )
        return {
            "text": text,
            "error": error,
            "elapsed": elapsed,
            "trail": trail,
            "tokens": tokens,
        }
    finally:
        shutil.rmtree(work, ignore_errors=True)
        shutil.rmtree(state, ignore_errors=True)


class TurnOutcomeTests(unittest.TestCase):
    def test_e1_unanswered_approval_fails_fast(self):
        result = drive("approval", timeout=20)
        self.assertIn("approval", result["error"])
        self.assertLess(result["elapsed"], 10)

    def test_e2_failed_status_is_an_error(self):
        result = drive("failed")
        self.assertIn("turn failed", result["error"])
        self.assertIn("quota", result["error"])
        self.assertEqual(result["text"], "")

    def test_e2_cancelled_status_is_an_error(self):
        self.assertIn("turn cancelled", drive("cancelled")["error"])

    def test_e3_question_keeps_current_error(self):
        self.assertIn("task asked the benchmark a question", drive("question")["error"])

    def test_e4_silence_reports_timeout_and_last_event(self):
        result = drive("silent", timeout=5.0)
        self.assertIn("turn timed out", result["error"])
        self.assertIn("last event: page_state", result["error"])

    def test_e5_server_exit_reports_exit_and_stderr(self):
        result = drive("exit")
        self.assertIn("server exited (code 3)", result["error"])
        self.assertIn("Permission denied", result["error"])

    def test_e6_invalid_frames_are_skipped_and_counted(self):
        result = drive("noisy")
        self.assertIsNone(result["error"])
        self.assertEqual(result["trail"]["invalid_frames"], 2)

    def test_prompt_response_is_not_counted_as_invalid(self):
        self.assertNotIn("invalid_frames", drive("completed")["trail"])

    def test_e7_normal_run_reports_real_time(self):
        result = drive("completed", timeout=20)
        self.assertIsNone(result["error"])
        self.assertEqual(result["text"], "done")
        self.assertLess(result["elapsed"], 10)
        self.assertEqual(result["tokens"]["input"], 3)

    def test_e8_trail_keeps_names_and_counts_only(self):
        result = drive("secret")
        dumped = json.dumps(result["trail"])
        self.assertNotIn("SECRET", dumped)
        self.assertNotIn("arguments", dumped)
        self.assertNotIn("text", dumped)
        self.assertEqual(result["trail"]["events"]["tool_call"], 1)
        self.assertEqual(result["trail"]["last_event"], "turn_finished")


class ServerArgsTests(unittest.TestCase):
    def args(self) -> list[str]:
        return run._server_args(
            "srv",
            Path("/w"),
            Path("/s"),
            run.DEFAULT_MODEL,
            run.DEFAULT_THINKING_LEVEL,
        )

    def test_e10_sandbox_backend_and_approvals_off(self):
        args = self.args()
        self.assertEqual(args[args.index("--backend") + 1], "bubblewrap")
        self.assertEqual(args[args.index("--approval-policy") + 1], "off")
        self.assertNotIn("none", args)

    def test_a_model_id_with_its_own_slash_stays_whole(self):
        args = run._server_args(
            "srv",
            Path("/w"),
            Path("/s"),
            "commandcode/deepseek/deepseek-v4.1-flash",
            "low",
        )
        self.assertEqual(args[args.index("--provider") + 1], "commandcode")
        self.assertEqual(
            args[args.index("--model") + 1], "deepseek/deepseek-v4.1-flash"
        )
        self.assertEqual(args[args.index("--thinking-level") + 1], "low")

    def test_e12_runner_does_not_widen_the_sandbox(self):
        args = self.args()
        self.assertEqual(args.count("--backend"), 1)
        for flag in args:
            self.assertFalse(flag.startswith("--allow"), flag)
            self.assertNotEqual(flag, "--unsafe")


class ServerSiblingTests(unittest.TestCase):
    def test_any_spore_adapter_harness_finds_its_own_server(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            tui = root / "spore-tui"
            server = root / "spore-server"
            tui.write_text("")
            server.write_text("")
            harness = run.Harness(
                name="spore-old",
                command=[str(tui)],
                adapter="spore",
                startup_args=[],
                idle_args=[],
            )
            self.assertEqual(run._spore_server_path(harness), str(server))

    def test_a_pi_harness_does_not_take_a_spore_server_sibling(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            tui = root / "pi"
            tui.write_text("")
            (root / "spore-server").write_text("")
            harness = run.Harness(
                name="pi",
                command=[str(tui)],
                adapter="pi",
                startup_args=[],
                idle_args=[],
            )
            self.assertEqual(
                run._spore_server_path(harness), shutil.which("spore-server")
            )


class DefaultRouteTests(unittest.TestCase):
    def test_the_default_route_is_commandcode_deepseek_at_low(self):
        args = run._build_parser().parse_args([])
        self.assertEqual(args.model, "commandcode/deepseek/deepseek-v4.1-flash")
        self.assertEqual(args.thinking_level, "low")

    def test_an_explicit_route_still_wins(self):
        args = run._build_parser().parse_args(
            ["--model", "codex/gpt-6-luna", "--thinking-level", "medium"]
        )
        self.assertEqual(args.model, "codex/gpt-6-luna")
        self.assertEqual(args.thinking_level, "medium")


class TokenSummaryTests(unittest.TestCase):
    def results(self) -> dict:
        return {
            "harnesses": [{"name": "baseline-abc"}, {"name": "spore"}],
            "tasks": [
                {"harness": "baseline-abc", "solved": True, "total_tokens": 1000},
                {"harness": "baseline-abc", "solved": False, "total_tokens": 300},
                {"harness": "spore", "solved": True, "total_tokens": 700},
                {"harness": "spore", "solved": True, "total_tokens": 500},
            ],
        }

    def test_tokens_per_solved_task_and_the_delta(self):
        summary = run.token_summary(self.results())
        self.assertEqual(
            [entry["harness"] for entry in summary], ["baseline-abc", "spore"]
        )
        self.assertEqual(summary[0]["total"], 1300)
        self.assertEqual(summary[0]["median"], 650)
        self.assertEqual(summary[0]["solved"], 1)
        self.assertEqual(summary[0]["per_solved"], 1300)
        self.assertEqual(summary[0]["vs"], "-")
        self.assertEqual(summary[1]["total"], 1200)
        self.assertEqual(summary[1]["per_solved"], 600)
        self.assertEqual(summary[1]["vs"], "-53.8%")

    def test_a_harness_without_a_solved_task_has_no_cost(self):
        summary = run.token_summary(
            {
                "harnesses": [{"name": "spore"}],
                "tasks": [{"harness": "spore", "solved": False, "total_tokens": 10}],
            }
        )
        self.assertIsNone(summary[0]["per_solved"])
        self.assertEqual(summary[0]["vs"], "-")


class TaskRowTests(unittest.TestCase):
    def make_task(self, root: Path, verify_exit: int) -> Path:
        task = root / "demo"
        (task / "repo").mkdir(parents=True)
        (task / "repo" / "a.txt").write_text("x")
        (task / "prompt.md").write_text("change a.txt")
        (task / "verify.py").write_text(f"raise SystemExit({verify_exit})\n")
        return task

    def run_row(self, scenario: str, verify_exit: int) -> dict:
        harness = run.Harness("spore", ["spore"], "spore", [])
        with (
            tempfile.TemporaryDirectory() as root,
            mock.patch.object(run, "_spore_server_path", return_value="fake"),
            mock.patch.object(
                run, "_server_args", return_value=[sys.executable, str(FAKE), scenario]
            ),
        ):
            task = self.make_task(Path(root), verify_exit)
            return run.run_task(harness, task, "p/m", 20)

    def test_e9_failed_check_after_normal_turn_is_not_a_timeout(self):
        row = self.run_row("completed", verify_exit=1)
        self.assertFalse(row["solved"])
        self.assertIsNone(row["error"])
        self.assertIn("event_trail", row)

    def test_e7_solved_row_when_check_passes(self):
        row = self.run_row("completed", verify_exit=0)
        self.assertTrue(row["solved"])
        self.assertLess(row["elapsed_s"], 10)

    def test_e11_backend_failure_is_reported_without_fallback(self):
        row = self.run_row("exit", verify_exit=1)
        self.assertFalse(row["solved"])
        self.assertIn("server exited", row["error"])
        self.assertIn("Permission denied", row["error"])

    def test_e12_sandbox_block_is_reported_as_failure(self):
        row = self.run_row("failed", verify_exit=1)
        self.assertFalse(row["solved"])
        self.assertIn("turn failed", row["error"])


if __name__ == "__main__":
    unittest.main()
