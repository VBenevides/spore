"""Behaviors that no Rust test names. Each test drives the binaries from outside."""

import fcntl
import hashlib
import json
import os
import pty
import re
import select
import signal
import struct
import subprocess
import tempfile
import termios
import threading
import time
import unittest
import uuid
from http.server import ThreadingHTTPServer
from pathlib import Path
from unittest import mock

import acceptance
from parity import Provider

# A new placeholder for each run. The fake provider accepts any value.
SECRET = uuid.uuid4().hex


class Base(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="spore-behavior-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        home = self.root / "home"
        home.mkdir()
        patch = mock.patch.dict(os.environ, {"HOME": str(home)})
        patch.start()
        self.addCleanup(patch.stop)
        for name in (
            "COLORFGBG",
            "SPORE_LIGHT",
            "SPORE_THEME",
            "SPORE_KEY_TRACE",
            "NO_COLOR",
            "OURO_BIN",
            "RIPGREP_CONFIG_PATH",
        ):
            os.environ.pop(name, None)
        self.project = acceptance.Project(self.root)
        self.state = self.root / "state"

    def cli(self, *arguments):
        return subprocess.run(
            [
                str(acceptance.SERVER),
                *arguments,
                "--state-dir",
                str(self.state),
                "--workspace",
                str(self.project.work),
                "--backend",
                "none",
            ],
            stdin=subprocess.DEVNULL,
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
        )

    def serve(self, *extra, endpoint=None):
        original = self.project.args

        def args(resume=None, scripted=True):
            return [*original(resume, scripted), *extra]

        with mock.patch.object(self.project, "args", args):
            rpc = acceptance.Rpc(self.project, endpoint=endpoint)
        self.addCleanup(rpc.close)
        return rpc

    def terminal(self, ready, keys=b"", **environment):
        """Run the TUI in a pseudo terminal until ready appears."""
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        child = subprocess.Popen(
            [
                str(acceptance.TUI),
                "--server",
                str(acceptance.SERVER),
                *self.project.args(),
            ],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env={
                **os.environ,
                "TERM": "xterm-256color",
                "COLORTERM": "truecolor",
                **environment,
            },
        )
        capture = bytearray()

        def drain(seconds):
            deadline = time.monotonic() + seconds
            while time.monotonic() < deadline:
                if select.select([master], [], [], 0.05)[0]:
                    try:
                        capture.extend(os.read(master, 65536))
                    except OSError:
                        return
                    if b"\x1b[6n" in capture[-4096:]:
                        os.write(master, b"\x1b[1;1R")

        try:
            deadline = time.monotonic() + 20
            while ready not in capture and time.monotonic() < deadline:
                drain(0.1)
            self.assertIn(ready, capture, bytes(capture[-2000:]))
            drain(0.5)
            if keys:
                os.write(master, keys)
                drain(0.5)
        finally:
            child.kill()
            child.wait()
            os.close(master)
            os.close(slave)
        return bytes(capture)


class ServerFlags(Base):
    def test_mode_flags(self):
        for flag, mode in (("--plan", "plan"), ("--exec", "exec")):
            with self.subTest(flag):
                rpc = self.serve(flag)
                self.assertEqual(rpc.initial["result"]["state"]["mode"], mode)
                rpc.close()

    def test_delegate_flag(self):
        for flag, enabled in (("--delegate", True), ("--no-delegate", False)):
            with self.subTest(flag):
                rpc = self.serve(flag)
                state = rpc.initial["result"]["state"]
                self.assertEqual(state["delegation"]["enabled"], enabled)
                rpc.close()

    def test_document_worker_answers_invalid_input(self):
        result = subprocess.run(
            [str(acceptance.SERVER), "--document-worker"],
            input="garbage\n",
            check=False,
            capture_output=True,
            text=True,
            timeout=20,
        )
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout), {"result": {"Err": "InvalidRange"}})

    def test_account_select_and_remove_refuse_unknown_accounts(self):
        self.assertEqual(json.loads(self.cli("accounts", "openai").stdout), [])
        for flag in ("--select", "--remove"):
            with self.subTest(flag):
                result = self.cli("accounts", "openai", flag, "absent")
                self.assertEqual(result.returncode, 1)
                self.assertIn("account does not exist", result.stderr)

    def test_goal_start_keeps_the_budget(self):
        result = self.cli(
            "goal",
            "start",
            "do the thing",
            "--session",
            "s1",
            "--tokens",
            "10",
            "--retries",
            "2",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        goal = json.loads(result.stdout)
        self.assertEqual(goal["objective"], "do the thing")
        self.assertEqual(goal["budget"], {"max_tokens": 10, "max_retries": 2})

    def test_prompt_show_includes_the_customization(self):
        marker = "parity-customization-marker"
        source = self.root / "prompt.md"
        source.write_text(marker + "\n")
        source.chmod(0o600)
        self.assertNotIn(marker, self.cli("prompt", "show").stdout)
        self.assertEqual(self.cli("prompt", "set", str(source)).returncode, 0)
        self.assertIn(marker, self.cli("prompt", "show").stdout)

    def test_branch_checks_the_record_count_and_page(self):
        rpc = self.serve()
        rpc.turn("Fix the calculator.")
        rpc.close()
        session, records = self.project.records()
        count = str(len(records))
        # The scripted session saves its script path. Recovery refuses a script.
        configuration = self.state / "config.yml"
        self.assertIn("script:", configuration.read_text())
        refused = self.cli("branch", session, "--expected-records", count)
        self.assertIn("recovery commands cannot run a provider", refused.stderr)
        configuration.unlink()
        wrong = self.cli("branch", session, "--expected-records", "1")
        self.assertEqual(wrong.returncode, 1, wrong.stdout)
        branched = self.cli(
            "branch", session, "--expected-records", count, "--page", "1"
        )
        self.assertEqual(branched.returncode, 0, branched.stderr)
        journals = list((self.state / "sessions").glob("*.jsonl"))
        self.assertEqual(len(journals), 2, journals)

    def test_shell_home_sets_the_command_home(self):
        relative = self.cli("prompt", "show", "--shell-home", "relative")
        self.assertIn("--shell-home must be an absolute path", relative.stderr)
        shell_home = self.root / "shell-home"
        shell_home.mkdir(mode=0o700)
        rpc = self.serve("--shell-home", str(shell_home))
        rpc.send("exec", {"command": 'printf %s "$HOME"'})
        while True:
            value = rpc.receive()
            event = value.get("params", {})
            if event.get("event") == "exec_finished":
                break
        self.assertIn(str(shell_home), event["data"]["output"])


class Configuration(Base):
    def test_instruction_files_reach_the_model(self):
        marker = "parity-instruction-marker"
        (self.project.work / "NOTES.md").write_text(marker + "\n")
        Provider.requests = []
        server = acceptance_server(self)
        configuration = self.root / "provider.json"
        configuration.write_text(
            json.dumps(
                {
                    "provider": "open_ai",
                    "endpoint": server,
                    "instruction_files": ["NOTES.md"],
                    "project_trust": [
                        {
                            "project_root": str(self.project.work),
                            "configuration": "NOTES.md",
                            "sha256": hashlib.sha256(
                                (marker + "\n").encode()
                            ).hexdigest(),
                        }
                    ],
                }
            )
        )
        child = subprocess.run(
            [
                str(acceptance.TUI),
                "--plain",
                "--server",
                str(acceptance.SERVER),
                *self.project.args(scripted=False),
                "--config",
                str(configuration),
            ],
            input="Say hello.\n",
            check=False,
            capture_output=True,
            text=True,
            timeout=30,
            env={**os.environ, "OPENAI_API_KEY": SECRET},
        )
        self.assertEqual(child.stdout.strip(), "Hello.", child.stderr)
        self.assertIn(marker, json.dumps(Provider.requests[0]["body"]))


def acceptance_server(case):
    server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    case.addCleanup(server.server_close)
    case.addCleanup(server.shutdown)
    return f"http://127.0.0.1:{server.server_port}/"


class Environment(Base):
    def test_ouro_bin_selects_the_executable(self):
        binary = self.root / "tools" / "ouro"
        binary.parent.mkdir()
        binary.write_text("#!/bin/sh\nexit 0\n")
        binary.chmod(0o755)

        def installed(**environment):
            with mock.patch.dict(os.environ, {"PATH": "/usr/bin:/bin", **environment}):
                rpc = self.serve()
            rpc.send("get_settings")
            entries = {row["key"]: row for row in rpc.result()["entries"]}
            rpc.close()
            return entries["extensions.ouro.installed"]["value"]

        self.assertFalse(installed())
        self.assertTrue(installed(OURO_BIN=str(binary)))
        binary.chmod(0o777)
        self.assertFalse(installed(OURO_BIN=str(binary)))

    def test_light_background_changes_the_palette(self):
        ready = b"approval off"
        dark = self.terminal(ready)
        self.assertNotEqual(colors(dark), colors(self.terminal(ready, SPORE_LIGHT="1")))
        system = {"SPORE_THEME": "system"}
        on_dark = colors(self.terminal(ready, COLORFGBG="15;0", **system))
        on_light = colors(self.terminal(ready, COLORFGBG="0;15", **system))
        self.assertNotEqual(on_dark, on_light)

    def test_signal_restores_the_terminal(self):
        for number in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
            with self.subTest(signal=number.name):
                master, slave = pty.openpty()
                fcntl.ioctl(
                    slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0)
                )
                before = termios.tcgetattr(slave)
                child = subprocess.Popen(
                    [
                        str(acceptance.TUI),
                        "--server",
                        str(acceptance.SERVER),
                        *self.project.args(),
                    ],
                    stdin=slave,
                    stdout=slave,
                    stderr=slave,
                    env={**os.environ, "TERM": "xterm-256color"},
                )
                capture = bytearray()

                def drain(done, master=master, capture=capture):
                    deadline = time.monotonic() + 15
                    while not done() and time.monotonic() < deadline:
                        if select.select([master], [], [], 0.05)[0]:
                            capture.extend(os.read(master, 65536))
                            if b"\x1b[6n" in capture[-4096:]:
                                os.write(master, b"\x1b[1;1R")

                try:
                    drain(
                        lambda capture=capture: (
                            b"approval off" in acceptance.screen_words(capture)
                        )
                    )
                    child.send_signal(number)
                    drain(lambda child=child: child.poll() is not None)
                    self.assertIsNotNone(child.poll(), "the client did not exit")
                    self.assertEqual(termios.tcgetattr(slave), before)
                    self.assertIn(b"\x1b[?1049l", capture)
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait()
                    os.close(master)
                    os.close(slave)

    def test_key_trace_is_private(self):
        trace = self.root / "keys.log"
        self.terminal(b"approval off", keys=b"x", SPORE_KEY_TRACE=str(trace))
        self.assertEqual(trace.stat().st_mode & 0o777, 0o600)
        self.assertIn("x", trace.read_text())


def colors(capture):
    """The set of true color codes that the terminal received."""
    return set(re.findall(rb"[34]8;2;\d+;\d+;\d+", capture))


class RemoteClient(Base):
    def run_tui(self, host):
        return subprocess.run(
            [
                str(acceptance.TUI),
                "--plain",
                "--ssh",
                host,
                "--remote-server",
                "/opt/spore/spore-server",
                "--workspace",
                "/srv/work",
            ],
            input="hello",
            check=False,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def test_ssh_connects_to_the_named_host(self):
        # The .invalid domain never resolves, so no connection leaves the host.
        result = self.run_tui("user@spore.invalid")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ssh: Could not resolve hostname spore.invalid", result.stderr)

    def test_ssh_refuses_an_option_as_host(self):
        result = self.run_tui("-oProxyCommand=x")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("SSH target must be a bounded host alias", result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
