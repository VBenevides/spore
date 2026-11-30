"""Offline settings and interaction display acceptance. No real credentials."""

import argparse
import fcntl
import json
import os
import pty
import re
import select
import struct
import subprocess
import tempfile
import termios
import time
import unittest
from pathlib import Path

import acceptance

SETTINGS_STATE = "state/settings.json"
SETTINGS_COMMAND = b"/settings\r"
COLORS_KEY = "interface.colors"


def _cursor_after_move(code, numbers, row, col):
    """Return the cursor position after one cursor-movement sequence."""
    amount = numbers[0] or 1
    if code in "Hf":
        return amount - 1, (numbers[1] or 1) - 1 if len(numbers) > 1 else 0
    if code == "G":
        return row, amount - 1
    if code == "d":
        return amount - 1, col
    if code == "B":
        return row + amount, col
    if code == "A":
        return row - amount, col
    if code == "C":
        return row, col + amount
    if code == "D":
        return row, col - amount
    return row, col


def _erase_row(line, mode, col):
    start = 0 if mode in (1, 2) else max(col, 0)
    end = min(col + 1, 120) if mode == 1 else 120
    line[start:end] = [" "] * (end - start)
    return line


def _apply_csi(token, screen, row, col):
    code = token[-1]
    params = token[2:-1]
    if params.startswith("?") or code == "m":
        return screen, row, col
    numbers = [int(v) if v.isdigit() else 0 for v in params.split(";")]
    row, col = _cursor_after_move(code, numbers, row, col)
    if code == "J" and numbers[0] in (2, 3):
        return [[" "] * 120 for _ in range(40)], row, col
    if code == "K" and 0 <= row < 40:
        screen[row] = _erase_row(screen[row], numbers[0], col)
    return screen, row, col


def _place_char(token, screen, row, col):
    if token == "\r":
        return screen, row, 0
    if token == "\n":
        return screen, row + 1, col
    if not token.isprintable():
        return screen, row, col
    if 0 <= row < 40 and 0 <= col < 120:
        screen[row][col] = token
    return screen, row, col + 1


def screen_text(data):
    """Replay the cursor/erase subset emitted by Ratatui for this fixed fixture."""
    screen = [[" "] * 120 for _ in range(40)]
    row, col = 0, 0
    tokens = re.findall(
        r"\x1b\[[0-?]*[ -/]*[@-~]|[^\x1b]", data.decode(errors="replace")
    )
    for token in tokens:
        if token.startswith("\x1b["):
            screen, row, col = _apply_csi(token, screen, row, col)
            continue
        screen, row, col = _place_char(token, screen, row, col)
    return "\n".join("".join(line) for line in screen)


class SettingsWorkflow(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="spore-settings-")
        self.addCleanup(self.directory.cleanup)
        self.project = acceptance.Project(Path(self.directory.name))

    def test_headless_settings_pages_and_restart(self):
        rpc = acceptance.Rpc(self.project)
        try:
            rpc.send("state")
            self.assertEqual(rpc.receive()["result"]["page_count"], 0)
            rpc.send("get_settings")
            snapshot = rpc.receive()["result"]
            self.assertEqual(len({e["group"] for e in snapshot["entries"]}), 5)
            self.assertTrue(all("source" in e for e in snapshot["entries"]))
            rpc.send(
                "apply_settings",
                {"revision": 0, "changes": {COLORS_KEY: False}},
            )
            self.assertEqual(rpc.receive()["result"]["revision"], 1)
            rpc.send("apply_settings", {"revision": 0, "changes": {"model": "stale"}})
            self.assertIn("error", rpc.receive())
            events = rpc.turn("Fix the calculator and run its tests.")
            self.assertEqual(events[-1]["data"]["status"], "completed")
            rpc.send("read_interaction", {"index": None, "direction": 0, "offset": 0})
            page = rpc.receive()["result"]
            self.assertEqual(page["index"], 0)
            self.assertEqual(page["total"], 1)
            self.assertFalse(page["archived"])
            saved = next(
                e["data"]["page"] for e in events if e["event"] == "page_state"
            )
            self.assertEqual(page["prompt_id"], saved["prompt_id"])
            self.assertEqual(page["elapsed_ms"], events[-1]["data"]["elapsed_ms"])
            self.assertEqual(page["text"].count("[request-timer]"), 1)
            self.assertIn(acceptance.ANSWER, page["text"])
            self.assertTrue(any(b["kind"] == "tool" for b in page["blocks"]))
            session, before = self.project.records()
            update = {
                "session": session,
                "prompt_id": page["prompt_id"],
                "favorite": True,
            }
            rpc.send("set_favorite", update)
            self.assertTrue(rpc.receive()["result"]["page"]["favorite"])
            before = self.project.records()[1]
            rpc.send("set_favorite", update)
            self.assertTrue(rpc.receive()["result"]["page"]["favorite"])
            self.assertEqual(self.project.records()[1], before)
            for direction in (-1, 1):
                rpc.send(
                    "read_favorite",
                    {
                        "session": session,
                        "prompt_id": page["prompt_id"],
                        "direction": direction,
                    },
                )
                favorite = rpc.receive()["result"]
                self.assertEqual(favorite["prompt_id"], page["prompt_id"])
                self.assertTrue(favorite["favorite"])
                self.assertEqual(self.project.records()[1], before)
            rpc.send("set_favorite", {**update, "session": "stale-session"})
            self.assertIn("stale", rpc.receive()["error"]["message"])
            rpc.send("set_favorite", {**update, "archived": True})
            self.assertIn("error", rpc.receive())
        finally:
            rpc.close()
        rpc = acceptance.Rpc(self.project, resume=session)
        try:
            rpc.send("get_settings")
            entries = rpc.receive()["result"]["entries"]
            self.assertFalse(
                next(e for e in entries if e["key"] == COLORS_KEY)["value"]
            )
            rpc.send("read_interaction", {"index": 0, "direction": 0, "offset": 0})
            resumed = rpc.receive()["result"]
            self.assertIn(acceptance.ANSWER, resumed["text"])
            self.assertEqual(resumed["prompt_id"], page["prompt_id"])
            self.assertEqual(resumed["total"], 1)
            self.assertTrue(resumed["favorite"])
            self.assertEqual(resumed["elapsed_ms"], page["elapsed_ms"])
            self.assertEqual(resumed["text"].count("[request-timer]"), 1)
            self.assertEqual(self.project.records()[1], before)
        finally:
            rpc.close()

    def test_active_reads_and_denied_updates_preserve_execution(self):
        self.project.write_script(
            [{"reply": acceptance.reply("late"), "delay_ms": 60000}]
        )
        rpc = acceptance.Rpc(self.project)
        try:
            rpc.send("prompt", {"text": "Wait without changing anything"})
            while True:
                value = rpc.receive().get("params", {})
                if value.get("event") == "page_state":
                    prompt_id = value["data"]["page"]["prompt_id"]
                    break
            rpc.send("get_settings")
            snapshot = rpc.receive()["result"]
            self.assertEqual(snapshot["revision"], 0)
            rpc.send(
                "apply_settings",
                {"revision": 0, "changes": {"backend": "none", "mode": "act"}},
            )
            response = rpc.receive()
            self.assertIn("active operation", response["error"]["message"])
            self.assertFalse((self.project.root / SETTINGS_STATE).exists())
            rpc.send(
                "set_favorite",
                {
                    "session": self.project.records()[0],
                    "prompt_id": prompt_id,
                    "favorite": True,
                },
            )
            rpc.send("cancel")
            while True:
                value = rpc.receive().get("params", {})
                if value.get("event") == "turn_finished":
                    self.assertEqual(value["data"]["status"], "cancelled")
                    break
            self.assertTrue(rpc.receive()["result"]["page"]["favorite"])
        finally:
            rpc.close()

    def test_terminal_overlay_apply_cancel_pages_and_sections(self):
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 36, 120, 0, 0))
        environment = os.environ.copy()
        environment.update(TERM="xterm-256color")
        child = subprocess.Popen(
            [str(acceptance.TUI), *self.project.args()],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=environment,
            start_new_session=True,
        )
        os.close(slave)
        data = bytearray()

        def wait_for(text):
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline:
                if text.encode() in data or text in screen_text(data):
                    return
                ready, _, _ = select.select([master], [], [], 0.1)
                if ready:
                    data.extend(os.read(master, 65536))
            capture = acceptance.ROOT / ".agent-work/settings-terminal-failure.log"
            capture.write_bytes(data)
            self.fail(f"terminal did not show {text!r}; capture: {capture}")

        try:
            wait_for("Ready")
            os.write(master, b"Fix calculator and run tests\r")
            wait_for(acceptance.ANSWER)
            wait_for("TOOL")
            self.assertIn(b"\x1b[", data)
            data.clear()
            os.write(master, SETTINGS_COMMAND)
            wait_for("Settings")
            wait_for("Loaded")
            # Focus categories, wrap to Appearance, and edit colors.
            os.write(master, b"\x1b[Z\x1b[A\t\r")
            time.sleep(0.2)
            os.write(master, b"\x1b")
            wait_for("Unsaved edits")
            os.write(master, b"d")
            time.sleep(0.15)
            self.assertFalse((self.project.root / SETTINGS_STATE).exists())
            data.clear()
            os.write(master, SETTINGS_COMMAND)
            wait_for("Loaded")
            os.write(master, b"\x1b[Z\x1b[A\t\ra")
            wait_for("Saved. Startup defaults")
            stored = json.loads((self.project.root / SETTINGS_STATE).read_text())
            self.assertFalse(stored["values"][COLORS_KEY])
            os.write(master, b"\x1b")
            time.sleep(0.1)
            # The panel login action uses the same picker as /login.
            data.clear()
            os.write(master, SETTINGS_COMMAND)
            wait_for("Loaded")
            os.write(master, b"l")
            wait_for("Log in")
            os.write(master, b"\x1b")
            time.sleep(0.1)
            os.write(master, b"\x1b")
            time.sleep(0.1)
            # Privilege defaults require review; cancelling keeps live policy unchanged.
            data.clear()
            os.write(master, SETTINGS_COMMAND)
            wait_for("Loaded")
            os.write(master, b"\x1b[Z\x1b[B\x1b[B\t")
            wait_for("Sandbox backend")
            os.write(master, b"\r")
            wait_for("Draft changed")
            os.write(master, b"a")
            wait_for("Review privilege defaults")
            wait_for("filesystem or network isolation")
            wait_for("grants no tool permission")
            os.write(master, b"\x1b")
            time.sleep(0.1)
            os.write(master, b"\x1b")
            wait_for("Unsaved edits")
            os.write(master, b"d")
            time.sleep(0.1)
            self.assertNotIn(
                "backend",
                json.loads((self.project.root / SETTINGS_STATE).read_text())["values"],
            )
            # Raw mode must disable Ctrl+S flow control. Favorites never submit input.
            self.assertFalse(termios.tcgetattr(master)[0] & termios.IXON)
            os.write(master, b"\x13")
            wait_for("Favorite saved.")
            os.write(master, b"\x13")
            wait_for("Favorite removed.")
            # Page navigation is display-only and does not change the journal.
            before = self.project.records()[1]
            os.write(master, b"\x1bh")
            time.sleep(0.2)
            self.assertEqual(self.project.records()[1], before)
            # Very small layouts must remain usable for safe closure.
            fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 8, 24, 0, 0))
            data.clear()
            os.write(master, SETTINGS_COMMAND)
            wait_for("small")
            os.write(master, b"\x1b")
            time.sleep(0.15)
            os.write(master, b"\x04")
            self.assertEqual(child.wait(timeout=8), 0)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            os.close(master)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--backend", choices=["none", "bubblewrap"], default="none")
    args, remaining = parser.parse_known_args()
    acceptance.BACKEND = args.backend
    unittest.main(argv=[__file__, *remaining], verbosity=2)
