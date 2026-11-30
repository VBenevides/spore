"""Offline end-to-end analysis tests: cache accounting and path containment."""

from __future__ import annotations

import csv
import json
import tempfile
import unittest
from pathlib import Path

from benchmarks.pig_spore import analysis
from support import (
    SPORE,
    agent_end,
    attempt_key,
    attempt_record,
    make_managed_run,
    message_end,
    raw_turn_finished,
    raw_usage_event,
    relative_to,
    usage,
    write_artifacts,
    write_json,
    write_jsonl,
)


class AnalysisRunTestCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.run_dir = self.root / "run"
        self.output = self.root / "analysis-output"

    def analyze(self) -> dict:
        return analysis.analyze(self.run_dir, self.output)

    def row_for(self, summary: dict, task: str, harness: str, attempt: int) -> dict:
        matches = [
            row
            for row in summary["attempts"]
            if row["task"] == task
            and row["harness"] == harness
            and row["attempt"] == attempt
        ]
        self.assertEqual(len(matches), 1, summary["attempts"])
        return matches[0]

    def write_attempt(
        self,
        external: Path,
        *,
        task: str,
        harness: str,
        attempt: int,
        trace=None,
        raw=None,
        metrics=None,
        reward: int = 1,
    ) -> tuple[str, dict]:
        relative = f"results/{task}/{harness}/{attempt}/result.json"
        write_artifacts(
            external,
            relative,
            result={
                "verifier_result": {"rewards": {"reward": reward}},
                "agent_execution_time_sec": 1.25,
            },
            trace=trace,
            raw=raw,
            metrics=metrics,
        )
        return relative, attempt_record(
            task, harness, attempt, status="graded", reward=reward, result=relative
        )


class CachedTokenAnalysisTests(AnalysisRunTestCase):
    def test_cached_tokens_are_split_out_once_and_shared_in_the_report(self) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        relative, record = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=1,
            trace=[
                message_end(
                    usage(
                        input=600,
                        output=50,
                        cache_read=300,
                        cache_write=100,
                    )
                ),
                agent_end(),
            ],
            raw=[
                raw_usage_event(
                    input_tokens=1000,
                    output_tokens=50,
                    cache_read_tokens=300,
                    cache_write_tokens=100,
                ),
                raw_turn_finished(),
            ],
        )
        write_json(
            external / "state.json",
            {"attempts": {attempt_key("task-a", SPORE, 1): record}},
        )

        result = self.analyze()
        summary = result["summary"]
        row = self.row_for(summary, "task-a", SPORE, 1)
        harness = summary["harnesses"][SPORE]

        self.assertEqual(row["metrics_source"], "trace")
        self.assertEqual(row["metrics"]["prompt_total"], 1000)
        self.assertEqual(row["metrics"]["input_uncached"], 600)
        self.assertEqual(row["metrics"]["cache_read"], 300)
        self.assertEqual(row["metrics"]["cache_write"], 100)
        self.assertEqual(row["metrics"]["output"], 50)
        self.assertEqual(row["metrics"]["total_tokens"], 1050)
        self.assertEqual(row["metrics"]["spore_raw_cross_check"], "match")
        self.assertEqual(
            row["evidence"],
            str(Path("batches") / "001" / "external" / relative),
        )

        self.assertEqual(harness["metrics_attempts"], 1)
        self.assertEqual(harness["metrics_observed_attempts"], 1)
        self.assertEqual(harness["incomplete_metrics_attempts"], 0)
        self.assertEqual(harness["token_sums"]["prompt_total"]["sum"], 1000)
        self.assertEqual(harness["token_sums"]["input_uncached"]["sum"], 600)
        self.assertEqual(harness["token_sums"]["cache_read"]["sum"], 300)
        self.assertEqual(harness["token_sums"]["cache_write"]["sum"], 100)
        self.assertEqual(harness["token_sums"]["output"]["sum"], 50)
        self.assertEqual(harness["token_sums"]["total_tokens"]["sum"], 1050)
        self.assertAlmostEqual(harness["cache_read_share_of_prompt"], 0.3)
        self.assertEqual(harness["cache_share_observed_attempts"], 1)
        self.assertTrue(summary["graded_complete"])
        self.assertEqual(summary["integrity_errors"], [])

        self.assertTrue((self.output / "summary.json").is_file())
        self.assertTrue((self.output / "report.md").is_file())
        self.assertTrue((self.output / "attempts.csv").is_file())
        self.assertTrue((self.output / "tools.csv").is_file())
        written = json.loads((self.output / "summary.json").read_text())
        self.assertEqual(written["schema_version"], 1)

    def test_incomplete_trace_attempts_are_excluded_from_token_totals(self) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=2,
        )
        complete_relative, complete_record = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=1,
            trace=[
                message_end(usage(input=100, output=20, cache_read=30, cache_write=10)),
                agent_end(),
            ],
        )
        partial_relative, partial_record = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=2,
            trace=[
                message_end(
                    usage(
                        input=999,
                        output=999,
                        cache_read=999,
                        cache_write=999,
                    )
                ),
                message_end({"output": 1}),
                agent_end(),
            ],
        )
        write_json(
            external / "state.json",
            {
                "attempts": {
                    attempt_key("task-a", SPORE, 1): complete_record,
                    attempt_key("task-a", SPORE, 2): partial_record,
                }
            },
        )

        summary = self.analyze()["summary"]
        complete_row = self.row_for(summary, "task-a", SPORE, 1)
        partial_row = self.row_for(summary, "task-a", SPORE, 2)
        harness = summary["harnesses"][SPORE]

        self.assertEqual(
            complete_row["evidence"],
            str(Path("batches") / "001" / "external" / complete_relative),
        )
        self.assertEqual(
            partial_row["evidence"],
            str(Path("batches") / "001" / "external" / partial_relative),
        )
        self.assertTrue(complete_row["metrics"]["complete"])
        self.assertFalse(partial_row["metrics"]["complete"])

        self.assertEqual(harness["metrics_attempts"], 1)
        self.assertEqual(harness["metrics_observed_attempts"], 2)
        self.assertEqual(harness["incomplete_metrics_attempts"], 1)
        self.assertEqual(harness["token_sums"]["prompt_total"]["sum"], 140)
        self.assertEqual(harness["token_sums"]["prompt_total"]["observed_attempts"], 1)
        self.assertEqual(harness["token_sums"]["input_uncached"]["sum"], 100)
        self.assertEqual(harness["token_sums"]["cache_read"]["sum"], 30)
        self.assertEqual(harness["token_sums"]["cache_write"]["sum"], 10)
        self.assertEqual(harness["token_sums"]["output"]["sum"], 20)
        self.assertAlmostEqual(harness["cache_read_share_of_prompt"], 30 / 140)
        self.assertEqual(harness["cache_share_observed_attempts"], 1)

    def test_failed_malformed_and_mismatched_traces_are_excluded_from_totals(
        self,
    ) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=4,
        )
        records = {}
        _relative, records[attempt_key("task-a", SPORE, 1)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=1,
            trace=[
                message_end(usage(input=100, output=20, cache_read=30, cache_write=10)),
                agent_end(),
            ],
            raw=[
                raw_usage_event(
                    input_tokens=140,
                    output_tokens=20,
                    cache_read_tokens=30,
                    cache_write_tokens=10,
                ),
                raw_turn_finished(),
            ],
        )
        _relative, records[attempt_key("task-a", SPORE, 2)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=2,
            # A full usage record is not enough: the final model stop was not clean.
            trace=[
                message_end(
                    usage(input=200, output=40, cache_read=60, cache_write=20),
                    stop_reason="error",
                ),
                agent_end(),
            ],
        )
        _relative, records[attempt_key("task-a", SPORE, 3)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=3,
            # A valid-looking usage line does not make a malformed JSONL stream complete.
            trace=[
                message_end(usage(input=300, output=60, cache_read=90, cache_write=30)),
                agent_end(),
                "{not json",
            ],
        )
        _relative, records[attempt_key("task-a", SPORE, 4)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=4,
            # Both logs are terminal, but they disagree about the reported usage.
            trace=[
                message_end(
                    usage(input=400, output=80, cache_read=120, cache_write=40)
                ),
                agent_end(),
            ],
            raw=[
                raw_usage_event(
                    input_tokens=560,
                    output_tokens=81,
                    cache_read_tokens=120,
                    cache_write_tokens=40,
                ),
                raw_turn_finished(),
            ],
        )
        write_json(
            external / "state.json",
            {"attempts": records},
        )

        summary = self.analyze()["summary"]
        harness = summary["harnesses"][SPORE]
        rows = {
            attempt: self.row_for(summary, "task-a", SPORE, attempt)
            for attempt in range(1, 5)
        }

        self.assertTrue(rows[1]["metrics"]["complete"])
        self.assertFalse(rows[2]["metrics"]["complete"])
        self.assertFalse(rows[3]["metrics"]["complete"])
        self.assertFalse(rows[4]["metrics"]["complete"])
        self.assertEqual(rows[4]["metrics"]["spore_raw_cross_check"], "mismatch")

        self.assertEqual(harness["metrics_attempts"], 1)
        self.assertEqual(harness["metrics_observed_attempts"], 4)
        self.assertEqual(harness["incomplete_metrics_attempts"], 3)
        self.assertEqual(harness["token_sums"]["prompt_total"]["sum"], 140)
        self.assertEqual(harness["token_sums"]["input_uncached"]["sum"], 100)
        self.assertEqual(harness["token_sums"]["cache_read"]["sum"], 30)
        self.assertEqual(harness["token_sums"]["cache_write"]["sum"], 10)
        self.assertEqual(harness["token_sums"]["output"]["sum"], 20)
        self.assertEqual(harness["cache_share_observed_attempts"], 1)

    def test_result_stats_fallback_is_marked_incomplete_and_not_aggregated(
        self,
    ) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        relative = "results/task-a/spore/1/result.json"
        write_artifacts(
            external,
            relative,
            result={
                "agent_result": {
                    "n_input_tokens": 1000,
                    "n_output_tokens": 50,
                    "n_cache_tokens": 300,
                },
                "verifier_result": {"rewards": {"reward": 1}},
            },
        )
        # An existing agent directory with no trace/metrics.json exercises the
        # Harbor result-stats fallback, not the "missing agent artifacts" path.
        (external / Path(relative).parent / "agent").mkdir(parents=True, exist_ok=True)
        record = attempt_record(
            "task-a", SPORE, 1, status="graded", reward=1, result=relative
        )
        write_json(
            external / "state.json",
            {"attempts": {attempt_key("task-a", SPORE, 1): record}},
        )

        summary = self.analyze()["summary"]
        row = self.row_for(summary, "task-a", SPORE, 1)
        harness = summary["harnesses"][SPORE]

        self.assertEqual(row["metrics_source"], "result_stats")
        self.assertFalse(row["metrics"]["complete"])
        self.assertEqual(row["metrics"]["input_uncached"], 700)
        self.assertIsNone(row["metrics"]["cache_write"])
        self.assertTrue(
            any("cache write is unknown" in item for item in summary["warnings"])
        )
        self.assertEqual(harness["metrics_attempts"], 0)
        self.assertEqual(harness["metrics_observed_attempts"], 1)
        self.assertEqual(harness["incomplete_metrics_attempts"], 1)
        self.assertIsNone(harness["token_sums"]["prompt_total"]["sum"])
        self.assertIsNone(harness["cache_read_share_of_prompt"])

    def test_missing_attempts_are_reported_as_missing_not_as_failures(self) -> None:
        make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        summary = self.analyze()["summary"]
        row = self.row_for(summary, "task-a", SPORE, 1)
        harness = summary["harnesses"][SPORE]

        self.assertEqual(row["state_status"], "missing")
        self.assertEqual(row["outcome"], "missing")
        self.assertFalse(row["graded"])
        self.assertFalse(row["passed"])
        self.assertEqual(harness["observed_attempts"], 0)
        self.assertEqual(harness["graded_attempts"], 0)
        self.assertIsNone(harness["attempt_pass_rate"])
        self.assertIn(
            "expected attempt is missing from all batch states",
            summary["warnings"],
        )
        self.assertNotIn("verifier_failed", harness["outcomes"])


class AttemptCsvTests(AnalysisRunTestCase):
    def test_csv_exposes_completeness_and_blanks_incomplete_token_values(self) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=4,
        )
        records = {}
        _relative, records[attempt_key("task-a", SPORE, 1)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=1,
            trace=[
                message_end(usage(input=100, output=20, cache_read=30, cache_write=10)),
                agent_end(),
            ],
        )
        _relative, records[attempt_key("task-a", SPORE, 2)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=2,
            trace=[
                message_end(usage(input=999, output=99, cache_read=99, cache_write=9)),
                message_end({"output": 1}),
                agent_end(),
            ],
        )
        _relative, records[attempt_key("task-a", SPORE, 3)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=3,
            trace=[
                message_end(
                    usage(input=400, output=80, cache_read=120, cache_write=40)
                ),
                agent_end(),
            ],
            raw=[
                raw_usage_event(
                    input_tokens=560,
                    output_tokens=80,
                    cache_read_tokens=120,
                    cache_write_tokens=40,
                ),
                raw_turn_finished("failed"),
            ],
        )
        _relative, records[attempt_key("task-a", SPORE, 4)] = self.write_attempt(
            external,
            task="task-a",
            harness=SPORE,
            attempt=4,
            # result.json exists, but there are no agent metrics artifacts.
        )
        write_json(external / "state.json", {"attempts": records})

        self.analyze()
        with (self.output / "attempts.csv").open(newline="") as stream:
            reader = csv.DictReader(stream)
            fieldnames = reader.fieldnames or []
            csv_rows = {int(row["attempt"]): row for row in reader}

        self.assertIn("metrics_complete", fieldnames)
        self.assertIn("spore_raw_cross_check", fieldnames)
        self.assertEqual(set(csv_rows), {1, 2, 3, 4})
        token_fields = (
            "input_uncached",
            "cache_read",
            "cache_write",
            "prompt_total",
            "output",
            "total_tokens",
            "reasoning",
        )

        complete = csv_rows[1]
        self.assertEqual(complete["metrics_complete"], "True")
        self.assertEqual(complete["metrics_source"], "trace")
        self.assertEqual(complete["spore_raw_cross_check"], "")
        self.assertEqual(complete["input_uncached"], "100")
        self.assertEqual(complete["cache_read"], "30")
        self.assertEqual(complete["cache_write"], "10")
        self.assertEqual(complete["prompt_total"], "140")
        self.assertEqual(complete["output"], "20")
        self.assertEqual(complete["total_tokens"], "160")
        self.assertEqual(complete["reasoning"], "")

        partial = csv_rows[2]
        self.assertEqual(partial["metrics_complete"], "False")
        self.assertEqual(partial["metrics_source"], "trace")
        for field in token_fields:
            self.assertEqual(partial[field], "", field)

        downgraded = csv_rows[3]
        self.assertEqual(downgraded["metrics_complete"], "False")
        self.assertEqual(downgraded["metrics_source"], "trace")
        self.assertEqual(downgraded["spore_raw_cross_check"], "raw_incomplete")
        for field in token_fields:
            self.assertEqual(downgraded[field], "", field)

        missing = csv_rows[4]
        self.assertEqual(missing["metrics_complete"], "")
        self.assertEqual(missing["metrics_source"], "")
        self.assertEqual(missing["spore_raw_cross_check"], "")
        for field in token_fields:
            self.assertEqual(missing[field], "", field)


class OutcomeWarningTests(AnalysisRunTestCase):
    def test_reward_with_an_exception_is_treated_as_exception_and_warned(self) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        record = attempt_record(
            "task-a",
            SPORE,
            1,
            status="graded",
            reward=1,
            exception={
                "exception_type": "TimeoutError",
                "message": "verifier did not finish",
            },
        )
        write_json(
            external / "state.json",
            {"attempts": {attempt_key("task-a", SPORE, 1): record}},
        )

        summary = self.analyze()["summary"]
        row = self.row_for(summary, "task-a", SPORE, 1)
        warning = (
            "reward 1 is recorded alongside an exception; the attempt is treated "
            "as an exception, not a clean pass/fail"
        )

        self.assertEqual(row["outcome"], "exception")
        self.assertEqual(row["exception_type"], "TimeoutError")
        self.assertFalse(row["passed"])
        self.assertTrue(row["graded"])
        self.assertIn(warning, row["warnings"])
        self.assertIn(warning, summary["warnings"])
        self.assertEqual(summary["harnesses"][SPORE]["outcomes"], {"exception": 1})
        self.assertEqual(summary["harnesses"][SPORE]["passed_attempts"], 0)
        self.assertEqual(summary["harnesses"][SPORE]["graded_attempts"], 1)


class PathTraversalAnalysisTests(AnalysisRunTestCase):
    def assert_escapes(self, errors: list[str], *needles: str) -> None:
        self.assertTrue(
            any(
                all(needle.lower() in error.lower() for needle in needles)
                for error in errors
            ),
            errors,
        )

    def test_a_batch_external_path_cannot_escape_the_run_directory(self) -> None:
        _snapshot, checkpoint, _external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        outside = self.root / "outside"
        outside.mkdir()
        write_json(
            outside / "state.json",
            {
                "attempts": {
                    attempt_key("task-a", SPORE, 1): attempt_record(
                        "task-a",
                        SPORE,
                        1,
                        status="graded",
                        reward=1,
                        result="result.json",
                    )
                }
            },
        )
        write_json(
            outside / "result.json",
            {"verifier_result": {"rewards": {"reward": 1}}},
        )
        checkpoint["batches"]["001"]["external"] = relative_to(self.run_dir, outside)
        write_json(self.run_dir / "checkpoint.json", checkpoint)

        summary = self.analyze()["summary"]

        self.assert_escapes(summary["integrity_errors"], "escape")
        self.assertEqual(summary["observed_attempts"], 0)
        row = self.row_for(summary, "task-a", SPORE, 1)
        self.assertEqual(row["state_status"], "missing")
        self.assertIsNone(row["evidence"])
        self.assertFalse(any(str(outside) in source for source in summary["sources"]))
        self.assertFalse(summary["graded_complete"])

    def test_an_absolute_batch_external_path_outside_the_run_is_rejected(self) -> None:
        _snapshot, checkpoint, _external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        outside = self.root / "absolute-outside"
        outside.mkdir()
        write_json(
            outside / "state.json",
            {
                "attempts": {
                    attempt_key("task-a", SPORE, 1): attempt_record(
                        "task-a", SPORE, 1, status="graded", reward=1
                    )
                }
            },
        )
        checkpoint["batches"]["001"]["external"] = str(outside)
        write_json(self.run_dir / "checkpoint.json", checkpoint)

        summary = self.analyze()["summary"]
        self.assert_escapes(summary["integrity_errors"], "escape")
        self.assertEqual(summary["observed_attempts"], 0)

    def test_a_result_path_cannot_escape_its_batch_directory(self) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        outside = self.root / "outside-result.json"
        write_json(
            outside,
            {"verifier_result": {"rewards": {"reward": 0}}},
        )
        record = attempt_record(
            "task-a",
            SPORE,
            1,
            status="graded",
            reward=1,
            result=relative_to(external, outside),
        )
        write_json(
            external / "state.json",
            {"attempts": {attempt_key("task-a", SPORE, 1): record}},
        )

        summary = self.analyze()["summary"]

        self.assert_escapes(summary["integrity_errors"], "result path", "escape")
        row = self.row_for(summary, "task-a", SPORE, 1)
        self.assertIsNone(row["evidence"])
        self.assertIsNone(row["metrics"])
        self.assertFalse(summary["graded_complete"])

    def test_a_symlinked_result_cannot_escape_its_batch_directory(self) -> None:
        _snapshot, _checkpoint, external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        outside = self.root / "outside-symlink-target"
        outside.mkdir()
        write_json(
            outside / "result.json",
            {"verifier_result": {"rewards": {"reward": 0}}},
        )
        link = external / "linked"
        try:
            link.symlink_to(outside, target_is_directory=True)
        except OSError as error:
            self.skipTest(f"symlinks unavailable: {error}")

        record = attempt_record(
            "task-a",
            SPORE,
            1,
            status="graded",
            reward=1,
            result="linked/result.json",
        )
        write_json(
            external / "state.json",
            {"attempts": {attempt_key("task-a", SPORE, 1): record}},
        )

        summary = self.analyze()["summary"]
        self.assert_escapes(summary["integrity_errors"], "result path", "escape")
        row = self.row_for(summary, "task-a", SPORE, 1)
        self.assertIsNone(row["evidence"])

    def test_a_milestone_journal_path_cannot_escape_the_run_directory(self) -> None:
        _snapshot, checkpoint, _external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        outside = self.root / "outside-milestones.jsonl"
        write_jsonl(
            outside,
            [{"event": "attempt_graded", "task": "task-a", "harness": SPORE}],
        )
        checkpoint["milestones"] = relative_to(self.run_dir, outside)
        write_json(self.run_dir / "checkpoint.json", checkpoint)

        summary = self.analyze()["summary"]

        self.assert_escapes(summary["integrity_errors"], "milestone", "escape")
        self.assertEqual(summary["milestones"], [])

    def test_a_symlinked_milestone_journal_cannot_escape_the_run_directory(
        self,
    ) -> None:
        _snapshot, checkpoint, _external = make_managed_run(
            self.run_dir,
            tasks=("task-a",),
            harnesses=(SPORE,),
            attempts=1,
        )
        outside = self.root / "outside-milestones-target.jsonl"
        write_jsonl(outside, [{"event": "attempt_graded", "task": "task-a"}])
        link = self.run_dir / "linked-milestones.jsonl"
        try:
            link.symlink_to(outside)
        except OSError as error:
            self.skipTest(f"symlinks unavailable: {error}")

        checkpoint["milestones"] = "linked-milestones.jsonl"
        write_json(self.run_dir / "checkpoint.json", checkpoint)

        summary = self.analyze()["summary"]
        self.assert_escapes(summary["integrity_errors"], "milestone", "escape")
        self.assertEqual(summary["milestones"], [])


if __name__ == "__main__":
    unittest.main()
