#!/usr/bin/env python3
"""Attribute Spore wall time to named stages.

Runs one-shot and interactive turns with SPORE_TRACE set, then assigns every
moment of each measured window to one stage and ranks the stages.

    python3 benchmarks/trace_report.py --spore build/go --output /tmp/spore-trace
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import itertools

import pi_bolt

# When stages of the two processes overlap, the first name in this list gets the
# time. Specific work comes before the spans that contain it.
PRIORITY = (
    "journal_sync",
    "journal_write",
    "tool_run",
    "request_build",
    "frame_paint",
    "context",
    "provider_stream",
    "protocol_transfer",
    "frame_wait",
    "turn_finish",
    "turn_setup",
    "startup",
    "process_launch",
)
# A window starts at the latest start mark before its end mark.
WINDOWS = {
    "startup": ("client_start", "ready_shown"),
    "turn": ("prompt_sent", "turn_shown"),
}
UNNAMED = "unattributed"


def parse(path):
    """Return the spans and the CPU records of one trace file."""
    spans, cpu = [], []
    for line in Path(path).read_text().splitlines():
        try:
            record = json.loads(line)
        except ValueError:
            continue  # a process died during a write
        if "stage" in record:
            spans.append(
                (record["stage"], record["start"], record["end"], record["pid"])
            )
        elif "cpu_ns" in record:
            cpu.append((record["process"], record["cpu_ns"]))
    return spans, cpu


def with_launch(spans):
    """Add the time from the client start to the first server span.

    It holds the exec of the server and the start of its runtime, which no code
    in the server can time."""
    out = list(spans)
    client = [(start, pid) for stage, start, _, pid in spans if stage == "client_start"]
    for begun, pid in client:
        first = min(
            (
                start
                for stage, start, _, other in spans
                if other != pid and stage == "startup"
            ),
            default=None,
        )
        if first is not None and first > begun:
            out.append(("process_launch", begun, first, pid))
    return out


def windows(spans, start_mark, end_mark):
    marks = sorted(
        (start, stage)
        for stage, start, _, _ in spans
        if stage in (start_mark, end_mark)
    )
    begun = None
    for time, stage in marks:
        if stage == start_mark:
            begun = time
        elif begun is not None:
            yield begun, time
            begun = None


def attribute(spans, begin, end):
    """Split one window into stage times. The times add up to the window."""
    inside = [
        (max(start, begin), min(stop, end), stage)
        for stage, start, stop, _ in spans
        if stage in PRIORITY and stop > begin and start < end
    ]
    edges = sorted(
        {begin, end, *(x for start, stop, _ in inside for x in (start, stop))}
    )
    result = dict.fromkeys((*PRIORITY, UNNAMED), 0)
    inside.sort()
    active, following = [], 0
    for left, right in itertools.pairwise(edges):
        while following < len(inside) and inside[following][0] <= left:
            active.append(inside[following])
            following += 1
        active = [span for span in active if span[1] > left]
        stages = {stage for _, _, stage in active}
        result[next((name for name in PRIORITY if name in stages), UNNAMED)] += (
            right - left
        )
    return result


def summarize(traces):
    """Rank the stages of each window kind over several trace files."""
    totals = {name: {"wall_ns": 0, "windows": 0, "stages": {}} for name in WINDOWS}
    cpu = {}
    for spans, records in traces:
        spans = with_launch(spans)
        for kind, marks in WINDOWS.items():
            for begin, end in windows(spans, *marks):
                total = totals[kind]
                total["wall_ns"] += end - begin
                total["windows"] += 1
                for stage, value in attribute(spans, begin, end).items():
                    total["stages"][stage] = total["stages"].get(stage, 0) + value
        for process, value in records:
            cpu[process] = cpu.get(process, 0) + value
    report = {
        "cpu_ms_per_run": {k: v / 1e6 / len(traces) for k, v in cpu.items()}
        if traces
        else {}
    }
    for kind, total in totals.items():
        if not total["windows"]:
            continue
        wall = total["wall_ns"]
        stages = sorted(
            ((value, name) for name, value in total["stages"].items() if value),
            reverse=True,
        )
        report[kind] = {
            "windows": total["windows"],
            "wall_ms": wall / total["windows"] / 1e6,
            "named_share": 1 - total["stages"].get(UNNAMED, 0) / wall,
            "stages": [
                {
                    "stage": name,
                    "ms": value / total["windows"] / 1e6,
                    "share": value / wall,
                }
                for value, name in stages
            ],
        }
    return report


def collect(spore, directory, runs):
    """Run both workloads with tracing on and return their parsed traces."""
    result = {}
    with pi_bolt.start_server("") as (_, port, certificate):
        for workload in ("oneshot", "interactive"):
            traces = []
            for index in range(runs):
                root = Path(directory) / f"{workload}-{index}"
                tool = pi_bolt.Tool("spore", root, port, None, spore, certificate)
                tool.env["SPORE_TRACE"] = str(root / "trace.jsonl")
                if workload == "oneshot":
                    tool.oneshot()
                else:
                    run_interactive(tool)
                traces.append(parse(root / "trace.jsonl"))
                shutil.rmtree(root)
            result[workload] = traces
    return result


def run_interactive(tool):
    """Submit five prompts, then leave so both processes can record CPU time."""
    terminal = pi_bolt.Terminal(tool.interactive_command(), tool.work, tool.env)
    try:
        terminal.visible("fake-model")
        terminal.settle(0.5)
        for number in range(1, 6):
            pi_bolt.submit(terminal, pi_bolt.PROMPT, number)
        os.write(terminal.master, b"\x04")
        while terminal.process.poll() is None:
            terminal.drain(0.05)
    finally:
        terminal.close()


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--spore", type=Path, default=Path("build/go"))
    parser.add_argument(
        "--output", type=Path, required=True, help="new result directory"
    )
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument(
        "--state-root",
        type=Path,
        help="parent of the temporary state, to compare file systems",
    )
    options = parser.parse_args(argv)
    spore = options.spore.resolve()
    for name in ("spore-tui", "spore-server"):
        if not (spore / name).is_file():
            raise SystemExit(f"missing executable: {spore / name}")
    output = options.output.resolve()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(
        prefix="trace-", dir=options.state_root
    ) as directory:
        filesystem = subprocess.run(
            ["findmnt", "-no", "FSTYPE", "-T", directory],
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()
        traces = collect(spore, directory, options.runs)
    report = {
        "state_filesystem": filesystem,
        "load": os.getloadavg(),
        "workloads": {name: summarize(rows) for name, rows in traces.items()},
    }
    (output / "report.json").write_text(json.dumps(report, indent=1))
    for name, data in report["workloads"].items():
        cpu = ", ".join(
            f"{k} {v:.1f} ms" for k, v in sorted(data["cpu_ms_per_run"].items())
        )
        print(f"\n{name} (state on {filesystem}); CPU per run: {cpu}")
        for kind in WINDOWS:
            if kind not in data:
                continue
            window = data[kind]
            print(
                f"  {kind}: {window['windows']} windows, wall {window['wall_ms']:.2f} ms, "
                f"named {window['named_share']:.1%}"
            )
            for row in window["stages"]:
                print(f"    {row['stage']:18} {row['ms']:8.2f} ms {row['share']:6.1%}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
