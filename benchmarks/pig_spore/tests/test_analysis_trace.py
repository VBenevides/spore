"""Offline trace, token-accounting and cross-check tests for analysis.py."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from benchmarks.pig_spore import analysis
from support import (
    SPORE,
    agent_end,
    message_end,
    raw_turn_finished,
    raw_usage_event,
    tool_end,
    tool_start,
    usage,
    write_json,
    write_jsonl,
)


class TraceTestCase(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.agent = self.root / "agent"
        self.agent.mkdir()

    def trace(self, events) -> Path:
        return write_jsonl(self.agent / "stdout.jsonl", events)

    def raw(self, events) -> Path:
        return write_jsonl(self.agent / "spore-rpc.jsonl", events)

    def load(self, *, result=None, harness: str = SPORE):
        warnings: list[str] = []
        metrics, source = analysis.load_attempt_metrics(
            self.agent, harness=harness, result=result, warnings=warnings
        )
        return metrics, source, warnings


class CompleteTraceTests(TraceTestCase):
    def test_complete_trace_sums_every_token_counter(self) -> None:
        path = self.trace(
            [
                message_end(
                    usage(
                        input=100,
                        output=20,
                        cache_read=30,
                        cache_write=10,
                        reasoning=5,
                    )
                ),
                message_end(usage(input=50, output=5, cache_read=15, cache_write=5)),
                agent_end(),
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertTrue(parsed["available"])
        self.assertTrue(parsed["valid_json"])
        self.assertTrue(parsed["agent_end"])
        self.assertEqual(parsed["assistant_messages"], 2)
        self.assertEqual(parsed["malformed_lines"], 0)
        self.assertTrue(parsed["final_stop_ok"])
        self.assertTrue(parsed["usage_complete"])
        self.assertEqual(
            parsed["usage"],
            {
                "input": 150,
                "output": 25,
                "cacheRead": 45,
                "cacheWrite": 15,
                "reasoning": 5,
            },
        )
        self.assertEqual(
            parsed["usage_counts"],
            {
                "input": 2,
                "output": 2,
                "cacheRead": 2,
                "cacheWrite": 2,
                "reasoning": 1,
            },
        )
        self.assertEqual(parsed["final_stop_reason"], "stop")
        self.assertEqual(parsed["warnings"], [])

        metrics, source, warnings = self.load()
        self.assertEqual(source, "trace")
        self.assertEqual(warnings, [])
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertTrue(metrics["complete"])
        self.assertEqual(metrics["prompt_total"], 210)
        self.assertEqual(metrics["input_uncached"], 150)
        self.assertEqual(metrics["cache_read"], 45)
        self.assertEqual(metrics["cache_write"], 15)
        self.assertEqual(metrics["output"], 25)
        self.assertEqual(metrics["total_tokens"], 235)
        self.assertEqual(metrics["reasoning"], 5)
        self.assertTrue(metrics["trace_available"])

    def test_zero_token_counters_are_preserved_not_treated_as_missing(self) -> None:
        path = self.trace(
            [
                message_end(usage(input=0, output=0, cache_read=0, cache_write=0)),
                agent_end(),
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertTrue(parsed["agent_end"])
        self.assertTrue(parsed["usage_complete"])
        self.assertEqual(
            parsed["usage_counts"],
            {
                "input": 1,
                "output": 1,
                "cacheRead": 1,
                "cacheWrite": 1,
                "reasoning": 0,
            },
        )
        self.assertEqual(parsed["usage"]["input"], 0)
        self.assertIsNone(parsed["usage"]["reasoning"])

    def test_tool_calls_are_counted_by_reported_completion(self) -> None:
        path = self.trace(
            [
                tool_start("t1", "read"),
                tool_start("t2", "bash"),
                tool_start("t3", "read"),
                tool_end("t1", is_error=False),
                tool_end("t2", is_error=True),
                tool_end("orphan", is_error=False),
                message_end(usage(input=1, output=2, cache_read=3, cache_write=4)),
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertEqual(parsed["tool_starts"], 3)
        self.assertEqual(parsed["tool_ends"], 3)
        self.assertEqual(parsed["orphan_tool_ends"], 1)
        tools = parsed["tools"]
        assert tools is not None
        self.assertEqual(
            tools["read"],
            {
                "fired": 2,
                "succeeded": 1,
                "failed": 0,
                "unfinished": 1,
                "success_rate": 1.0,
            },
        )
        self.assertEqual(
            tools["bash"],
            {
                "fired": 1,
                "succeeded": 0,
                "failed": 1,
                "unfinished": 0,
                "success_rate": 0.0,
            },
        )

    def test_a_missing_tool_result_counts_as_unfinished(self) -> None:
        path = self.trace(
            [
                tool_start("t1", "read"),
                tool_end("t1", is_error=None),
            ]
        )
        parsed = analysis.parse_trace(path)
        tools = parsed["tools"]
        assert tools is not None
        self.assertEqual(tools["read"]["unfinished"], 1)
        self.assertIsNone(tools["read"]["success_rate"])


class PartialAndMalformedTraceTests(TraceTestCase):
    def test_partial_usage_is_flagged_incomplete_and_missing_values_stay_unknown(
        self,
    ) -> None:
        path = self.trace(
            [
                message_end(usage(input=100, output=10, cache_read=20, cache_write=5)),
                message_end({"output": 7}),
                agent_end(),
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertTrue(parsed["agent_end"])
        self.assertTrue(parsed["final_stop_ok"])
        self.assertEqual(parsed["assistant_messages"], 2)
        self.assertFalse(parsed["usage_complete"])
        self.assertTrue(
            any("complete token usage" in warning for warning in parsed["warnings"])
        )
        self.assertEqual(
            parsed["usage_counts"],
            {
                "input": 1,
                "output": 2,
                "cacheRead": 1,
                "cacheWrite": 1,
                "reasoning": 0,
            },
        )
        self.assertEqual(parsed["usage"]["input"], 100)
        self.assertEqual(parsed["usage"]["output"], 17)
        self.assertEqual(parsed["usage"]["cacheRead"], 20)
        self.assertEqual(parsed["usage"]["cacheWrite"], 5)
        self.assertIsNone(parsed["usage"]["reasoning"])

        metrics, source, warnings = self.load()
        self.assertEqual(source, "trace")
        self.assertTrue(any("complete token usage" in warning for warning in warnings))
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertEqual(metrics["input_uncached"], 100)
        self.assertEqual(metrics["output"], 17)
        self.assertEqual(metrics["cache_read"], 20)
        self.assertEqual(metrics["cache_write"], 5)

    def test_a_failed_final_stop_reason_is_not_complete(self) -> None:
        path = self.trace(
            [
                message_end(
                    usage(input=10, output=2, cache_read=3, cache_write=1),
                    stop_reason="error",
                ),
                agent_end(),
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertTrue(parsed["agent_end"])
        self.assertFalse(parsed["final_stop_ok"])
        self.assertEqual(parsed["final_stop_reason"], "error")
        self.assertFalse(parsed["usage_complete"])
        self.assertTrue(
            any("not a clean 'stop'" in warning for warning in parsed["warnings"])
        )

        metrics, source, warnings = self.load()
        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertTrue(any("not a clean 'stop'" in warning for warning in warnings))

    def test_a_trace_without_agent_end_is_not_complete(self) -> None:
        path = self.trace(
            [message_end(usage(input=10, output=2, cache_read=3, cache_write=1))]
        )
        parsed = analysis.parse_trace(path)

        self.assertFalse(parsed["agent_end"])
        self.assertTrue(parsed["final_stop_ok"])
        self.assertFalse(parsed["usage_complete"])
        self.assertTrue(
            any("no agent_end" in warning for warning in parsed["warnings"])
        )

    def test_assistant_messages_without_usage_are_not_usable(self) -> None:
        path = self.trace([message_end(None), agent_end()])
        parsed = analysis.parse_trace(path)

        self.assertTrue(parsed["agent_end"])
        self.assertEqual(parsed["assistant_messages"], 1)
        self.assertFalse(parsed["usage_complete"])
        self.assertTrue(all(value is None for value in parsed["usage"].values()))
        self.assertTrue(
            any("complete token usage" in warning for warning in parsed["warnings"])
        )

        metrics, source, warnings = self.load()
        self.assertIsNone(metrics)
        self.assertIsNone(source)
        self.assertTrue(any("complete token usage" in warning for warning in warnings))

    def test_malformed_and_non_object_lines_are_counted_without_losing_valid_usage(
        self,
    ) -> None:
        path = self.trace(
            [
                message_end(usage(input=10, output=2, cache_read=3, cache_write=1)),
                agent_end(),
                "{not json",
                "[]",
                '{"type":"message_end",',
                "",
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertTrue(parsed["available"])
        self.assertFalse(parsed["valid_json"])
        self.assertTrue(parsed["agent_end"])
        self.assertEqual(parsed["assistant_messages"], 1)
        self.assertEqual(parsed["malformed_lines"], 3)
        self.assertFalse(parsed["usage_complete"])
        self.assertEqual(parsed["usage"]["input"], 10)
        self.assertEqual(parsed["usage"]["output"], 2)
        self.assertTrue(
            any("malformed" in warning for warning in parsed["warnings"]),
            parsed["warnings"],
        )

        metrics, source, warnings = self.load()
        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertTrue(any("malformed" in warning for warning in warnings))

    def test_unreadable_trace_is_reported_as_unavailable(self) -> None:
        missing = self.root / "does-not-exist.jsonl"
        parsed = analysis.parse_trace(missing)

        self.assertFalse(parsed["available"])
        self.assertTrue(parsed["warnings"])
        self.assertIn("unreadable", parsed["warnings"][0])

    def test_a_fully_malformed_trace_falls_back_to_metrics_json(self) -> None:
        self.trace(["{not json", "[]"])
        write_json(
            self.agent / "metrics.json",
            {
                "input_tokens": 100,
                "output_tokens": 10,
                "cache_read_tokens": 20,
                "cache_write_tokens": 5,
                "total_input_tokens": 125,
            },
        )

        metrics, source, warnings = self.load()
        self.assertEqual(source, "metrics_json")
        self.assertTrue(any("malformed" in warning for warning in warnings))
        self.assertTrue(any("no terminal evidence" in warning for warning in warnings))
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertEqual(metrics["input_uncached"], 100)
        self.assertEqual(metrics["cache_read"], 20)
        self.assertEqual(metrics["cache_write"], 5)
        self.assertEqual(metrics["prompt_total"], 125)
        self.assertEqual(metrics["output"], 10)
        self.assertEqual(metrics["total_tokens"], 135)


class RawSporeUsageTests(TraceTestCase):
    def test_raw_usage_reports_uncached_input_and_raw_prompt_total(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=1000,
                    output_tokens=50,
                    cache_read_tokens=300,
                    cache_write_tokens=100,
                ),
                raw_turn_finished(),
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertTrue(parsed["available"])
        self.assertTrue(parsed["valid_json"])
        self.assertTrue(parsed["turn_finished"])
        self.assertEqual(parsed["turn_finished_status"], "completed")
        self.assertTrue(parsed["terminal_complete"])
        self.assertEqual(parsed["prompt_total"], 1000)
        self.assertEqual(parsed["events"], 1)
        self.assertEqual(parsed["malformed_lines"], 0)
        self.assertEqual(parsed["warnings"], [])
        self.assertEqual(
            parsed["usage"],
            {
                "input": 600,
                "output": 50,
                "cacheRead": 300,
                "cacheWrite": 100,
                "reasoning": None,
            },
        )
        self.assertEqual(
            parsed["usage_counts"],
            {"input": 1, "output": 1, "cacheRead": 1, "cacheWrite": 1},
        )

    def test_raw_cache_tokens_above_prompt_total_are_rejected(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=100,
                    output_tokens=10,
                    cache_read_tokens=80,
                    cache_write_tokens=30,
                ),
                raw_turn_finished(),
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertFalse(parsed["available"])
        self.assertTrue(parsed["terminal_complete"])
        self.assertTrue(
            any(
                "greater than input tokens" in warning for warning in parsed["warnings"]
            )
        )
        self.assertNotIn("usage", parsed)

    def test_raw_malformed_lines_are_counted_and_warned(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=100,
                    output_tokens=10,
                    cache_read_tokens=20,
                    cache_write_tokens=5,
                ),
                raw_turn_finished(),
                "{not json",
                "[]",
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertFalse(parsed["available"])
        self.assertFalse(parsed["valid_json"])
        self.assertTrue(parsed["terminal_complete"])
        self.assertEqual(parsed["malformed_lines"], 2)
        self.assertNotIn("prompt_total", parsed)
        self.assertTrue(any("malformed" in warning for warning in parsed["warnings"]))

    def test_raw_log_without_usage_events_is_unavailable(self) -> None:
        path = self.raw([{"params": {"event": "started"}}, raw_turn_finished()])
        parsed = analysis.parse_spore_raw(path)

        self.assertFalse(parsed["available"])
        self.assertTrue(parsed["terminal_complete"])
        self.assertIn("no usage events", parsed["warnings"][0])

    def test_raw_log_without_a_terminal_turn_finished_is_incomplete(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=100,
                    output_tokens=10,
                    cache_read_tokens=20,
                    cache_write_tokens=5,
                )
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertFalse(parsed["available"])
        self.assertFalse(parsed["turn_finished"])
        self.assertFalse(parsed["terminal_complete"])
        self.assertTrue(
            any(
                "no terminal turn_finished" in warning for warning in parsed["warnings"]
            )
        )

    def test_raw_failed_turn_finished_is_not_complete(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=100,
                    output_tokens=10,
                    cache_read_tokens=20,
                    cache_write_tokens=5,
                ),
                raw_turn_finished("failed"),
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertFalse(parsed["available"])
        self.assertTrue(parsed["turn_finished"])
        self.assertEqual(parsed["turn_finished_status"], "failed")
        self.assertFalse(parsed["terminal_complete"])
        self.assertTrue(
            any("not 'completed'" in warning for warning in parsed["warnings"])
        )

    def test_raw_usage_without_required_input_or_output_is_unavailable(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=None,
                    output_tokens=None,
                    cache_read_tokens=20,
                    cache_write_tokens=5,
                ),
                raw_turn_finished(),
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertFalse(parsed["available"])
        self.assertTrue(parsed["terminal_complete"])
        self.assertNotIn("usage", parsed)
        self.assertTrue(
            any(
                "required" in warning and "input_tokens" in warning
                for warning in parsed["warnings"]
            ),
            parsed["warnings"],
        )

    def test_raw_usage_defaults_absent_optional_cache_counters_to_zero(self) -> None:
        path = self.raw(
            [
                raw_usage_event(
                    input_tokens=100,
                    output_tokens=10,
                    cache_read_tokens=None,
                    cache_write_tokens=None,
                ),
                raw_turn_finished(),
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertTrue(parsed["available"])
        self.assertEqual(parsed["prompt_total"], 100)
        self.assertEqual(
            parsed["usage"],
            {
                "input": 100,
                "output": 10,
                "cacheRead": 0,
                "cacheWrite": 0,
                "reasoning": None,
            },
        )
        self.assertEqual(
            parsed["usage_counts"],
            {"input": 1, "output": 1, "cacheRead": 1, "cacheWrite": 1},
        )


class MetricsFallbackTests(TraceTestCase):
    def test_metrics_json_uses_the_explicit_prompt_total(self) -> None:
        path = write_json(
            self.agent / "metrics.json",
            {
                "input_tokens": 600,
                "output_tokens": 50,
                "cache_read_tokens": 300,
                "cache_write_tokens": 100,
                "total_input_tokens": 1000,
            },
        )
        parsed = analysis.metrics_from_json(path)

        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertEqual(parsed["prompt_total"], 1000)
        self.assertEqual(parsed["usage"]["input"], 600)
        self.assertEqual(parsed["usage"]["cacheRead"], 300)
        self.assertEqual(parsed["usage"]["cacheWrite"], 100)
        self.assertEqual(parsed["usage"]["output"], 50)

    def test_metrics_json_derives_prompt_total_when_absent(self) -> None:
        path = write_json(
            self.agent / "metrics.json",
            {
                "input_tokens": 600,
                "output_tokens": 50,
                "cache_read_tokens": 300,
                "cache_write_tokens": 100,
            },
        )
        parsed = analysis.metrics_from_json(path)

        self.assertIsNotNone(parsed)
        assert parsed is not None
        self.assertEqual(parsed["prompt_total"], 1000)

    def test_metrics_json_completeness_requires_all_numeric_counters(self) -> None:
        self.trace([message_end(None), agent_end()])
        write_json(
            self.agent / "metrics.json",
            {
                "input_tokens": 600,
                "output_tokens": 50,
                "cache_read_tokens": 300,
                "total_input_tokens": 900,
            },
        )

        metrics, source, warnings = self.load()

        self.assertEqual(source, "metrics_json")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertIsNone(metrics["cache_write"])
        self.assertTrue(
            any("missing numeric" in warning for warning in warnings), warnings
        )

    def test_metrics_json_is_complete_with_all_counters_and_terminal_trace(
        self,
    ) -> None:
        self.trace([message_end(None), agent_end()])
        write_json(
            self.agent / "metrics.json",
            {
                "input_tokens": 600,
                "output_tokens": 50,
                "cache_read_tokens": 300,
                "cache_write_tokens": 100,
                "total_input_tokens": 1000,
            },
        )

        metrics, source, warnings = self.load()

        self.assertEqual(source, "metrics_json")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertTrue(metrics["complete"])
        self.assertEqual(metrics["prompt_total"], 1000)
        self.assertEqual(metrics["total_tokens"], 1050)
        self.assertFalse(any("missing numeric" in warning for warning in warnings))

    def test_result_stats_estimate_uncached_input_and_leave_cache_write_unknown(
        self,
    ) -> None:
        stats = analysis.result_stats(
            {
                "agent_result": {
                    "n_input_tokens": 1000,
                    "n_output_tokens": 50,
                    "n_cache_tokens": 300,
                }
            }
        )

        self.assertIsNotNone(stats)
        assert stats is not None
        self.assertEqual(stats["prompt_total"], 1000)
        self.assertEqual(stats["usage"]["input"], 700)
        self.assertEqual(stats["usage"]["cacheRead"], 300)
        self.assertIsNone(stats["usage"]["cacheWrite"])
        self.assertEqual(stats["usage"]["output"], 50)
        self.assertTrue(
            any("cache write is unknown" in item for item in stats["warnings"])
        )

    def test_missing_or_invalid_metrics_json_returns_none(self) -> None:
        self.assertIsNone(analysis.metrics_from_json(self.agent / "missing.json"))
        invalid = self.agent / "invalid.json"
        invalid.write_text("{not json")
        self.assertIsNone(analysis.metrics_from_json(invalid))
        array = write_json(self.agent / "array.json", [])
        self.assertIsNone(analysis.metrics_from_json(array))


class CrossCheckTests(TraceTestCase):
    def write_matching_trace_and_raw(self, *, raw_output: int = 50) -> None:
        self.trace(
            [
                message_end(
                    usage(
                        input=600,
                        output=50,
                        cache_read=300,
                        cache_write=100,
                    )
                ),
                agent_end(),
            ]
        )
        self.raw(
            [
                raw_usage_event(
                    input_tokens=1000,
                    output_tokens=raw_output,
                    cache_read_tokens=300,
                    cache_write_tokens=100,
                ),
                raw_turn_finished(),
            ]
        )

    def test_matching_spore_trace_and_raw_usage_are_marked_as_a_match(self) -> None:
        self.write_matching_trace_and_raw()
        metrics, source, warnings = self.load()

        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertEqual(metrics["spore_raw_cross_check"], "match")
        self.assertFalse(any("differs" in warning for warning in warnings))
        self.assertFalse(any("differs" in warning for warning in metrics["warnings"]))

    def test_mismatched_spore_usage_emits_a_warning_and_no_match_marker(self) -> None:
        self.write_matching_trace_and_raw(raw_output=51)
        metrics, source, warnings = self.load()

        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertEqual(metrics.get("spore_raw_cross_check"), "mismatch")
        self.assertFalse(metrics["complete"])
        combined = [*warnings, *metrics["warnings"]]
        self.assertTrue(
            any(
                "differs from raw protocol usage" in warning and "output" in warning
                for warning in combined
            ),
            combined,
        )

    def test_cross_check_is_only_performed_for_spore(self) -> None:
        self.write_matching_trace_and_raw(raw_output=51)
        metrics, source, _warnings = self.load(harness="pig-plugins (minimal)")

        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertNotIn("spore_raw_cross_check", metrics)

    def test_a_complete_trace_is_downgraded_by_a_malformed_raw_log(self) -> None:
        self.trace(
            [
                message_end(
                    usage(input=600, output=50, cache_read=300, cache_write=100)
                ),
                agent_end(),
            ]
        )
        self.raw(
            [
                raw_usage_event(
                    input_tokens=1000,
                    output_tokens=50,
                    cache_read_tokens=300,
                    cache_write_tokens=100,
                ),
                raw_turn_finished(),
                "{not json",
            ]
        )
        metrics, source, warnings = self.load()

        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertEqual(metrics["spore_raw_cross_check"], "raw_incomplete")
        self.assertEqual(metrics["prompt_total"], 1000)
        self.assertEqual(metrics["input_uncached"], 600)
        self.assertEqual(metrics["cache_read"], 300)
        self.assertEqual(metrics["cache_write"], 100)
        self.assertEqual(metrics["output"], 50)
        combined = [*warnings, *metrics["warnings"]]
        self.assertTrue(
            any(
                "normalized trace claims complete usage" in warning
                and "malformed" in warning
                for warning in combined
            ),
            combined,
        )

    def test_a_complete_trace_is_downgraded_by_a_failed_raw_terminal(self) -> None:
        self.trace(
            [
                message_end(
                    usage(input=600, output=50, cache_read=300, cache_write=100)
                ),
                agent_end(),
            ]
        )
        self.raw(
            [
                raw_usage_event(
                    input_tokens=1000,
                    output_tokens=50,
                    cache_read_tokens=300,
                    cache_write_tokens=100,
                ),
                raw_turn_finished("failed"),
            ]
        )
        metrics, source, warnings = self.load()

        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertFalse(metrics["complete"])
        self.assertEqual(metrics["spore_raw_cross_check"], "raw_incomplete")
        self.assertEqual(metrics["prompt_total"], 1000)
        combined = [*warnings, *metrics["warnings"]]
        self.assertTrue(
            any(
                "normalized trace claims complete usage" in warning
                and "not 'completed'" in warning
                for warning in combined
            ),
            combined,
        )


if __name__ == "__main__":
    unittest.main()


class ObservationTests(TraceTestCase):
    def test_trace_counts_reasoning_requests_and_failure_classes(self) -> None:
        path = self.trace(
            [
                {"type": "request_started"},
                {"type": "reasoning_delta", "text": "abc"},
                {
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "thinking_delta",
                        "delta": "de",
                    },
                },
                {
                    "type": "tool_execution_start",
                    "toolCallId": "1",
                    "toolName": "bash",
                    "args": {"command": "grep missing file"},
                },
                {
                    "type": "tool_execution_end",
                    "toolCallId": "1",
                    "isError": False,
                    "result": "status: no_match\nexit_code: 1\n",
                },
                {
                    "type": "tool_execution_start",
                    "toolCallId": "2",
                    "toolName": "bash",
                    "args": {"command": "pytest -q"},
                },
                {
                    "type": "tool_execution_end",
                    "toolCallId": "2",
                    "isError": True,
                    "result": "execution failed: exit_code: 1\n",
                },
                {"type": "request_started"},
                message_end(usage(input=100, output=10)),
                agent_end(),
            ]
        )
        parsed = analysis.parse_trace(path)

        self.assertEqual(parsed["requests"], 2)
        self.assertEqual(parsed["thinking_events"], 2)
        self.assertEqual(parsed["thinking_chars"], 5)
        self.assertEqual(parsed["failed_tool_calls"], 2)
        self.assertEqual(parsed["tool_failure_classes"]["no_match"], 1)
        self.assertEqual(parsed["tool_failure_classes"]["real_failure"], 1)

    def test_spore_raw_counts_reasoning_requests_and_failures(self) -> None:
        path = self.raw(
            [
                {
                    "jsonrpc": "2.0",
                    "params": {"event": "request_started", "data": {"request_id": 1}},
                },
                {
                    "jsonrpc": "2.0",
                    "params": {"event": "reasoning_delta", "data": {"text": "abc"}},
                },
                {
                    "jsonrpc": "2.0",
                    "params": {
                        "event": "tool_started",
                        "data": {"id": "1", "arguments": {"command": "grep"}},
                    },
                },
                {
                    "jsonrpc": "2.0",
                    "params": {
                        "event": "tool_finished",
                        "data": {
                            "id": "1",
                            "is_error": False,
                            "output": "status: no_match\nexit_code: 1\n",
                        },
                    },
                },
                raw_usage_event(input_tokens=100, output_tokens=10),
                raw_turn_finished(),
            ]
        )
        parsed = analysis.parse_spore_raw(path)

        self.assertTrue(parsed["available"])
        self.assertEqual(parsed["requests"], 1)
        self.assertEqual(parsed["thinking_events"], 1)
        self.assertEqual(parsed["thinking_chars"], 3)
        self.assertEqual(parsed["failed_tool_calls"], 1)
        self.assertEqual(parsed["tool_failure_classes"]["no_match"], 1)

    def test_diff_splits_product_and_test_files(self) -> None:
        path = self.agent / "git.diff"
        path.write_text(
            "diff --git a/src/a.py b/src/a.py\n"
            "diff --git a/test/x.py b/test/x.py\n"
            "diff --git a/tests/y.py b/tests/y.py\n"
            "diff --git a/test-space/z.py b/test-space/z.py\n"
            "diff --git a/docs/readme.md b/docs/readme.md\n"
        )
        product, test = analysis._changed_files_from_diff(path)
        self.assertEqual(product, ["docs/readme.md", "src/a.py"])
        self.assertEqual(test, ["test-space/z.py", "test/x.py", "tests/y.py"])

    def test_load_attempt_metrics_exposes_observation_fields(self) -> None:
        self.trace(
            [
                {"type": "request_started"},
                {"type": "reasoning_delta", "text": "abc"},
                message_end(
                    usage(
                        input=100,
                        output=10,
                        cache_read=0,
                        cache_write=0,
                    )
                ),
                agent_end(),
            ]
        )
        (self.agent / "git.diff").write_text(
            "diff --git a/src/a.py b/src/a.py\ndiff --git a/test/x.py b/test/x.py\n"
        )
        metrics, source, warnings = self.load()
        self.assertEqual(source, "trace")
        self.assertIsNotNone(metrics)
        assert metrics is not None
        self.assertEqual(metrics["requests"], 1)
        self.assertEqual(metrics["thinking_chars"], 3)
        self.assertEqual(metrics["product_files_changed"], ["src/a.py"])
        self.assertEqual(metrics["test_files_changed"], ["test/x.py"])
        self.assertEqual(warnings, [])
