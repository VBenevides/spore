#!/usr/bin/env python3
"""Local harness benchmark for Spore, micropi/Pi, PiG, and OpenCode.

Only harnesses found on PATH (or explicitly supplied) are measured. The coding
tasks are hidden-test checks: each task's verify.py decides accuracy.

Examples:
  python3 benchmarks/run.py --list
  python3 benchmarks/run.py --startup --idle
  python3 benchmarks/run.py --all
  python3 benchmarks/run.py --tasks --reps 2

The default route is commandcode/deepseek/deepseek-v4.1-flash at low.
Pass --model and --thinking-level to measure another route.
"""

from __future__ import annotations

import argparse
import fcntl
import json
import logging
import os
import pty
import select
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parent
LOGGER = logging.getLogger(__name__)
TASKS = ROOT / "tasks"
RESULTS = ROOT / "results"
DEFAULT_STATE = Path.home() / ".spore"
DEFAULT_MODEL = "commandcode/deepseek/deepseek-v4.1-flash"
DEFAULT_THINKING_LEVEL = "low"
THINKING_LEVELS = ("none", "minimal", "low", "medium", "high", "xhigh", "max")


@dataclass
class Harness:
    name: str
    command: list[str]
    adapter: str
    startup_args: list[str]
    idle_args: list[str] = field(default_factory=list)
    available: bool = True
    reason: str = ""


def inferred_adapter(name: str) -> str:
    key = name.lower()
    if key == "spore":
        return "spore"
    if key in {"pi", "upi", "micropi", "pig", "pig-plugins"}:
        return "pi"
    if key == "opencode":
        return "opencode"
    return "generic"


def default_harnesses() -> list[Harness]:
    candidates = [
        ("spore", ["--version"], ["--act", "--backend", "none", "--no-delegate"]),
        ("upi", ["--version"], []),
        ("pi", ["--version"], []),
        ("pig", ["--version"], []),
        ("opencode", ["--version"], []),
    ]
    found: list[Harness] = []
    for name, startup, idle in candidates:
        path = shutil.which(name)
        if path is None:
            continue
        found.append(
            Harness(
                name=name,
                command=[path],
                adapter=inferred_adapter(name),
                startup_args=startup,
                idle_args=idle,
            )
        )
    return found


def parse_harnesses(values: list[str]) -> list[Harness]:
    if not values:
        return default_harnesses()
    result = []
    for value in values:
        if "=" not in value:
            raise SystemExit(f"--harness needs name=command, got {value!r}")
        name, command = value.split("=", 1)
        argv = shlex.split(command)
        if not argv:
            raise SystemExit(f"empty command for harness {name!r}")
        result.append(
            Harness(
                name=name,
                command=argv,
                adapter=inferred_adapter(name),
                startup_args=["--version"],
                idle_args=[],
            )
        )
    return result


def probe(harness: Harness) -> None:
    try:
        result = subprocess.run(
            [*harness.command, *harness.startup_args],
            check=False,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            stdin=subprocess.DEVNULL,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        harness.available = False
        harness.reason = str(error)
        return
    if result.returncode != 0:
        harness.available = False
        harness.reason = f"startup probe exited {result.returncode}"


def startup_benchmark(harness: Harness, runs: int) -> dict:
    samples: list[float] = []
    codes: list[int] = []
    for _ in range(runs):
        started = time.perf_counter()
        try:
            result = subprocess.run(
                [*harness.command, *harness.startup_args],
                check=False,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                stdin=subprocess.DEVNULL,
                timeout=30,
            )
            codes.append(result.returncode)
        except subprocess.TimeoutExpired:
            codes.append(124)
        samples.append((time.perf_counter() - started) * 1000.0)
    ok = [sample for sample, code in zip(samples, codes) if code == 0]
    return {
        "runs": runs,
        "median_ms": round(median(ok), 1) if ok else None,
        "min_ms": round(min(ok), 1) if ok else None,
        "failures": len(samples) - len(ok),
        "exit_codes": codes,
    }


def _proc_rss_kb(pid: int) -> int | None:
    try:
        for line in Path(f"/proc/{pid}/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    except (FileNotFoundError, PermissionError, ProcessLookupError):
        return None
    return None


def _process_tree(root: int) -> list[int]:
    children: dict[int, list[int]] = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            status = (entry / "status").read_text()
        except (FileNotFoundError, PermissionError):
            continue
        parent = None
        for line in status.splitlines():
            if line.startswith("PPid:"):
                parent = int(line.split()[1])
                break
        if parent is not None:
            children.setdefault(parent, []).append(pid)
    found: list[int] = []
    stack = [root]
    while stack:
        pid = stack.pop()
        found.append(pid)
        stack.extend(children.get(pid, []))
    return found


def _open_idle_pty():
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
    return master, slave


def _idle_environment(harness: Harness, state_dir: str | None) -> dict:
    env = os.environ.copy()
    env["TERM"] = env.get("TERM", "xterm-256color")
    env.setdefault("COLUMNS", "120")
    env.setdefault("LINES", "40")
    if harness.adapter != "spore":
        return env
    if state_dir is not None:
        env["SPORE_STATE_DIR"] = state_dir
    return env


def _drain_forever(master: int) -> None:
    while True:
        try:
            if not select.select([master], [], [], 0.2)[0]:
                continue
            if not os.read(master, 65536):
                return
        except OSError:
            return


def _stop_idle(
    process: subprocess.Popen, master: int, work_dir: str, state_dir: str | None
) -> None:
    try:
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=3)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    try:
        os.close(master)
    except OSError:
        pass
    shutil.rmtree(work_dir, ignore_errors=True)
    if state_dir:
        shutil.rmtree(state_dir, ignore_errors=True)


def idle_memory(harness: Harness, seconds: float) -> dict:
    if not sys.platform.startswith("linux"):
        return {"available": False, "reason": "idle RSS sampling requires Linux /proc"}
    state_dir = None
    work_dir = tempfile.mkdtemp(prefix="spore-bench-cwd-")
    if harness.adapter == "spore":
        state_dir = tempfile.mkdtemp(prefix="spore-bench-state-")
    env = _idle_environment(harness, state_dir)
    command = [*harness.command, *harness.idle_args]
    master, slave = _open_idle_pty()
    reader = threading.Thread(target=_drain_forever, args=(master,), daemon=True)
    reader.start()
    try:
        process = subprocess.Popen(
            command,
            stdin=slave,
            stdout=slave,
            stderr=slave,
            cwd=work_dir,
            env=env,
            start_new_session=True,
        )
    finally:
        os.close(slave)
    try:
        time.sleep(seconds)
        if process.poll() is not None:
            return {
                "available": False,
                "reason": f"exited before sample with {process.returncode}",
            }
        tree = _process_tree(process.pid)
        rss = [value for pid in tree if (value := _proc_rss_kb(pid)) is not None]
        return {
            "available": True,
            "rss_mb": round(sum(rss) / 1024.0, 1),
            "processes": len(rss),
        }
    finally:
        _stop_idle(process, master, work_dir, state_dir)


_STDOUT_BUFFERS: dict[int, bytes] = {}


def _parse_frame(line: bytes, stats: dict | None) -> dict | None:
    """Decode one line, and count a line that holds no JSON object."""
    try:
        frame = json.loads(line)
    except json.JSONDecodeError:
        frame = None
    if isinstance(frame, dict):
        return frame
    if stats is not None:
        stats["invalid_frames"] = stats.get("invalid_frames", 0) + 1
    return None


def read_json_line(stream, deadline: float, stats: dict | None = None) -> dict | None:
    # Read the raw descriptor. A TextIOWrapper can buffer a second line after
    # readline(), which makes select() report the descriptor as idle and drops
    # the buffered event.
    descriptor = stream.fileno()
    while time.monotonic() < deadline:
        buffer = _STDOUT_BUFFERS.get(descriptor, b"")
        line, separator, rest = buffer.partition(b"\n")
        if separator:
            _STDOUT_BUFFERS[descriptor] = rest
            frame = _parse_frame(line, stats)
            if frame is not None:
                return frame
            continue
        remaining = deadline - time.monotonic()
        ready, _, _ = select.select([descriptor], [], [], min(remaining, 0.2))
        if not ready:
            continue
        try:
            chunk = os.read(descriptor, 65536)
        except OSError:
            return None
        if not chunk:
            _STDOUT_BUFFERS.pop(descriptor, None)
            return None
        _STDOUT_BUFFERS[descriptor] = buffer + chunk
    return None


def _spore_server_path(harness: Harness) -> str | None:
    # Any harness that runs the Spore adapter may sit next to its own server.
    if harness.adapter == "spore":
        sibling = Path(harness.command[0]).resolve().with_name("spore-server")
        if sibling.is_file():
            return str(sibling)
    return shutil.which("spore-server")


def _benchmark_state_dir() -> Path:
    state = Path(tempfile.mkdtemp(prefix="spore-bench-state-"))
    auth = DEFAULT_STATE / "auth" / "auth.json"
    if auth.is_file():
        target_dir = state / "auth"
        target_dir.mkdir(mode=0o700, exist_ok=True)
        target_dir.chmod(0o700)
        target = target_dir / "auth.json"
        shutil.copyfile(auth, target)
        target.chmod(0o600)
    return state


def _server_args(
    server: str,
    cwd: Path,
    state: Path,
    model: str | None,
    thinking_level: str | None,
) -> list[str]:
    args = [
        server,
        "--workspace",
        str(cwd),
        "--state-dir",
        str(state),
        # Commands stay inside the sandbox. Approvals are off so that no
        # request waits for an answer that the runner never sends.
        "--backend",
        "bubblewrap",
        "--approval-policy",
        "off",
        "--tools-profile",
        "minimal",
        "--no-delegate",
        "--act",
        "--no-auto-resume",
    ]
    if model:
        provider, _, model_id = model.partition("/")
        if model_id:
            args += ["--provider", provider, "--model", model_id]
        else:
            args += ["--model", model]
    if thinking_level:
        # Pass the level through verbatim. spore-server rejects unknown or
        # unsupported levels; the benchmark records that failure instead of
        # substituting another level.
        args += ["--thinking-level", thinking_level]
    return args


def _initialize(process: subprocess.Popen, timeout: float) -> None:
    assert process.stdin is not None
    request = {
        "jsonrpc": "2.0",
        "id": "1",
        "method": "initialize",
        "params": {"version": 1},
    }
    process.stdin.write(json.dumps(request) + "\n")
    process.stdin.flush()
    deadline = time.monotonic() + min(timeout, 30)
    while True:
        response = read_json_line(process.stdout, deadline)
        if response is None:
            if time.monotonic() < deadline:
                raise RuntimeError("server exited before initialize response")
            raise TimeoutError("initialize response timed out")
        if response.get("id") != "1":
            continue
        if "error" in response:
            raise RuntimeError(response["error"].get("message", "initialize failed"))
        return


def _send_prompt(process: subprocess.Popen, prompt: str) -> None:
    assert process.stdin is not None
    request = {
        "jsonrpc": "2.0",
        "id": "2",
        "method": "prompt",
        "params": {"text": prompt},
    }
    process.stdin.write(json.dumps(request) + "\n")
    process.stdin.flush()


def _add_tokens(tokens: dict[str, int], data: dict) -> None:
    tokens["input"] += int(data.get("input_tokens", 0) or 0)
    tokens["output"] += int(data.get("output_tokens", 0) or 0)
    tokens["cache_read"] += int(data.get("cache_read_tokens", 0) or 0)
    tokens["cache_write"] += int(data.get("cache_write_tokens", 0) or 0)


def _record_event(trail: dict, kind: object) -> None:
    # The trail keeps event names and counts only. It never keeps frame data.
    if not isinstance(kind, str):
        return
    events = trail.setdefault("events", {})
    events[kind] = events.get(kind, 0) + 1
    trail["last_event"] = kind


def _finished_text(data: dict) -> str:
    """Return the final text, or raise for a turn that did not complete."""
    status = data.get("status")
    text = data.get("text", "") or ""
    if status not in (None, "completed"):
        detail = f": {text[:200]}" if text else ""
        raise RuntimeError(f"turn {status}{detail}")
    return text


def _consume_frame(
    frame: dict, tokens: dict[str, int], trail: dict | None = None
) -> str | None:
    if frame.get("id") == "2" and "error" in frame:
        raise RuntimeError(frame["error"].get("message", "prompt failed"))
    params = frame.get("params")
    if not isinstance(params, dict):
        # A response frame (has an id) is normal. Anything else is invalid.
        if trail is not None and "id" not in frame:
            trail["invalid_frames"] = trail.get("invalid_frames", 0) + 1
        return None
    kind = params.get("event")
    data = params.get("data") or {}
    if trail is not None:
        _record_event(trail, kind)
    if kind == "usage":
        _add_tokens(tokens, data)
        return None
    if kind == "tool_approval_requested":
        raise RuntimeError("tool approval requested and not answered")
    if kind == "turn_finished":
        return _finished_text(data)
    if kind == "question_state" and data.get("question"):
        raise RuntimeError("task asked the benchmark a question")
    return None


def _last_event_note(trail: dict) -> str:
    last = trail.get("last_event")
    return f" (last event: {last})" if last else " (no event received)"


def _collect_turn(
    process: subprocess.Popen,
    prompt: str,
    timeout: float,
    tokens: dict[str, int],
    trail: dict | None = None,
) -> str:
    trail = trail if trail is not None else {}
    _send_prompt(process, prompt)
    deadline = time.monotonic() + timeout
    while True:
        frame = read_json_line(process.stdout, deadline, trail)
        if frame is None:
            if time.monotonic() < deadline:
                # The stream closed before the deadline: the server exited.
                try:
                    code = process.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    code = None
                raise RuntimeError(
                    f"server exited (code {code}) before turn_finished"
                    + _last_event_note(trail)
                )
            raise TimeoutError("turn timed out" + _last_event_note(trail))
        text = _consume_frame(frame, tokens, trail)
        if text is not None:
            return text


def _finish(
    process: subprocess.Popen,
    stderr_reader: threading.Thread,
    stderr_lines: list[str],
    error: str | None,
) -> str | None:
    try:
        if process.stdin is not None:
            process.stdin.close()
    except Exception:  # cleanup is best effort
        LOGGER.debug("failed to close benchmark input", exc_info=True)
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        process.kill()
    stderr_reader.join(timeout=1)
    if not error:
        return error
    detail = " ".join("".join(stderr_lines).split())
    return f"{error}: {detail[-300:]}" if detail else error


def _start_server(args: list[str], cwd: Path) -> subprocess.Popen:
    process = subprocess.Popen(
        args,
        cwd=cwd,
        env=os.environ.copy(),
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    if process.stdout is not None:
        _STDOUT_BUFFERS.pop(process.stdout.fileno(), None)
    return process


def _drain_stderr(process: subprocess.Popen, lines: list[str]) -> None:
    if process.stderr is None:
        return
    try:
        lines.extend(process.stderr)
    except (OSError, ValueError):
        LOGGER.debug("failed to read benchmark stderr", exc_info=True)


def _run_turn(
    process: subprocess.Popen,
    prompt: str,
    timeout: float,
    tokens: dict[str, int],
    started: float,
    stderr_reader: threading.Thread,
    stderr_lines: list[str],
    state: Path,
    trail: dict | None = None,
) -> tuple[str, str | None, float]:
    final_text = ""
    error = None
    try:
        _initialize(process, timeout)
        final_text = _collect_turn(process, prompt, timeout, tokens, trail)
    except Exception as exc:  # noqa: BLE001 - benchmark records every failure
        error = str(exc)
    finally:
        elapsed = time.perf_counter() - started
        error = _finish(process, stderr_reader, stderr_lines, error)
        shutil.rmtree(state, ignore_errors=True)
    return final_text, error, elapsed


def run_spore_task(
    harness: Harness,
    prompt: str,
    cwd: Path,
    model: str | None,
    timeout: float,
    thinking_level: str | None = None,
) -> dict:
    server = _spore_server_path(harness)
    if not server:
        return {"error": "spore-server not found"}

    state = _benchmark_state_dir()
    args = _server_args(server, cwd, state, model, thinking_level)
    started = time.perf_counter()
    process = _start_server(args, cwd)
    stderr_lines: list[str] = []
    stderr_reader = threading.Thread(
        target=_drain_stderr, args=(process, stderr_lines), daemon=True
    )
    stderr_reader.start()
    tokens = {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0}
    trail: dict = {}
    final_text, error, elapsed = _run_turn(
        process,
        prompt,
        timeout,
        tokens,
        started,
        stderr_reader,
        stderr_lines,
        state,
        trail,
    )
    return {
        "elapsed_s": round(elapsed, 3),
        "tokens": tokens,
        "event_trail": trail,
        "total_tokens": tokens["input"] + tokens["output"],
        "final_text": final_text[-500:],
        "error": error,
        # These are request labels, not proof that the provider enforced the
        # level. "effective" only echoes the request when the harness reported
        # no error for this run.
        "requested_reasoning": thinking_level,
        "effective_reasoning": thinking_level if error is None else None,
    }


def _pi_command(harness, model, thinking_level, prompt):
    args = [
        *harness.command,
        "--print",
        "--mode",
        "json",
        "--no-session",
        "-ne",
        "-ns",
        "-np",
        "-nc",
        "--no-mcp",
        "--model",
        model,
    ]
    if thinking_level:
        # Pass the level through verbatim. Pi rejects levels it does not
        # support; the benchmark records that failure instead of substituting
        # another level.
        args += ["--thinking", thinking_level]
    args.append(prompt)
    return args


def _pi_message(event, tokens):
    message = event.get("message") or {}
    if message.get("role") != "assistant":
        return None, None
    if message.get("stopReason") == "error":
        return None, message.get("errorMessage") or (
            "assistant message stopped with error"
        )
    usage = message.get("usage") or {}
    tokens["input"] += int(usage.get("input", 0) or 0)
    tokens["output"] += int(usage.get("output", 0) or 0)
    tokens["cache_read"] += int(usage.get("cacheRead", 0) or 0)
    tokens["cache_write"] += int(usage.get("cacheWrite", 0) or 0)
    texts = [
        part.get("text", "")
        for part in message.get("content", [])
        if isinstance(part, dict)
    ]
    if not texts:
        return None, None
    return "".join(texts), None


def _pi_stream_result(stdout, tokens):
    final_text = ""
    reported_error = None
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        kind = event.get("type")
        if kind == "error":
            detail = event.get("error") or event.get("message") or "error event"
            reported_error = str(detail)
            continue
        if kind != "message_end":
            continue
        text, message_error = _pi_message(event, tokens)
        if message_error is not None:
            reported_error = message_error
        if text is not None:
            final_text = text
    return final_text, reported_error


def _pi_error(result, reported_error):
    if result.returncode != 0:
        return f"exit {result.returncode}: {result.stderr[-300:]}"
    if reported_error:
        return f"harness reported error: {reported_error}"
    return None


def run_pi_task(
    harness: Harness,
    prompt: str,
    cwd: Path,
    model: str | None,
    timeout: float,
    thinking_level: str | None = None,
) -> dict:
    if not model:
        return {
            "error": "Pi-family tasks need --model provider/model",
            "requested_reasoning": thinking_level,
            "effective_reasoning": None,
        }
    args = _pi_command(harness, model, thinking_level, prompt)
    started = time.perf_counter()
    try:
        result = subprocess.run(
            args,
            check=False,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return {
            "elapsed_s": timeout,
            "error": "task timed out",
            "tokens": {},
            "requested_reasoning": thinking_level,
            "effective_reasoning": None,
        }
    elapsed = time.perf_counter() - started
    tokens = {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0}
    final_text, reported_error = _pi_stream_result(result.stdout, tokens)
    error = _pi_error(result, reported_error)
    return {
        "elapsed_s": round(elapsed, 3),
        "tokens": tokens,
        "total_tokens": tokens["input"] + tokens["output"],
        "final_text": final_text[-500:],
        "error": error,
        # These are request labels, not proof that the provider enforced the
        # level. "effective" only echoes the request when the harness reported
        # no error for this run.
        "requested_reasoning": thinking_level,
        "effective_reasoning": thinking_level if error is None else None,
    }


def run_task(
    harness: Harness,
    task: Path,
    model: str | None,
    timeout: float,
    thinking_level: str | None = None,
) -> dict:
    repo = task / "repo"
    verify = task / "verify.py"
    prompt = (task / "prompt.md").read_text()
    work = Path(tempfile.mkdtemp(prefix=f"spore-bench-{task.name}-"))
    try:
        shutil.copytree(repo, work, dirs_exist_ok=True)
        if harness.adapter == "spore":
            outcome = run_spore_task(
                harness, prompt, work, model, timeout, thinking_level
            )
        elif harness.adapter == "pi":
            outcome = run_pi_task(harness, prompt, work, model, timeout, thinking_level)
        else:
            return {
                "solved": False,
                "error": f"no task adapter for {harness.name}",
                "requested_reasoning": thinking_level,
                "effective_reasoning": None,
            }
        # requested_reasoning is the CLI label. effective_reasoning echoes it
        # only when the harness run reported no error; verification failure does
        # not change it because the model run itself succeeded.
        outcome.setdefault("requested_reasoning", thinking_level)
        if outcome.get("error") is None:
            outcome.setdefault("effective_reasoning", thinking_level)
        else:
            outcome["effective_reasoning"] = None
        environment = os.environ.copy()
        environment["PYTHONPATH"] = str(work)
        verified = subprocess.run(
            [sys.executable, str(verify)],
            check=False,
            cwd=work,
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=30,
        )
        outcome["solved"] = verified.returncode == 0
        outcome["verify_output"] = verified.stdout[-500:]
        return outcome
    except Exception as exc:  # noqa: BLE001 - benchmark records every failure
        return {
            "solved": False,
            "error": str(exc),
            "requested_reasoning": thinking_level,
            "effective_reasoning": None,
        }
    finally:
        shutil.rmtree(work, ignore_errors=True)


def build_baseline(commit: str) -> Harness:
    """Build the Spore binaries of `commit` and return them as one harness.

    The tree is extracted with `git archive`, so the working copy stays clean and
    the commit is measured exactly as it was. The build directory is kept for
    inspection, and each invocation builds into a new one.
    """
    root = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"],
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    archive = subprocess.run(
        ["git", "-C", root, "archive", commit],
        capture_output=True,
        check=True,
    ).stdout
    work = Path(tempfile.mkdtemp(prefix=f"spore-baseline-{commit[:7]}-"))
    subprocess.run(["tar", "-x", "-C", str(work)], input=archive, check=True)
    env = os.environ.copy()
    print(f"building baseline {commit} in {work}", file=sys.stderr)
    if (work / "go.mod").is_file():
        # The archive has no Git directory, so Go cannot stamp a revision.
        env["GOFLAGS"] = "-buildvcs=false"
        subprocess.run(["make", "build"], cwd=work, env=env, check=True)
        binary = work / "build" / "go" / "spore-tui"
    else:
        # A baseline from before the Go port needs the Rust toolchain.
        env["CARGO_TARGET_DIR"] = str(work / "target")
        command = ["cargo", "build", "--locked", "-p", "spore-tui"]
        subprocess.run([*command, "-p", "spore-server"], cwd=work, env=env, check=True)
        binary = work / "target" / "debug" / "spore-tui"
    return Harness(
        name=f"baseline-{commit[:7]}",
        command=[str(binary)],
        adapter="spore",
        startup_args=["--version"],
        idle_args=[],
    )


def token_summary(results: dict) -> list[dict]:
    """Tokens per harness, in run order, so two versions compare like for like.

    `per_solved` is the token cost of one solved task. It is the number to
    compare when the two versions solve a different share of the tasks.
    """
    order = [harness["name"] for harness in results.get("harnesses", [])]
    summary = []
    for name in order:
        rows = [row for row in results["tasks"] if row["harness"] == name]
        if not rows:
            continue
        tokens = [row.get("total_tokens", 0) or 0 for row in rows]
        solved = sum(1 for row in rows if row.get("solved"))
        total = sum(tokens)
        summary.append(
            {
                "harness": name,
                "runs": len(rows),
                "solved": solved,
                "total": total,
                "median": int(median(tokens)),
                "per_solved": (total / solved) if solved else None,
            }
        )
    base = next((entry["per_solved"] for entry in summary if entry["per_solved"]), None)
    for entry in summary:
        cost = entry["per_solved"]
        if base and cost is not None and entry is not summary[0]:
            entry["vs"] = f"{(cost - base) / base * 100:+.1f}%"
        else:
            entry["vs"] = "-"
    return summary


def print_table(title: str, rows: list[dict], columns: list[str]) -> None:
    print(f"\n{title}")
    if not rows:
        print("  (no data)")
        return
    width = {
        name: max(len(name), *(len(str(row.get(name, "-"))) for row in rows))
        for name in columns
    }
    print("  " + "  ".join(name.ljust(width[name]) for name in columns))
    for row in rows:
        print(
            "  "
            + "  ".join(str(row.get(name, "-")).ljust(width[name]) for name in columns)
        )


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--harness", action="append", default=[], help="name=command; repeatable"
    )
    parser.add_argument(
        "--adapter",
        action="append",
        default=[],
        help="name=spore|pi|opencode; repeatable",
    )
    parser.add_argument(
        "--list", action="store_true", help="list detected harnesses and exit"
    )
    parser.add_argument("--startup", action="store_true")
    parser.add_argument("--idle", action="store_true")
    parser.add_argument("--tasks", action="store_true")
    parser.add_argument("--all", action="store_true")
    parser.add_argument(
        "--model", default=DEFAULT_MODEL, help="provider/model for task runs"
    )
    parser.add_argument(
        "--thinking-level",
        choices=THINKING_LEVELS,
        default=DEFAULT_THINKING_LEVEL,
        help="requested reasoning level for task runs; omit for the default of the benchmark route",
    )
    parser.add_argument("--runs", type=int, default=5, help="startup repetitions")
    parser.add_argument("--idle-seconds", type=float, default=3.0)
    parser.add_argument(
        "--reps", type=int, default=1, help="repetitions per coding task"
    )
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--json-out", help="write results JSON here")
    parser.add_argument(
        "--baseline-commit",
        help="git commit to build and measure as a second harness, for example df2fa592",
    )
    return parser


def _parse_args() -> argparse.Namespace:
    return _build_parser().parse_args()


def _load_harnesses(args: argparse.Namespace) -> list[Harness]:
    harnesses = parse_harnesses(args.harness)
    adapters = {}
    for item in args.adapter:
        name, path = item.split("=", 1)
        adapters[name] = path
    for harness in harnesses:
        if harness.name in adapters:
            harness.adapter = adapters[harness.name]
        probe(harness)
    if args.baseline_commit:
        # First, so the token table compares every later harness with it.
        baseline = build_baseline(args.baseline_commit)
        probe(baseline)
        harnesses.insert(0, baseline)
    return harnesses


def _list_harnesses(harnesses: list[Harness]) -> int:
    for harness in harnesses:
        status = "available" if harness.available else f"skipped: {harness.reason}"
        print(
            f"{harness.name:10} {harness.adapter:8} {' '.join(harness.command):40} {status}"
        )
    if not harnesses:
        print(
            "No harnesses detected on PATH. Use --harness name=command.",
            file=sys.stderr,
        )
        return 1
    return 0


def _select_modes(args: argparse.Namespace) -> None:
    if not (args.startup or args.idle or args.tasks or args.all):
        args.startup = args.idle = True
        if args.model:
            args.tasks = True
    if args.all:
        args.startup = args.idle = args.tasks = True


def _run_task_rows(harness: Harness, args: argparse.Namespace, results: dict) -> None:
    if not args.model:
        print(f"skip tasks for {harness.name}: --model is required", file=sys.stderr)
        return
    task_dirs = sorted(path for path in TASKS.iterdir() if (path / "repo").is_dir())
    for task in task_dirs:
        for rep in range(args.reps):
            row = run_task(harness, task, args.model, args.timeout, args.thinking_level)
            row.update({"harness": harness.name, "task": task.name, "rep": rep + 1})
            results["tasks"].append(row)
            print(
                f"{harness.name} {task.name} rep {rep + 1}: "
                f"{'solved' if row.get('solved') else 'failed'} "
                f"{row.get('elapsed_s', '-')}s "
                f"{row.get('total_tokens', '-')} tokens",
                file=sys.stderr,
            )


def _run_harness(harness: Harness, args: argparse.Namespace, results: dict) -> None:
    if not harness.available:
        print(f"skip {harness.name}: {harness.reason}", file=sys.stderr)
        return
    results["harnesses"].append(
        {"name": harness.name, "adapter": harness.adapter, "command": harness.command}
    )
    if args.startup:
        row = startup_benchmark(harness, args.runs)
        row["harness"] = harness.name
        results["startup"].append(row)
    if args.idle:
        row = idle_memory(harness, args.idle_seconds)
        row["harness"] = harness.name
        results["idle"].append(row)
    if args.tasks:
        _run_task_rows(harness, args, results)


def _print_results(harnesses: list[Harness], results: dict) -> None:
    if results["startup"]:
        print_table(
            "Startup",
            results["startup"],
            ["harness", "median_ms", "min_ms", "failures"],
        )
    if results["idle"]:
        print_table(
            "Idle memory", results["idle"], ["harness", "rss_mb", "processes", "reason"]
        )
    if not results["tasks"]:
        return
    print_table(
        "Coding tasks",
        results["tasks"],
        [
            "harness",
            "task",
            "solved",
            "elapsed_s",
            "total_tokens",
            "requested_reasoning",
            "effective_reasoning",
            "error",
        ],
    )
    print("\nAccuracy")
    for harness in harnesses:
        rows = [row for row in results["tasks"] if row["harness"] == harness.name]
        if not rows:
            continue
        solved = sum(1 for row in rows if row.get("solved"))
        tokens = sum(row.get("total_tokens", 0) or 0 for row in rows)
        seconds = sum(row.get("elapsed_s", 0) or 0 for row in rows)
        print(
            f"  {harness.name:10} {solved}/{len(rows)} solved  "
            f"{seconds:.1f}s  {tokens} tokens"
        )
    summary = token_summary(results)
    if len(summary) > 1:
        print_table(
            "Tokens per harness",
            [
                {
                    "harness": entry["harness"],
                    "runs": entry["runs"],
                    "solved": entry["solved"],
                    "total": entry["total"],
                    "median": entry["median"],
                    "per_solved": (
                        f"{entry['per_solved']:.0f}"
                        if entry["per_solved"] is not None
                        else "-"
                    ),
                    "vs": entry["vs"],
                }
                for entry in summary
            ],
            ["harness", "runs", "solved", "total", "median", "per_solved", "vs"],
        )


def _results_path(args: argparse.Namespace) -> Path:
    if args.json_out:
        return Path(args.json_out)
    RESULTS.mkdir(exist_ok=True)
    return RESULTS / time.strftime("%Y%m%d-%H%M%S.json")


def main() -> int:
    args = _parse_args()
    harnesses = _load_harnesses(args)
    if args.list:
        return _list_harnesses(harnesses)
    _select_modes(args)

    results: dict = {
        "generated": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "model": args.model,
        # Requested reasoning level only; this is not proof of enforcement.
        "thinking_level": args.thinking_level,
        "harnesses": [],
        "startup": [],
        "idle": [],
        "tasks": [],
    }
    requested = args.thinking_level or "provider default (no explicit level)"
    print(f"Thinking level: {requested}")

    for harness in harnesses:
        _run_harness(harness, args, results)

    _print_results(harnesses, results)
    path = _results_path(args)
    path.write_text(json.dumps(results, indent=2) + "\n")
    print(f"\nwrote {path}")
    if not (results["startup"] or results["idle"] or results["tasks"]):
        print(
            "No benchmark ran. Check the harness names and arguments.", file=sys.stderr
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
