"""Offline first-version acceptance checks. No account credentials are required."""

import argparse
import fcntl
import json
import os
import pty
import re
import select
import socket
import ssl
import struct
import subprocess
import tempfile
import termios
import threading
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def binary(variable, name):
    """Return the binary under test. Set the variable to test another build."""
    path = Path(os.environ.get(variable) or ROOT / "build/go" / name).resolve()
    if os.environ.get(variable) and not os.access(path, os.X_OK):
        raise SystemExit(f"{variable}: no executable at {path}")
    return path


def isolate_home():
    """Keep the binaries under test away from the real state and configuration."""
    home = tempfile.TemporaryDirectory(prefix="spore-test-home-")
    for key in list(os.environ):
        if key.startswith("XDG_") or key in ("SPORE_HOME", "SPORE_STATE_DIR"):
            del os.environ[key]
    os.environ["HOME"] = home.name
    return home


TEST_HOME = isolate_home()
SERVER = binary("SPORE_TEST_SERVER", "spore-server")
TUI = binary("SPORE_TEST_TUI", "spore-tui")
BACKEND = "none"
CONTAINER_IMAGE = None
ANSWER = "Updated answer; tests passed."
TASK_SCRIPT = "calculator.py"
RESUMED_MESSAGE = "Resumed without changes."

JOURNALS = "*.jsonl"


def read_terminal(master):
    """Read the terminal output and answer a cursor position query."""
    data = os.read(master, 65536)
    if b"\x1b[6n" in data:
        os.write(master, b"\x1b[1;1R")
    return data


def screen_words(capture):
    """Terminal output as words. Clients differ in how they move the cursor."""
    text = re.sub(rb"\x1b\[[0-9;?<>]*[ -/]*[@-~]|\x1b[()].|\x08", b" ", bytes(capture))
    return b" ".join(text.split())


def reply(text="", calls=()):
    return {
        "text": text,
        "tool_calls": list(calls),
        "usage": {
            "input_tokens": 5,
            "output_tokens": 2,
            "cache_read_tokens": 0,
            "cache_write_tokens": 0,
        },
        "stop_reason": "tool_calls" if calls else "stop",
    }


def step(name, arguments, identifier):
    return {
        "reply": reply(calls=[{"id": identifier, "name": name, "arguments": arguments}])
    }


class Project:
    def __init__(self, root):
        self.root = root
        self.work = root / "work"
        self.work.mkdir()
        (self.work / TASK_SCRIPT).write_text("def answer():\n    return 40\n")
        (self.work / "test_calculator.py").write_text(
            "import os\nimport unittest\nfrom calculator import answer\n"
            "class Check(unittest.TestCase):\n"
            "    def test_answer(self): self.assertEqual(answer(), 42)\n"
            "    def test_environment(self): self.assertNotIn('OPENAI_API_KEY', os.environ)\n"
        )
        self.script = root / "script.json"
        self.write_script(
            [
                step("read", {"path": TASK_SCRIPT}, "read-1"),
                step(
                    "edit",
                    {
                        "path": TASK_SCRIPT,
                        "old_text": "return 40",
                        "new_text": "return 42",
                    },
                    "edit-1",
                ),
                step(
                    "bash",
                    {"command": "python3 -m unittest discover -v", "timeout_ms": 5000},
                    "test-1",
                ),
                {
                    "reply": reply(ANSWER),
                    "deltas": ["Updated answer; ", "tests passed."],
                },
            ]
        )

    def write_script(self, value):
        self.script.write_text(json.dumps(value))

    def args(self, resume=None, scripted=True):
        args = [
            "--backend",
            BACKEND,
            "--no-delegate",
            "--act",
            "--approval-policy",
            "off",
            "--workspace",
            str(self.work),
            "--state-dir",
            str(self.root / "state"),
        ]
        if CONTAINER_IMAGE:
            args += ["--container-image", CONTAINER_IMAGE]
        if scripted:
            args += ["--script", str(self.script)]
        if resume:
            args += ["--resume", resume]
        return args

    def records(self):
        journals = list((self.root / "state" / "sessions").glob(JOURNALS))
        if not journals:
            journals = [
                path
                for path in (self.root / "state").glob(JOURNALS)
                if path.name != "approval-profile.jsonl"
            ]
        assert len(journals) == 1, journals
        return journals[0].stem, [
            json.loads(line)["entry"] for line in journals[0].read_text().splitlines()
        ]


class Rpc:
    def __init__(self, project, resume=None, endpoint=None):
        env = os.environ.copy()
        env["OPENAI_API_KEY"] = "spore-acceptance-not-a-real-key"
        args = project.args(resume, scripted=endpoint is None)
        if endpoint is not None:
            configuration = project.root / "provider.json"
            configuration.write_text(
                json.dumps({"provider": "open_ai", "endpoint": endpoint})
            )
            args += ["--config", str(configuration)]
        self.child = subprocess.Popen(
            [str(SERVER), *args],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        stdin, stdout, stderr = self.child.stdin, self.child.stdout, self.child.stderr
        assert stdin is not None and stdout is not None and stderr is not None
        self.input, self.output, self.errors = stdin, stdout, stderr
        self.sequence = 0
        self.send("initialize", {"version": 1})
        self.initial = self.receive()
        assert "result" in self.initial, self.initial

    def send(self, method, params=None, identifier=None):
        self.sequence += 1
        request = {
            "jsonrpc": "2.0",
            "id": identifier or str(self.sequence),
            "method": method,
        }
        if params is not None:
            request["params"] = params
        self.input.write(json.dumps(request).encode() + b"\n")
        self.input.flush()
        return request["id"]

    def receive(self):
        # Use unbuffered descriptor reads to enforce a real deadline.
        deadline = time.monotonic() + 10
        data = bytearray()
        while time.monotonic() < deadline:
            ready, _, _ = select.select([self.output], [], [], 0.2)
            if ready:
                byte = os.read(self.output.fileno(), 1)
                if not byte:
                    raise AssertionError(
                        "server exited: " + self.errors.read().decode()
                    )
                data += byte
                if byte == b"\n":
                    return json.loads(data)
        raise AssertionError("server response deadline exceeded")

    def reply(self):
        """Return the next reply and skip the event notifications."""
        while True:
            value = self.receive()
            if value.get("method") != "event":
                return value

    def result(self):
        while True:
            value = self.receive()
            if "error" in value:
                raise AssertionError(value["error"])
            if "result" in value:
                return value["result"]

    def turn(self, text):
        self.send("prompt", {"text": text})
        events = []
        while True:
            value = self.receive()
            if value.get("method") == "event":
                event = value["params"]
                events.append(event)
                if event["event"] == "turn_finished":
                    return events
            else:
                assert "error" not in value, value

    def close(self):
        if self.child.poll() is None:
            try:
                self.send("shutdown")
                self.input.close()
            except (BrokenPipeError, ValueError):
                pass
        try:
            status = self.child.wait(timeout=12)
            assert status == 0, self.errors.read().decode()
        finally:
            if self.child.poll() is None:
                self.child.kill()
                self.child.wait()
            self.output.close()
            self.errors.close()


class Acceptance(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="spore-acceptance-")
        self.addCleanup(self.directory.cleanup)
        self.project = Project(Path(self.directory.name))

    def check_work(self):
        self.assertIn("return 42", (self.project.work / TASK_SCRIPT).read_text())
        session, records = self.project.records()
        intents = [entry for entry in records if entry["type"] == "tool_intent"]
        self.assertEqual(len(intents), 3)
        outcomes = [entry for entry in records if entry["type"] == "tool_outcome"]
        self.assertEqual(len(outcomes), 3)
        self.assertFalse(any(entry["message"]["is_error"] for entry in outcomes))
        self.assertNotIn("spore-acceptance-not-a-real-key", json.dumps(records))
        return session

    def test_headless_edit_test_restart_and_resume(self):
        rpc = Rpc(self.project)
        try:
            events = rpc.turn("Fix the calculator and run its tests.")
            self.assertEqual(events[-1]["data"]["status"], "completed")
            self.assertEqual(events[-1]["data"]["text"], ANSWER)
            sequences = [event["sequence"] for event in events]
            self.assertEqual(sequences, list(range(1, len(sequences) + 1)))
            rpc.send("state")
            state = rpc.result()
            self.assertIsNone(state["active_turn"])
            self.assertEqual(state["usage"]["input_tokens"], 20)
            self.assertEqual(state["usage"]["output_tokens"], 8)
        finally:
            rpc.close()
        session = self.check_work()
        self.project.write_script([{"reply": reply(RESUMED_MESSAGE)}])
        resumed = Rpc(self.project, session)
        try:
            self.assertGreater(resumed.initial["result"]["state"]["history_entries"], 0)
            events = resumed.turn("Continue without repeating the edit.")
            self.assertEqual(events[-1]["data"]["text"], RESUMED_MESSAGE)
        finally:
            resumed.close()
        self.check_work()

    def test_session_can_switch_immediately_after_a_terminal_event(self):
        self.project.write_script([{"reply": reply("done")}])
        rpc = Rpc(self.project)
        try:
            initial = rpc.initial["result"]["state"]["session"]
            self.assertEqual(rpc.turn("Work")[-1]["data"]["status"], "completed")
            rpc.send("new_session")
            fresh = rpc.result()
            self.assertNotEqual(fresh["session"], initial)
            self.assertEqual(fresh["history_entries"], 0)
            rpc.send("resume", {"session": initial})
            restored = rpc.result()
            self.assertEqual(restored["session"], initial)
            self.assertGreater(restored["history_entries"], 0)
        finally:
            rpc.close()

    def test_plain_client_uses_the_same_coding_loop(self):
        result = subprocess.run(
            [str(TUI), "--plain", "--server", str(SERVER), *self.project.args()],
            input="Fix the calculator and test it.\n",
            check=False,
            text=True,
            capture_output=True,
            timeout=20,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), ANSWER)
        session = self.check_work()
        self.project.write_script([{"reply": reply(RESUMED_MESSAGE)}])
        resumed = subprocess.run(
            [str(TUI), "--plain", "--server", str(SERVER), *self.project.args(session)],
            input="Continue\n",
            check=False,
            text=True,
            capture_output=True,
            timeout=20,
        )
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(resumed.stdout.strip(), RESUMED_MESSAGE)
        self.check_work()

    def test_cancellation_has_one_terminal_outcome(self):
        self.project.write_script([{"reply": reply("not reached"), "delay_ms": 60000}])
        rpc = Rpc(self.project)
        try:
            rpc.send("prompt", {"text": "Wait"})
            while True:
                value = rpc.receive()
                if value.get("params", {}).get("event") == "turn_started":
                    break
            rpc.send("cancel")
            terminals = []
            while not terminals:
                value = rpc.receive()
                if value.get("params", {}).get("event") == "turn_finished":
                    terminals.append(value["params"]["data"])
            self.assertEqual(terminals[0]["status"], "cancelled")
        finally:
            rpc.close()

    def test_disconnect_stops_owned_shell_work(self):
        self.project.write_script(
            [
                step(
                    "bash",
                    {
                        "command": "printf started > started; sleep 2; touch escaped",
                        "timeout_ms": 10000,
                    },
                    "shell-1",
                )
            ]
        )
        rpc = Rpc(self.project)
        rpc.send("prompt", {"text": "Start work"})
        deadline = time.monotonic() + 5
        while (
            not (self.project.work / "started").exists() and time.monotonic() < deadline
        ):
            time.sleep(0.02)
        self.assertTrue((self.project.work / "started").exists())
        rpc.input.close()
        self.assertEqual(rpc.child.wait(timeout=8), 0)
        time.sleep(2.1)
        self.assertFalse((self.project.work / "escaped").exists())
        rpc.close()

    def test_untrusted_tls_certificate_is_rejected(self):
        certificate = self.project.root / "certificate.pem"
        key = self.project.root / "key.pem"
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                str(key),
                "-out",
                str(certificate),
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
            ],
            check=True,
            capture_output=True,
            timeout=10,
        )
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.minimum_version = ssl.TLSVersion.TLSv1_2
        context.load_cert_chain(certificate, key)
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(5)
        self.addCleanup(listener.close)
        accepted = []

        def respond():
            try:
                connection, _ = listener.accept()
                with connection:
                    connection.settimeout(3)
                    with context.wrap_socket(connection, server_side=True) as secure:
                        accepted.append(True)
                        secure.sendall(
                            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n"
                        )
            except OSError:
                pass

        thread = threading.Thread(target=respond, daemon=True)
        thread.start()
        rpc = Rpc(
            self.project, endpoint=f"https://127.0.0.1:{listener.getsockname()[1]}/"
        )
        try:
            final = rpc.turn("Check TLS verification")[-1]["data"]
            self.assertEqual(final["status"], "failed")
            self.assertIn("transport error", final["text"])
            self.assertFalse(accepted)
        finally:
            rpc.close()
            thread.join(timeout=5)
        self.assertFalse(thread.is_alive())

    def _answer_recorded(self) -> bool:
        journals = list((self.project.root / "state" / "sessions").glob(JOURNALS))
        if not journals:
            journals = [
                path
                for path in (self.project.root / "state").glob(JOURNALS)
                if path.name != "approval-profile.jsonl"
            ]
        if not journals:
            return False
        try:
            entries = [
                json.loads(line)["entry"]
                for line in journals[0].read_text().splitlines()
            ]
        except (json.JSONDecodeError, KeyError):
            return False
        return any(entry.get("message", {}).get("text") == ANSWER for entry in entries)

    def _submit_until_answer(self, master: int) -> tuple[bool, bytearray]:
        capture = bytearray()
        deadline = time.monotonic() + 20
        started = time.monotonic()
        submitted = False
        answered_cursor = False
        while time.monotonic() < deadline:
            if select.select([master], [], [], 0.1)[0]:
                capture.extend(os.read(master, 65536))
            if not answered_cursor and b"\x1b[6n" in capture:
                # A terminal answers the cursor-position query. This pty has no
                # terminal emulator, so supply a stable position.
                os.write(master, b"\x1b[1;1R")
                answered_cursor = True
            # A client that never asks for the cursor is ready without it.
            ready = answered_cursor or time.monotonic() - started > 1
            if not submitted and ready and b"approval off" in screen_words(capture):
                # A bare pty sends Enter for both Ctrl+J and Enter, so the test
                # submits one line. Shift+Enter needs the kitty protocol.
                os.write(master, b"Fix calculator and run tests\r")
                submitted = True
            if submitted and self._answer_recorded():
                return True, capture
        return False, capture

    def _user_prompts(self) -> list[str]:
        _, records = self.project.records()
        return [
            entry["message"]["text"]
            for entry in records
            if entry["type"] == "message" and entry["message"]["role"] == "user"
        ]

    def test_terminal_keyboard_and_restore(self):
        master, slave = pty.openpty()
        before = termios.tcgetattr(slave)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        child = subprocess.Popen(
            [str(TUI), "--server", str(SERVER), *self.project.args()],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
        )
        try:
            finished, capture = self._submit_until_answer(master)
            self.assertTrue(finished, capture[-3000:])
            # The composer keeps the submitted text as a draft. Ctrl+U clears
            # each line. Ctrl+D exits only an empty composer. The pty has no
            # terminal, so the test drives those keys directly.
            deadline = time.monotonic() + 15
            time.sleep(1.0)
            after = bytearray()
            while child.poll() is None and time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    try:
                        after.extend(os.read(master, 65536))
                    except OSError:
                        break
                os.write(master, b"\x15\x15")
                time.sleep(0.2)
                os.write(master, b"\x04")
            # A timeout here means the TUI did not exit.
            status = child.wait(timeout=12)
            self.assertEqual(status, 0, "the TUI exited with a failure")
            self.assertEqual(termios.tcgetattr(slave), before)
            self.check_work()
            self.assertEqual(self._user_prompts(), ["Fix calculator and run tests"])
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            os.close(master)
            os.close(slave)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--backend", choices=["none", "bubblewrap", "docker", "podman"], default="none"
    )
    parser.add_argument("--container-image")
    options, remaining = parser.parse_known_args()
    BACKEND = options.backend
    CONTAINER_IMAGE = options.container_image
    if BACKEND in ("docker", "podman") and not CONTAINER_IMAGE:
        parser.error("container backends require --container-image with a local image")
    unittest.main(argv=[__file__, *remaining], verbosity=2)
