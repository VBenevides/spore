"""Offline RPC and real-terminal checks for the four-command TUI."""

import argparse
import codecs
import fcntl
import json
import os
import pty
import re
import select
import shlex
import struct
import subprocess
import tempfile
import termios
import time
import unicodedata
import unittest
from pathlib import Path

import acceptance

JOURNAL_GLOB = "sessions/*.jsonl"


class Screen:
    """Reconstruct the cursor-addressed output used by the Crossterm backend."""

    def __init__(self):
        self.decoder = codecs.getincrementaldecoder("utf-8")()
        self.pending = ""
        self.cells = {}
        self.row = self.column = 0

    def _erase_line(self, first):
        self.cells = {
            key: value
            for key, value in self.cells.items()
            if key[0] != self.row
            or (first == 0 and key[1] < self.column)
            or (first == 1 and key[1] > self.column)
        }

    def _move(self, command, amount):
        if command == "B":
            self.row = max(0, self.row + amount)
        elif command == "A":
            self.row = max(0, self.row - amount)
        elif command == "C":
            self.column = max(0, self.column + amount)
        else:
            self.column = max(0, self.column - amount)

    def _apply_csi(self, command, values):
        first = values[0]
        if command in ("H", "f"):
            self.row = max(first, 1) - 1
            self.column = max(values[1] if len(values) > 1 else 1, 1) - 1
        elif command == "G":
            self.column = max(first, 1) - 1
        elif command in "ABCD":
            self._move(command, max(first, 1))
        elif command == "J" and first in (2, 3):
            self.cells.clear()
        elif command == "K":
            self._erase_line(first)

    def feed(self, chunk):
        self.pending += self.decoder.decode(chunk)
        index = 0
        while index < len(self.pending):
            next_index = self._step(index)
            if next_index is None:
                break
            index = next_index
        self.pending = self.pending[index:]

    def _step(self, index):
        character = self.pending[index]
        if character == "\x1b":
            return self._escape(index)
        self._place(character)
        return index + 1

    def _escape(self, index):
        if index + 1 == len(self.pending):
            return None
        if self.pending[index + 1] == "(":
            return None if index + 2 >= len(self.pending) else index + 3
        if self.pending[index + 1] != "[":
            return index + 2
        match = re.match(r"\x1b\[([0-?]*)([ -/]*)([@-~])", self.pending[index:])
        if not match:
            return None
        parameters, _, command = match.groups()
        if not parameters.startswith(("?", ">", "<", "=")):
            self._apply_csi(command, [int(p or 0) for p in parameters.split(";")])
        return index + len(match.group())

    def _place(self, character):
        if character == "\r":
            self.column = 0
            return
        if character == "\n":
            self.row += 1
            return
        if character == "\x08":
            self.column = max(self.column - 1, 0)
            return
        if not character.isprintable():
            return
        self.cells[self.row, self.column] = character
        width = unicodedata.east_asian_width(character)
        self.column += 2 if width in ("W", "F") else 1

    def text(self):
        return "\n".join(
            "".join(self.cells.get((row, column), " ") for column in range(160))
            for row in range(60)
        )


class Commands(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.project = acceptance.Project(Path(self.temporary.name))

    def test_rpc_model_session_and_login_commands(self):
        rpc = acceptance.Rpc(self.project)
        try:
            original = rpc.initial["result"]["state"]["session"]
            rpc.send("list_sessions")
            # A session without a prompt is not listed.
            self.assertEqual(rpc.reply()["result"]["sessions"], [])
            rpc.send("list_models")
            self.assertEqual(rpc.reply()["result"]["models"][0]["provider"], "scripted")
            rpc.send("select_model", {"provider": "scripted", "model": "scripted"})
            self.assertEqual(rpc.reply()["result"]["session"], original)
            rpc.send("login", {"provider": "codex"})
            self.assertEqual(rpc.reply()["result"]["method"], "oauth")
            rpc.send("login_complete", {"input": "fake-code#wrong-state"})
            self.assertIn("error", rpc.reply())
            rpc.send("login", {"provider": "openai"})
            self.assertEqual(rpc.reply()["result"]["method"], "api_key")
            rpc.send("login_cancel")
            rpc.reply()
            rpc.send("login_complete", {"input": "unused-fake-key"})
            self.assertIn("error", rpc.reply())
            rpc.send("state")
            self.assertEqual(rpc.reply()["result"]["session"], original)
            rpc.send("new_session")
            self.assertNotEqual(rpc.reply()["result"]["session"], original)
            rpc.send("resume", {"session": original})
            self.assertEqual(rpc.reply()["result"]["session"], original)
        finally:
            rpc.close()

    def test_keyboard_pickers_hidden_login_new_and_resume(self):
        master, slave = pty.openpty()
        before = termios.tcgetattr(slave)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
        env = os.environ.copy()
        env["TERM"] = "xterm-256color"
        clipboard = self.project.root / "clipboard-url"
        commands = self.project.root / "clipboard-bin"
        commands.mkdir(mode=0o700)
        copier = commands / "wl-copy"
        copier.write_text(
            "#!/bin/sh\nexec /bin/cat > " + shlex.quote(str(clipboard)) + "\n"
        )
        copier.chmod(0o700)
        env["PATH"] = str(commands) + os.pathsep + env.get("PATH", "")
        child = subprocess.Popen(
            [
                str(acceptance.TUI),
                "--server",
                str(acceptance.SERVER),
                *self.project.args(scripted=False),
            ],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
            start_new_session=True,
        )
        capture = bytearray()
        screen = Screen()

        def wait_for(marker):
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                if marker.decode() in screen.text():
                    return
                ready, _, _ = select.select([master], [], [], 0.1)
                if ready:
                    chunk = acceptance.read_terminal(master)
                    capture.extend(chunk)
                    screen.feed(chunk)
                if child.poll() is not None:
                    break
            self.fail(f"terminal did not show {marker!r}: {screen.text().strip()!r}")

        try:
            wait_for(b"approval")
            time.sleep(1.0)
            original = next((self.project.root / "state").glob(JOURNAL_GLOB))
            # A session needs a prompt before /resume lists it.
            os.write(master, b"first prompt\r")
            wait_for(b"ERROR")
            os.write(master, b"/login\r")
            wait_for(b"API Keys")
            os.write(master, b"\x1b[B\r")
            wait_for(b"OpenAI")
            os.write(master, b"/openai")
            wait_for(b"Search: openai")
            os.write(master, b"\r")
            wait_for(b"Input hidden")
            secret = b"test-tui-private-key-not-a-real-credential"
            os.write(master, secret + b"\r")
            wait_for(b"API key saved")
            stored = (self.project.root / "state/auth/auth.json").read_text()
            self.assertIn(secret.decode(), stored)
            os.write(master, b"\x1b")  # Return from settings to chat.
            time.sleep(0.1)
            os.write(master, b"/model\r")
            wait_for(b"Select model")
            catalog = json.loads(
                (acceptance.ROOT / "internal/models/data/catalog.json").read_text()
            )
            # The list holds the models of the providers with credentials.
            total = sum(model["provider"] == "open_ai" for model in catalog["models"])
            wait_for(f"1/{total}".encode())
            os.write(master, b"/gpt-6.2-sol")
            wait_for(b"Search: gpt-6.2-sol")
            self.assertIn("gpt-6.2-sol", screen.text())
            os.write(master, b"\x1b")  # Clear search without closing the model picker.
            wait_for(f"{total} models".encode())
            os.write(master, b"+")
            wait_for(b"select Provider")
            os.write(master, b"\x1b[B\r")  # Claude subscription.
            wait_for(b"enter Model ID below")
            os.write(master, b"fixture-custom-model\r")
            wait_for(b"Select model")
            saved_models = json.loads(
                (self.project.work / ".spore/models.json").read_text()
            )
            self.assertEqual(
                saved_models["models"],
                [{"provider": "claude", "model": "fixture-custom-model"}],
            )
            # The new pair is hidden without a Claude account, so the earlier
            # highlight stays. Enter selects it and sends no request.
            os.write(master, b"\r")
            wait_for(b"Primary model:")
            records = [
                json.loads(line)["entry"] for line in original.read_text().splitlines()
            ]
            self.assertTrue(
                any(
                    r.get("type") == "model" and r["model"] == "gpt-6.2-sol"
                    for r in records
                )
            )
            os.write(master, b"\x1b")  # Current-model action returns to settings.
            time.sleep(0.1)
            os.write(master, b"/new\r")
            wait_for(b"What would you like to work on?")
            self.assertEqual(
                len(list((self.project.root / "state").glob(JOURNAL_GLOB))), 2
            )
            time.sleep(0.5)
            os.write(master, b"/resume\r")
            wait_for(b"Resume session")
            os.write(master, b"\r")  # Defaults to the previous, non-current session.
            wait_for(b"| first prompt")
            os.write(master, b"/model codex gpt-6.1-sol\r")
            wait_for(b"Primary model: codex/gpt-6.1-sol")
            records = [
                json.loads(line)["entry"] for line in original.read_text().splitlines()
            ]
            self.assertEqual(records[-1]["provider"], "codex")
            os.write(master, b"\x1b")
            time.sleep(0.1)
            os.write(master, b"/login codex\r")
            wait_for(b"Input is hidden")
            os.write(
                master, b"\x18"
            )  # Ctrl+X. The fixture never changes the real clipboard.
            wait_for(b"Authorization URL copied.")
            self.assertTrue(
                clipboard.read_text().startswith(
                    "https://auth.openai.com/oauth/authorize?"
                )
            )
            self.assertNotIn(secret.decode(), clipboard.read_text())
            os.write(master, b"\x1b")
            wait_for(b"approval")
            os.write(master, b"\x04")
            self.assertEqual(child.wait(timeout=12), 0)
            self.assertEqual(termios.tcgetattr(slave), before)
            self.assertNotIn(secret, capture)
            for journal in (self.project.root / "state").glob(JOURNAL_GLOB):
                self.assertNotIn(secret.decode(), journal.read_text())
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            os.close(master)
            os.close(slave)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--backend", choices=["none", "bubblewrap"], default="none")
    options, remaining = parser.parse_known_args()
    acceptance.BACKEND = options.backend
    unittest.main(argv=[__file__, *remaining], verbosity=2)
