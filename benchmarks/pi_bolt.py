#!/usr/bin/env python3
"""Compare Spore with Pi-Bolt offline against a loopback fake model.

Every run uses a throwaway home, workspace, and state directory. No live
provider is called. Linux only.

    python3 benchmarks/pi_bolt.py --spore build/go --output /tmp/pi-bolt-report
"""

import argparse
import codecs
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time
import unicodedata
from contextlib import contextmanager
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fake_model
import runtime

PROMPT = "Read the four fixture files"
FIXTURE_BYTES = (140_613, 238_599, 62_871, 47_462)
WORKLOADS = ("oneshot", "interactive", "resume", "long_answer", "paced", "sandboxed")
# Both tools get the same model limits, so that neither trims history earlier.
CONTEXT_TOKENS, OUTPUT_TOKENS = 2_000_000, 8192
# Metrics where Spore must beat Pi-Bolt. Memory is judged against a Spore baseline.
TIME_METRICS = ("wall_ms", "startup_ms", "key_echo_ms", "prompts_ms", "prompt_ms")
MEMORY_METRICS = ("peak_rss_mib", "idle_pss_mib", "idle_rss_mib")
P95_ALLOWANCE = 1.05


class Screen:
    """The subset of a VT screen that both TUIs use to place text."""

    TOKEN = re.compile(
        r"\x1b\[([0-?]*)[ -/]*([@-~])|\x1b[\]P_^X][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[()].|"
        r"\x1b([^\[\]P_^X()])|([\r\n\x08\t])|([^\x00-\x1f\x7f]+)|[\x00-\x1a\x1c-\x1f\x7f]"
    )

    def __init__(self, columns=120, lines=30):
        self.columns, self.lines = columns, lines
        self.rows = [[" "] * columns for _ in range(lines)]
        self.x = self.y = 0
        self.top, self.bottom = 0, lines - 1
        self.saved, self.buffer = (0, 0), ""
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")

    def text(self):
        return "\n".join("".join(row) for row in self.rows)

    def scroll(self, count, top):
        for _ in range(abs(count)):
            blank = [" "] * self.columns
            if count > 0:
                del self.rows[top]
                self.rows.insert(self.bottom, blank)
            else:
                del self.rows[self.bottom]
                self.rows.insert(top, blank)

    def feed(self, data):
        self.buffer += self.decoder.decode(data)
        position = 0
        while position < len(self.buffer):
            match = self.TOKEN.match(self.buffer, position)
            if not match:
                break  # an incomplete escape sequence
            position = match.end()
            parameters, final, escape, control, text = match.groups()
            if text:
                self.write(text)
            elif control == "\r":
                self.x = 0
            elif control == "\n":
                self.linefeed()
            elif control == "\x08":
                self.x = max(0, self.x - 1)
            elif control == "\t":
                self.x = min(self.columns - 1, (self.x // 8 + 1) * 8)
            elif escape == "7":
                self.saved = (self.x, self.y)
            elif escape == "8":
                self.x, self.y = self.saved
            elif escape == "M":
                if self.y == self.top:
                    self.scroll(-1, self.top)
                else:
                    self.y = max(0, self.y - 1)
            elif final and not parameters.startswith(("?", ">", "<", "=")):
                self.control(parameters, final)
        self.buffer = self.buffer[position:]

    def write(self, text):
        for char in text:
            if char.isascii():
                width = 1
            elif unicodedata.combining(char) or char in "\u200d\ufe0f":
                continue
            else:
                width = 2 if unicodedata.east_asian_width(char) in "WF" else 1
            if self.x + width > self.columns:
                self.x = 0
                self.linefeed()
            self.rows[self.y][self.x : self.x + width] = [char] + [""] * (width - 1)
            self.x += width

    def linefeed(self):
        if self.y == self.bottom:
            self.scroll(1, self.top)
        else:
            self.y = min(self.lines - 1, self.y + 1)

    def control(self, parameters, final):
        values = [int(v) if v.isdigit() else 0 for v in parameters.split(";")]
        first = values[0]
        n = max(1, first)
        x, y = min(self.x, self.columns - 1), self.y
        if final in "Hf":
            self.y, self.x = n - 1, max(1, values[1] if len(values) > 1 else 1) - 1
        elif final == "A":
            self.y -= n
        elif final in "Be":
            self.y += n
        elif final in "Ca":
            self.x = x + n
        elif final == "D":
            self.x = x - n
        elif final == "E":
            self.x, self.y = 0, y + n
        elif final == "F":
            self.x, self.y = 0, y - n
        elif final in "G`":
            self.x = n - 1
        elif final == "d":
            self.y = n - 1
        elif final == "K":
            start, end = {0: (x, self.columns), 1: (0, x + 1)}.get(
                first, (0, self.columns)
            )
            self.rows[y][start:end] = [" "] * (end - start)
        elif final == "J":
            if first == 0:
                self.control("0", "K")
                targets = range(y + 1, self.lines)
            elif first == 1:
                self.control("1", "K")
                targets = range(y)
            else:
                targets = range(self.lines)
            for row in targets:
                self.rows[row] = [" "] * self.columns
        elif final == "X":
            end = min(self.columns, x + n)
            self.rows[y][x:end] = [" "] * (end - x)
        elif final in "@P":
            row = self.rows[y]
            if final == "@":
                row[x:x] = [" "] * n
            else:
                del row[x : x + n]
            del row[self.columns :]
            row.extend([" "] * (self.columns - len(row)))
        elif final == "r":
            self.top = n - 1
            self.bottom = (
                values[1] if len(values) > 1 and values[1] else self.lines
            ) - 1
            self.x = self.y = 0
        elif final in "ST":
            self.scroll(n if final == "S" else -n, self.top)
        elif final in "LM" and self.top <= y <= self.bottom:
            self.scroll(-n if final == "L" else n, y)
        elif final == "s":
            self.saved = (x, y)
        elif final == "u":
            self.x, self.y = self.saved
        self.y = min(max(self.y, 0), self.lines - 1)
        self.x = min(max(self.x, 0), self.columns)


class Terminal(runtime.Terminal):
    """A pty child with a screen. `read_at` is the time of the latest output."""

    def __init__(self, command, directory, environment):
        super().__init__(command, directory, environment)
        self.screen = Screen()
        self.read_at = time.perf_counter()
        self.tail = b""

    def drain(self, wait=0.01):
        before = self.output
        super().drain(wait)
        if self.output is before:
            return
        # The base class keeps only the last 2 MiB, so find the new bytes by the old tail.
        start = (
            len(before)
            if self.output.startswith(before)
            else self.output.rfind(self.tail) + len(self.tail)
        )
        new = self.output[start:]
        if new:
            self.read_at = time.perf_counter()
            self.tail = new[-64:]
            self.screen.feed(new)

    def visible(self, marker, timeout=60):
        """Wait for marker and return the time of the output that showed it."""
        deadline = time.monotonic() + timeout
        while marker not in self.screen.text():
            self.drain(0.001)
            if self.process.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError(f"no {marker!r} on screen:\n{self.screen.text()}")
        return self.read_at

    def settle(self, seconds):
        deadline = time.monotonic() + seconds
        samples = []
        while time.monotonic() < deadline:
            self.drain(0.002)
            samples.append(rss(self.process.pid))
        return samples


def rss(pid):
    """Resident KiB of the process tree."""
    pages = 0
    for child in runtime.process_tree(pid):
        try:
            pages += int(Path(f"/proc/{child}/statm").read_text().split()[1])
        except (OSError, IndexError):
            pass
    return pages * os.sysconf("SC_PAGE_SIZE") // 1024


def write_fixtures(work):
    fixture = work / "fixture"
    fixture.mkdir(mode=0o700)
    for name, size in zip(fake_model.FILES, FIXTURE_BYTES):
        line = 0
        text = []
        total = 0
        while total < size:
            line += 1
            row = f"export const value_{line} = compute(state, {line}); // {Path(name).stem} line {line}\n"
            text.append(row)
            total += len(row)
        (work / name).write_text("".join(text)[:size])


class Tool:
    """One harness with its own home, workspace, and state under root."""

    def __init__(self, name, root, port, pi_bolt, spore, certificate=None):
        self.name, self.root = name, root
        self.work, self.state = root / "work", root / "state"
        home = root / "home"
        for directory in (root, home, self.work, self.state):
            directory.mkdir(mode=0o700)
        write_fixtures(self.work)
        self.env = runtime.launch_environment(home)
        if certificate is not None:
            self.env.update(
                SSL_CERT_FILE=str(certificate), NODE_EXTRA_CA_CERTS=str(certificate)
            )
        for key in ("NO_COLOR", "GOMAXPROCS", "TOKIO_WORKER_THREADS"):
            self.env.pop(key, None)
        if "SPORE_TRACE" in os.environ:
            self.env["SPORE_TRACE"] = os.environ["SPORE_TRACE"]
        self.pi = name == "pi-bolt"
        if self.pi:
            (self.state / "models.json").write_text(
                json.dumps(
                    {
                        "providers": {
                            "fake": {
                                "baseUrl": f"https://127.0.0.1:{port}/v1",
                                "api": "openai-completions",
                                "apiKey": "fake",
                                "models": [
                                    {
                                        "id": "fake-model",
                                        "contextWindow": CONTEXT_TOKENS,
                                        "maxTokens": OUTPUT_TOKENS,
                                    }
                                ],
                            }
                        }
                    }
                )
            )
            (self.state / "settings.json").write_text(
                json.dumps({"lastChangelogVersion": "9999.0.0", "theme": "dark"})
            )
            (self.state / "auth.json").write_text("{}")
            self.env.update(
                PI_CODING_AGENT_DIR=str(self.state),
                PI_OFFLINE="1",
                PI_SKIP_VERSION_CHECK="1",
                PI_TELEMETRY="0",
            )
            self.command = [str(pi_bolt), "--model", "fake/fake-model"]
        else:
            # Only a catalogued model has its own limits, and only a named
            # route can be catalogued. The path selects Chat Completions.
            config = root / "config.json"
            config.write_text(
                json.dumps(
                    {
                        "provider": "openai",
                        "model": "fake-model",
                        "endpoint": f"https://127.0.0.1:{port}/v1/chat/completions",
                    }
                )
            )
            config.chmod(0o600)
            (self.state / "model-catalog.json").write_text(
                json.dumps(
                    {
                        "version": 1,
                        "sources": {
                            "bench": {
                                "checked_at": 0,
                                "models": [
                                    {
                                        "provider": "openai",
                                        "id": "fake-model",
                                        "name": "fake-model",
                                        "api": "openai-completions",
                                        "context_tokens": CONTEXT_TOKENS,
                                        "output_tokens": OUTPUT_TOKENS,
                                    }
                                ],
                            }
                        },
                    }
                )
            )
            # A user has a key, so output redaction runs. A refresh would leave the machine.
            self.env.update(
                OPENAI_API_KEY="sk-bench-0123456789abcdef",
                SPORE_MODEL_CATALOG_REFRESH="off",
            )
            self.command = [
                str(spore / "spore-tui"),
                "--server",
                str(spore / "spore-server"),
                "--backend",
                "none",
                "--no-delegate",
                "--approval-policy",
                "off",
                "--workspace",
                str(self.work),
                "--state-dir",
                str(self.state),
                "--config",
                str(config),
            ]

    def use_sandbox(self):
        """Run Spore tools in the default sandbox backend, not on the host."""
        index = self.command.index("--backend")
        del self.command[index : index + 2]

    def interactive_command(self, resume=False):
        if self.pi:
            return self.command + (["--continue"] if resume else [])
        return self.command + (
            ["--resume", self.session()] if resume else ["--no-auto-resume"]
        )

    def session(self):
        journals = sorted(
            (self.state / "sessions").glob("*.jsonl"), key=lambda p: p.stat().st_size
        )
        if not journals:
            raise RuntimeError(f"{self.name}: no session to resume")
        return journals[-1].stem

    def oneshot(self, prompt=PROMPT, resume=False, timeout=60):
        """Run one prompt without a terminal and return wall, CPU, and peak memory."""
        command = list(self.command)
        stdin = subprocess.DEVNULL
        if self.pi:
            command += (["--continue"] if resume else []) + ["-p", prompt]
        else:
            command += ["--resume", self.session()] if resume else ["--no-auto-resume"]
            command += ["--plain"]
            source = self.root / "prompt"
            source.write_text(prompt + "\n")
            stdin = source.open("rb")
        with (self.root / "out").open("w+b") as out:
            started = time.perf_counter()
            process = subprocess.Popen(
                command,
                cwd=self.work,
                env=self.env,
                stdin=stdin,
                stdout=out,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
            peak, status, usage = 0, None, None
            try:
                while status is None:
                    pid, code, used = os.wait4(process.pid, os.WNOHANG)
                    if pid:
                        status, usage = code, used
                        break
                    peak = max(peak, rss(process.pid))
                    if time.perf_counter() - started > timeout:
                        raise TimeoutError(
                            f"{self.name}: no exit after {timeout} seconds"
                        )
                    time.sleep(0.001)
                wall = (time.perf_counter() - started) * 1000
            finally:
                if status is None:
                    kill_group(process)
                    process.wait()
                else:
                    process.returncode = os.waitstatus_to_exitcode(status)
                if stdin != subprocess.DEVNULL:
                    stdin.close()
            out.seek(0)
            text = out.read()
        if process.returncode or b"Done: read all four files" not in text:
            raise RuntimeError(
                f"{self.name}: status {process.returncode}, output: {text[-1000:]!r}"
            )
        return {
            "wall_ms": wall,
            "cpu_ms": (usage.ru_utime + usage.ru_stime) * 1000,
            "peak_rss_mib": peak / 1024,
        }


def kill_group(process):
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def key_echo(terminal, count=10):
    samples = []
    for index in range(count):
        marker = f"ZQ{index}ZQ"
        started = time.perf_counter()
        os.write(terminal.master, marker.encode())
        samples.append((terminal.visible(marker, 5) - started) * 1000)
        os.write(terminal.master, b"\x7f" * len(marker))
        terminal.settle(0.08)
    return samples


def submit(terminal, prompt, number, timeout=60):
    """Submit one prompt and return the milliseconds until its answer shows."""
    os.write(terminal.master, prompt.encode())
    terminal.settle(0.15)
    started = time.perf_counter()
    os.write(terminal.master, b"\r")
    marker = fake_model.done(number)
    deadline = time.monotonic() + timeout
    peak, sampled = 0, 0.0
    while marker not in terminal.screen.text():
        terminal.drain(0.001)
        if time.monotonic() - sampled > 0.005:
            sampled = time.monotonic()
            peak = max(peak, rss(terminal.process.pid))
        if terminal.process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError(
                f"prompt {number} did not finish:\n{terminal.screen.text()}"
            )
    elapsed = (terminal.read_at - started) * 1000
    terminal.peak = max(getattr(terminal, "peak", 0), peak)
    terminal.settle(0.3)
    return elapsed


def session_run(tool, prompts, resume=False, ready="fake-model", first=1, keys=True):
    """Start the TUI, measure it idle, then submit each prompt."""
    started = time.perf_counter()
    terminal = Terminal(tool.interactive_command(resume), tool.work, tool.env)
    try:
        startup = (terminal.visible(ready) - started) * 1000
        terminal.visible("fake-model")
        idle = terminal.settle(1.0)
        memory = runtime.memory(terminal.process.pid)
        result = {
            "startup_ms": startup,
            "idle_rss_mib": statistics.median(idle) / 1024,
            "idle_pss_mib": sum(p["pss_kib"] for p in memory) / 1024,
        }
        if keys:
            result["key_echo_ms"] = key_echo(terminal)
        ticks = cpu_ticks(terminal.process.pid)
        times = [
            submit(terminal, prompt, first + index)
            for index, prompt in enumerate(prompts)
        ]
        result["cpu_ms"] = (
            (cpu_ticks(terminal.process.pid) - ticks) * 1000 / os.sysconf("SC_CLK_TCK")
        )
        result["peak_rss_mib"] = max(getattr(terminal, "peak", 0), max(idle)) / 1024
        return result, times
    finally:
        terminal.close()


def cpu_ticks(pid):
    return sum(process["cpu_ticks"] for process in runtime.memory(pid))


class Workloads:
    def __init__(
        self, port, root, pi_bolt, spore, baseline, prepared_prompts, certificate=None
    ):
        self.port, self.root, self.pi_bolt = port, root, pi_bolt
        self.certificate = certificate
        self.builds = {"pi-bolt": None, "spore": spore}
        if baseline:
            self.builds["baseline"] = baseline
        self.prepared_prompts, self.prepared, self.serial = prepared_prompts, {}, 0

    def tool(self, name):
        self.serial += 1
        return Tool(
            name,
            self.root / f"{name}-{self.serial}",
            self.port,
            self.pi_bolt,
            self.builds[name],
            self.certificate,
        )

    def oneshot(self, name):
        tool = self.tool(name)
        try:
            return tool.oneshot()
        finally:
            shutil.rmtree(tool.root)

    def sandboxed(self, name):
        """One prompt with the sandbox on. Pi-Bolt has none, so only Spore runs."""
        tool = self.tool(name)
        try:
            tool.use_sandbox()
            return tool.oneshot()
        finally:
            shutil.rmtree(tool.root)

    def interactive(self, name):
        tool = self.tool(name)
        try:
            result, times = session_run(tool, [PROMPT] * 5)
            result["prompts_ms"] = sum(times)
            return result
        finally:
            shutil.rmtree(tool.root)

    def resume(self, name):
        """Resume a large session, then run one more prompt on it."""
        if name not in self.prepared:
            tool = self.tool(name)
            for index in range(self.prepared_prompts):
                tool.oneshot(resume=index > 0)
            shutil.copytree(tool.state, tool.root / "saved", symlinks=True)
            self.prepared[name] = tool
        tool = self.prepared[name]
        shutil.rmtree(tool.state)
        shutil.copytree(tool.root / "saved", tool.state, symlinks=True)
        result, times = session_run(
            tool,
            [PROMPT],
            resume=True,
            ready=fake_model.done(self.prepared_prompts),
            first=self.prepared_prompts + 1,
        )
        result["prompt_ms"] = times[0]
        return result

    def single(self, name, prompt):
        tool = self.tool(name)
        try:
            result, times = session_run(tool, [prompt], keys=False)
            return {
                "prompt_ms": times[0],
                "cpu_ms": result["cpu_ms"],
                "peak_rss_mib": result["peak_rss_mib"],
            }
        finally:
            shutil.rmtree(tool.root)

    def long_answer(self, name):
        return self.single(
            name, f"{fake_model.LONG_MARKER.decode()} explain the module"
        )

    def paced(self, name):
        return self.single(name, f"{fake_model.PACED_MARKER.decode()} {PROMPT}")


def summarize(samples):
    """Median and p95 of every metric over the runs of one tool."""
    result = {}
    for metric in samples[0]:
        values = []
        for sample in samples:
            value = sample[metric]
            values += value if isinstance(value, list) else [value]
        result[metric] = {
            "median": statistics.median(values),
            "p95": runtime.percentile(values, 0.95),
            "samples": len(values),
        }
    return result


def judge(workload):
    """Return the missed targets of one workload."""
    misses = []
    spore, pi = workload.get("spore"), workload.get("pi-bolt")
    if spore and pi:
        for metric in TIME_METRICS:
            if metric not in spore:
                continue
            if spore[metric]["median"] >= pi[metric]["median"]:
                misses.append(
                    f"{metric}: median {spore[metric]['median']:.2f} is not below {pi[metric]['median']:.2f}"
                )
            if spore[metric]["p95"] > pi[metric]["p95"] * P95_ALLOWANCE:
                misses.append(
                    f"{metric}: p95 {spore[metric]['p95']:.2f} exceeds {pi[metric]['p95']:.2f} by more than 5%"
                )
    base = workload.get("baseline")
    if spore and base:
        for metric in MEMORY_METRICS:
            if (
                metric in spore
                and spore[metric]["median"] > base[metric]["median"] * P95_ALLOWANCE
            ):
                misses.append(
                    f"{metric}: {spore[metric]['median']:.1f} exceeds baseline "
                    f"{base[metric]['median']:.1f} by more than 5%"
                )
    return misses


def size_flags(sizes, limit):
    """Name each workload where the two tools sent very different requests."""
    flags = []
    for workload, by_name in sizes.items():
        if "pi-bolt" in by_name and "spore" in by_name:
            pi, spore = sum(by_name["pi-bolt"]), sum(by_name["spore"])
            if max(pi, spore) > min(pi, spore) * (1 + limit):
                flags.append(
                    f"{workload}: request bytes differ by more than {limit:.0%}: pi-bolt {pi}, spore {spore}"
                )
    return flags


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def version_of(binary):
    version = subprocess.run(
        [str(binary), "--version"],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    return (version.stdout + version.stderr).strip()


@contextmanager
def start_server(log):
    """A TLS-only loopback provider with a private, temporary trust anchor."""
    openssl = shutil.which("openssl")
    if openssl is None:
        raise RuntimeError("openssl is required for the fake model TLS certificate")
    with tempfile.TemporaryDirectory(prefix="pib-tls-") as directory:
        certificate = Path(directory) / "certificate.pem"
        private_key = Path(directory) / "private-key.pem"
        subprocess.run(
            [
                openssl,
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-noenc",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1,DNS:localhost",
                "-keyout",
                str(private_key),
                "-out",
                str(certificate),
            ],
            check=True,
            capture_output=True,
            timeout=30,
        )
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        server = subprocess.Popen(
            [
                sys.executable,
                fake_model.__file__,
                str(port),
                str(certificate),
                str(private_key),
            ]
            + (["--log-sizes", str(log)] if log else []),
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 30
            while True:
                try:
                    socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
                    break
                except OSError:
                    if server.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("fake model did not start")
                    time.sleep(0.02)
            yield server, port, certificate
        finally:
            kill_group(server)
            server.wait()


def build_paths(options):
    """Resolve the binaries, or name the missing path and stop."""
    pi_bolt = Path(options.pi_bolt or shutil.which("pi-bolt") or "pi-bolt")
    required = [pi_bolt]
    for directory in (options.spore, options.baseline):
        if directory:
            required += [directory / "spore-tui", directory / "spore-server"]
    for path in required:
        if not path.is_file() or not os.access(path, os.X_OK):
            raise SystemExit(f"missing executable: {path}")
    return pi_bolt.resolve(), required


def parse(argv):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--spore",
        type=Path,
        default=Path("build/go"),
        help="directory with spore-tui and spore-server",
    )
    parser.add_argument(
        "--baseline", type=Path, help="older Spore build for the memory limits"
    )
    parser.add_argument("--pi-bolt", help="Pi-Bolt executable (default: from PATH)")
    parser.add_argument(
        "--output", type=Path, required=True, help="new result directory"
    )
    parser.add_argument("--runs", type=int, default=9)
    parser.add_argument(
        "--workloads", nargs="+", choices=WORKLOADS, default=list(WORKLOADS)
    )
    parser.add_argument(
        "--prepared-prompts",
        type=int,
        default=20,
        help="prompts in the resumed session",
    )
    parser.add_argument(
        "--size-limit", type=float, default=0.10, help="allowed request size difference"
    )
    options = parser.parse_args(argv)
    if options.runs < 1 or options.prepared_prompts < 1:
        parser.error("--runs and --prepared-prompts must be positive")
    options.spore = options.spore.resolve()
    if options.baseline:
        options.baseline = options.baseline.resolve()
    return options


def measure(options, pi_bolt, report, output):
    log = output / "request-sizes"
    log.touch()
    with (
        start_server(log) as (_, port, certificate),
        tempfile.TemporaryDirectory(prefix="pib-") as directory,
    ):
        workloads = Workloads(
            port,
            Path(directory),
            pi_bolt,
            options.spore,
            options.baseline,
            options.prepared_prompts,
            certificate,
        )
        for workload in options.workloads:
            names = [
                name
                for name in workloads.builds
                if workload != "sandboxed" or name != "pi-bolt"
            ]
            samples = {name: [] for name in names}
            sizes = report["request_bytes"].setdefault(workload, {})
            failed = set()
            for index in range(options.runs + 1):  # round zero only warms caches
                for offset in range(len(names)):
                    name = names[(index + offset) % len(names)]
                    if name in failed:
                        continue
                    try:
                        if workload == "resume" and name not in workloads.prepared:
                            workloads.resume(
                                name
                            )  # preparation stays out of the request sizes
                        log.write_text("")
                        sample = getattr(workloads, workload)(name)
                    except (OSError, RuntimeError, TimeoutError) as error:
                        failed.add(name)
                        report["failures"].append(f"{workload}/{name}: {error}")
                        continue
                    if index:
                        samples[name].append(sample)
                        sizes.setdefault(
                            name, [int(x) for x in log.read_text().split()]
                        )
                load = round(os.getloadavg()[0], 2)
                report["load"].setdefault(workload, []).append(load)
                print(workload, index, "load", load, flush=True)
            report["workloads"][workload] = {
                name: summarize(rows) for name, rows in samples.items() if rows
            }
            report["samples"][workload] = samples


def interrupt(signum, frame):
    raise KeyboardInterrupt


def main(argv=None):
    options = parse(argv)
    pi_bolt, binaries = build_paths(options)
    signal.signal(signal.SIGTERM, interrupt)
    signal.signal(signal.SIGINT, interrupt)
    output = options.output.resolve()
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    report = {
        "status": "failed",
        "host": platform.platform(),
        "cpus": os.cpu_count(),
        "load_start": os.getloadavg(),
        "pi_bolt_version": version_of(pi_bolt),
        "spore_version": version_of(options.spore / "spore-tui"),
        "binary_sha256": {str(path): sha256(path) for path in binaries},
        "runs": options.runs,
        "load": {},
        "workloads": {},
        "samples": {},
        "request_bytes": {},
        "failures": [],
    }
    try:
        measure(options, pi_bolt, report, output)
        report["status"] = "failed" if report["failures"] else "complete"
    except KeyboardInterrupt:
        report["failures"].append("interrupted")
    finally:
        report["load_end"] = os.getloadavg()
        report["size_flags"] = size_flags(report["request_bytes"], options.size_limit)
        report["misses"] = {
            name: judge(data) for name, data in report["workloads"].items()
        }
        (output / "report.json").write_text(json.dumps(report, indent=1))
    for workload, data in report["workloads"].items():
        print(f"\n{workload}")
        for metric in sorted({m for values in data.values() for m in values}):
            row = "  ".join(
                f"{name} {values[metric]['median']:.2f}/{values[metric]['p95']:.2f}"
                for name, values in data.items()
                if metric in values
            )
            print(f"  {metric:14} median/p95  {row}")
        for miss in report["misses"][workload]:
            print(f"  MISS {miss}")
    for line in report["size_flags"] + report["failures"]:
        print(line)
    print(f"status: {report['status']}; report: {output / 'report.json'}")
    return 0 if report["status"] == "complete" else 1


if __name__ == "__main__":
    raise SystemExit(main())
