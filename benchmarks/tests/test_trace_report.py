"""Offline tests for the stage attribution. No product binaries are needed."""

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parents[1] / "trace_report.py"
SPEC = importlib.util.spec_from_file_location("trace_report", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("Cannot load the trace report module.")
trace_report = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(trace_report)

MS = 1_000_000


def span(stage, start, end, pid):
    return stage, start * MS, end * MS, pid


class TraceReportTests(unittest.TestCase):
    def test_overlap_is_counted_once_and_cpu_stays_apart(self):
        # The client is at pid 1 and the server at pid 2. Their spans overlap.
        spans = [
            span("prompt_sent", 0, 0, 1),
            span("provider_stream", 1, 6, 2),
            span("journal_sync", 2, 3, 2),
            span("frame_paint", 4, 8, 1),
            span("protocol_transfer", 5, 9, 1),
            span("turn_shown", 10, 10, 1),
        ]
        summary = trace_report.summarize(
            [(spans, [("client", 7 * MS), ("server", 8 * MS)])]
        )
        turn = summary["turn"]
        stages = {row["stage"]: row["ms"] for row in turn["stages"]}
        self.assertEqual(
            stages,
            {
                "journal_sync": 1,
                "provider_stream": 2,
                "frame_paint": 4,
                "protocol_transfer": 1,
                "unattributed": 2,
            },
        )
        self.assertEqual(sum(stages.values()), turn["wall_ms"])
        self.assertAlmostEqual(turn["named_share"], 0.8)
        self.assertEqual(
            [row["ms"] for row in turn["stages"]], sorted(stages.values(), reverse=True)
        )
        self.assertEqual(summary["cpu_ms_per_run"], {"client": 7, "server": 8})

    def test_launch_time_is_between_the_two_processes(self):
        spans = [
            span("client_start", 0, 0, 1),
            span("startup", 0, 1, 1),
            span("startup", 4, 9, 2),
            span("ready_shown", 10, 10, 1),
        ]
        startup = trace_report.summarize([(spans, [])])["startup"]
        stages = {row["stage"]: row["ms"] for row in startup["stages"]}
        self.assertEqual(stages["process_launch"], 3)

    def test_filesystem_lookup_passes_the_state_path_without_a_shell(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            state = root / "state'with spaces"
            state.mkdir()
            for name in ("spore-server", "spore-tui"):
                (root / name).touch()
            output = root / "report"
            completed = trace_report.subprocess.CompletedProcess(
                [], 0, stdout="tmpfs\n"
            )
            with (
                mock.patch.object(
                    trace_report.subprocess, "run", return_value=completed
                ) as run,
                mock.patch.object(trace_report, "collect", return_value={}),
            ):
                result = trace_report.main(
                    [
                        "--spore",
                        str(root),
                        "--output",
                        str(output),
                        "--state-root",
                        str(state),
                    ]
                )
            self.assertEqual(result, 0)
            command = run.call_args.args[0]
            self.assertEqual(command[:4], ["findmnt", "-no", "FSTYPE", "-T"])
            self.assertEqual(Path(command[4]).parent, state)
            run.assert_called_once_with(
                command, check=True, capture_output=True, text=True
            )
            report = json.loads((output / "report.json").read_text())
            self.assertEqual(report["state_filesystem"], "tmpfs")

    def test_filesystem_lookup_failure_stops_the_report(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ("spore-server", "spore-tui"):
                (root / name).touch()
            error = trace_report.subprocess.CalledProcessError(1, "findmnt")
            with (
                mock.patch.object(trace_report.subprocess, "run", side_effect=error),
                mock.patch.object(trace_report, "collect") as collect,
                self.assertRaises(trace_report.subprocess.CalledProcessError),
            ):
                trace_report.main(
                    ["--spore", str(root), "--output", str(root / "report")]
                )
            collect.assert_not_called()
            self.assertFalse((root / "report" / "report.json").exists())

    def test_parse_skips_a_cut_line_and_keeps_no_extra_fields(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "trace.jsonl"
            path.write_text(
                json.dumps(
                    {
                        "pid": 1,
                        "stage": "tool_run",
                        "start": 1,
                        "end": 2,
                        "text": "secret",
                    }
                )
                + '\n{"pid":1,"stage":"tool_r\n'
                + json.dumps({"pid": 1, "process": "server", "cpu_ns": 5})
                + "\n"
            )
            spans, cpu = trace_report.parse(path)
        self.assertEqual(spans, [("tool_run", 1, 2, 1)])
        self.assertEqual(cpu, [("server", 5)])


if __name__ == "__main__":
    unittest.main()
