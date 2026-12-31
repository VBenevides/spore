"""Measure isolated Linux TUI processes. No live provider calls are required."""

import argparse
import base64
import fcntl
import hashlib
import json
import math
import os
import platform
import pty
import re
import select
import signal
import statistics
import struct
import subprocess
import termios
import time
import zlib
from pathlib import Path


def percentile(values, fraction):
    return sorted(values)[max(0, math.ceil(len(values) * fraction) - 1)]


def process_tree(pid):
    found = {pid}
    for task in Path(f"/proc/{pid}/task").glob("*"):
        try:
            children = (task / "children").read_text().split()
        except OSError:
            continue
        for child in children:
            found.update(process_tree(int(child)))
    return found


def memory(pid):
    result = []
    for child in process_tree(pid):
        try:
            status = Path(f"/proc/{child}/status").read_text().splitlines()
            fields = {
                line.split(":", 1)[0]: line.split(":", 1)[1].strip() for line in status
            }
            rollup = Path(f"/proc/{child}/smaps_rollup").read_text().splitlines()
            pss = next(
                int(line.split()[1]) for line in rollup if line.startswith("Pss:")
            )
            stat = Path(f"/proc/{child}/stat").read_text().rsplit(")", 1)[1].split()
            result.append(
                {
                    "pid": child,
                    "name": fields["Name"],
                    "rss_kib": int(fields["VmRSS"].split()[0]),
                    "pss_kib": pss,
                    "high_water_rss_kib": int(fields["VmHWM"].split()[0]),
                    "cpu_ticks": int(stat[11]) + int(stat[12]),
                }
            )
        except (OSError, KeyError, StopIteration, ValueError):
            continue
    return result


def synthetic_png():
    def chunk(kind, data):
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data))
        )

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(b"\x00\x00\x00\x00\x00"))
        + chunk(b"IEND", b"")
    )


def launch_environment(home, runtime_options=None):
    environment = {
        key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL") if key in os.environ
    }
    environment.update(
        HOME=str(home),
        XDG_CONFIG_HOME=str(home / ".config"),
        XDG_CACHE_HOME=str(home / ".cache"),
        TERM="xterm-256color",
        COLUMNS="120",
        LINES="30",
        NO_COLOR="1",
        GOMAXPROCS="4",
        TOKIO_WORKER_THREADS="4",
    )
    if runtime_options:
        if not set(runtime_options).issubset({"GOGC", "GOMEMLIMIT"}):
            raise ValueError("unsupported runtime experiment setting")
        environment.update(runtime_options)
    return environment


def journal(
    path, turns, text, tools=False, metadata=False, images=False, workspace=None
):
    records = [
        {
            "type": "session",
            "workspace": str(workspace or path.parent),
            "page_context_version": 1,
        }
    ]
    for index in range(turns):
        user = {"role": "user", "text": f"prompt {index}"}
        if images:
            user["images"] = [
                {
                    "media_type": "image/png",
                    "data": base64.b64encode(synthetic_png()).decode(),
                    "source": "fixture.png",
                }
            ]
        records.append({"type": "message", "message": user})
        message = {"role": "assistant", "text": text}
        if metadata:
            message["provider_data"] = {"perf_payload": "e" * 32768}
        if tools:
            call = f"call-{index}"
            message["tool_calls"] = [
                {"id": call, "name": "read", "arguments": {"path": "fixture"}}
            ]
            records.extend(
                [
                    {"type": "message", "message": message},
                    {
                        "type": "tool_outcome",
                        "id": call,
                        "message": {"role": "tool", "tool_call_id": call, "text": text},
                    },
                    {
                        "type": "message",
                        "message": {"role": "assistant", "text": "complete"},
                    },
                ]
            )
        else:
            records.append({"type": "message", "message": message})
    with path.open("x", encoding="utf-8") as output:
        for index, entry in enumerate(records, 1):
            output.write(
                json.dumps(
                    {
                        "version": 1,
                        "id": index,
                        "parent": index - 1 if index > 1 else None,
                        "entry": entry,
                    },
                    ensure_ascii=False,
                    separators=(",", ":"),
                )
                + "\n"
            )
    path.chmod(0o600)
    return {
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
        "records": len(records),
        "history_messages": len(records) - 1,
        "bytes": path.stat().st_size,
    }


class Terminal:
    def __init__(self, command, directory, environment):
        self.master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        try:
            self.process = subprocess.Popen(
                command,
                stdin=slave,
                stdout=slave,
                stderr=slave,
                cwd=directory,
                env=environment,
                start_new_session=True,
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)
        self.output = b""
        self.pending = b""

    def drain(self, wait=0.01):
        if select.select([self.master], [], [], wait)[0]:
            try:
                chunk = os.read(self.master, 1024 * 1024)
            except OSError:
                chunk = b""
            self.output = (self.output + chunk)[-2 * 1024 * 1024 :]
            self.pending += chunk
            while b"\x1b[6n" in self.pending:
                self.pending = self.pending.replace(b"\x1b[6n", b"", 1)
                os.write(self.master, b"\x1b[1;1R")
            self.pending = self.pending[-4:]

    def until(self, markers, timeout):
        deadline = time.monotonic() + timeout
        while not all(
            marker in re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", self.output)
            for marker in markers
        ):
            self.drain()
            if self.process.poll() is not None:
                raise RuntimeError(f"TUI exited with status {self.process.returncode}")
            if time.monotonic() >= deadline:
                raise TimeoutError(f"terminal markers not observed: {markers!r}")

    def close(self):
        # Kill the entire process group even if its leader has already exited.
        try:
            os.killpg(self.process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.process.wait(timeout=5)
        os.close(self.master)


def launch(
    tui, server, directory, fixture, no_script=False, settle=1.0, runtime_options=None
):
    directory.mkdir(mode=0o700)
    home = directory / "home"
    home.mkdir(mode=0o700)
    workspace = directory.parent / "workspace"
    workspace.mkdir(mode=0o700, exist_ok=True)
    state = directory / "state"
    config = directory / "config.json"
    config.write_text("{}")
    config.chmod(0o600)
    script = directory / "script.json"
    script.write_text(
        json.dumps(
            [
                {
                    "reply": {
                        "text": "PERF_STREAM_BEGIN\nPERF_STREAM_END",
                        "tool_calls": [],
                        "usage": {
                            "input_tokens": 10,
                            "output_tokens": 10,
                            "cache_read_tokens": 0,
                            "cache_write_tokens": 0,
                        },
                        "stop_reason": "stop",
                    }
                }
            ]
            * 4
        )
    )
    script.chmod(0o600)
    command = [
        str(tui),
        "--server",
        str(server),
        "--backend",
        "none",
        "--no-delegate",
        "--act",
        "--approval-policy",
        "off",
        "--workspace",
        str(workspace),
        "--state-dir",
        str(state),
        "--config",
        str(config),
    ]
    identity = None
    if fixture != "fresh":
        sessions = state / "sessions"
        sessions.mkdir(parents=True, mode=0o700)
        settings = {
            "single": (1, "one turn", False),
            "text": (100, "alpha beta " * 1500, False),
            "tools": (100, "tool output\n" * 1300, True),
            "unicode": (100, "界 e\u0301 👩‍💻 \t\n" * 400, False),
            "large": (1000, "journal text " * 700, False),
            "metadata": (30, "opaque provider fixture", False, True, False),
            "images": (30, "image fixture", False, False, True),
        }
        identity = journal(
            sessions / "Perf0001.jsonl", *settings[fixture], workspace=workspace
        )
        command += ["--resume", "Perf0001"]
    else:
        command += ["--no-auto-resume"]
    if not no_script:
        command += ["--script", str(script)]
    environment = launch_environment(home, runtime_options)
    started = time.perf_counter()
    terminal = Terminal(command, workspace, environment)
    try:
        terminal.until([b"session", b"approval off"], 20)
        startup = (time.perf_counter() - started) * 1000
        deadline = time.monotonic() + settle
        samples = []
        while time.monotonic() < deadline:
            terminal.drain()
            samples.append(memory(terminal.process.pid))
        if not samples or any(len(sample) < 2 for sample in samples):
            raise RuntimeError("missing TUI or server memory sample")
        inputs = []
        for index in range(10):
            marker = f"PERFLATENCY{index:03d}".encode()
            terminal.output = b""
            started = time.perf_counter()
            os.write(terminal.master, marker)
            terminal.until([marker], 5)
            inputs.append((time.perf_counter() - started) * 1000)
            os.write(terminal.master, b"\x15")
            terminal.drain(0.02)
        streaming = None
        if not no_script:
            terminal.output = b""
            started = time.perf_counter()
            os.write(terminal.master, b"benchmark reply\r")
            terminal.until([b"PERF_STREAM_END"], 20)
            streaming = (time.perf_counter() - started) * 1000
        return {
            "startup_ms": startup,
            "rss_kib": statistics.median(sum(p["rss_kib"] for p in s) for s in samples),
            "pss_kib": statistics.median(sum(p["pss_kib"] for p in s) for s in samples),
            "sampled_peak_rss_kib": max(sum(p["rss_kib"] for p in s) for s in samples),
            "input_p95_ms": percentile(inputs, 0.95),
            "scripted_reply_visible_ms": streaming,
            "samples": samples,
            "input_samples_ms": inputs,
            "journal": identity,
        }
    finally:
        (directory / "terminal.bin").write_bytes(terminal.output)
        terminal.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--candidate",
        type=Path,
        required=True,
        help="directory with spore-tui and spore-server",
    )
    parser.add_argument(
        "--reference",
        type=Path,
        required=True,
        help="directory with reference binaries",
    )
    parser.add_argument(
        "--output", type=Path, required=True, help="new private result directory"
    )
    parser.add_argument("--runs", type=int, default=7)
    parser.add_argument(
        "--fixtures",
        nargs="+",
        choices=[
            "fresh",
            "single",
            "text",
            "tools",
            "unicode",
            "large",
            "metadata",
            "images",
        ],
        default=[
            "fresh",
            "single",
            "text",
            "tools",
            "unicode",
            "large",
            "metadata",
            "images",
        ],
    )
    parser.add_argument("--no-script", action="store_true")
    parser.add_argument(
        "--toolchain-note",
        default="not supplied",
        help="build toolchains and artifact provenance",
    )
    parser.add_argument(
        "--candidate-gogc",
        type=int,
        help="candidate-only experimental Go GC percentage",
    )
    parser.add_argument(
        "--candidate-memlimit", help="candidate-only experimental Go soft memory limit"
    )
    options = parser.parse_args()
    if options.runs < 1:
        parser.error("--runs must be positive")
    runtime_options = {}
    if options.candidate_gogc is not None:
        if not 10 <= options.candidate_gogc <= 1000:
            parser.error("--candidate-gogc must be between 10 and 1000")
        runtime_options["GOGC"] = str(options.candidate_gogc)
    if options.candidate_memlimit is not None:
        runtime_options["GOMEMLIMIT"] = options.candidate_memlimit
    binaries = {
        name: {
            binary: (directory / binary).resolve()
            for binary in ("spore-tui", "spore-server")
        }
        for name, directory in (
            ("candidate", options.candidate),
            ("reference", options.reference),
        )
    }
    hashes = {
        name: {
            key: hashlib.sha256(path.read_bytes()).hexdigest()
            for key, path in paths.items()
        }
        for name, paths in binaries.items()
    }
    os.umask(0o077)
    output = options.output.resolve()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    report = {
        "host": platform.platform(),
        "load": os.getloadavg(),
        "binary_sha256": hashes,
        "logical_cpus": os.cpu_count(),
        "host_memory_bytes": os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE"),
        "python_version": platform.python_version(),
        "toolchain_note": options.toolchain_note,
        "clock_ticks_per_second": os.sysconf("SC_CLK_TCK"),
        "cache_mode": "warm filesystem, fresh processes",
        "no_script": options.no_script,
        "candidate_runtime_environment": runtime_options,
        "runs": [],
        "failure": None,
    }
    try:
        for fixture in options.fixtures:
            for run in range(options.runs):
                for name in (
                    ["reference", "candidate"]
                    if run % 2 == 0
                    else ["candidate", "reference"]
                ):
                    paths = binaries[name]
                    result = launch(
                        paths["spore-tui"],
                        paths["spore-server"],
                        output / f"{fixture}-{run}-{name}",
                        fixture,
                        options.no_script,
                        runtime_options=runtime_options
                        if name == "candidate"
                        else None,
                    )
                    report["runs"].append(
                        {
                            "implementation": name,
                            "fixture": fixture,
                            "run": run,
                            **result,
                        }
                    )
                    (output / "report.json").write_text(json.dumps(report, indent=2))
                    print(
                        name,
                        fixture,
                        run,
                        result["startup_ms"],
                        result["rss_kib"],
                        flush=True,
                    )
    except BaseException as error:
        report["failure"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        report["binary_hashes_unchanged"] = all(
            hashlib.sha256(path.read_bytes()).hexdigest() == hashes[name][key]
            for name, paths in binaries.items()
            for key, path in paths.items()
        )
        (output / "report.json").write_text(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
