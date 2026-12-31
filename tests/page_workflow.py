"""Offline durable page, favorite, archive, and timing contracts."""

import argparse
import fcntl
import os
import pty
import select
import struct
import subprocess
import tempfile
import termios
import time
import unittest
from pathlib import Path

import acceptance
from settings_workflow import screen_text


def turn(rpc, prompt):
    rpc.send("prompt", {"text": prompt})
    events = []
    while True:
        message = rpc.receive()
        if message.get("method") == "event":
            events.append(message["params"])
            if events[-1]["event"] == "turn_finished":
                return events


class PageWorkflow(unittest.TestCase):
    def test_keyboard_header_and_terminal_restoration_at_four_sizes(self):
        for width, height, term, colorterm in [
            (120, 35, "xterm-256color", "truecolor"),
            (80, 24, "xterm-256color", ""),
            (60, 20, "xterm", ""),
            (45, 16, "dumb", ""),
        ]:
            with (
                self.subTest(width=width),
                tempfile.TemporaryDirectory(prefix="spore-page-pty-") as directory,
            ):
                project = acceptance.Project(Path(directory))
                project.write_script(
                    [{"reply": acceptance.reply("page reply complete")}]
                )
                master, slave = pty.openpty()
                original = termios.tcgetattr(slave)
                fcntl.ioctl(
                    slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0)
                )
                environment = os.environ.copy()
                environment.update(TERM=term, COLORTERM=colorterm)
                child = subprocess.Popen(
                    [str(acceptance.TUI), *project.args()],
                    stdin=slave,
                    stdout=slave,
                    stderr=slave,
                    env=environment,
                    start_new_session=True,
                )
                data = bytearray()

                def wait_for(
                    text, data=data, master=master, width=width, height=height
                ):
                    deadline = time.monotonic() + 10
                    while time.monotonic() < deadline:
                        if text in screen_text(data):
                            return
                        ready, _, _ = select.select([master], [], [], 0.05)
                        if ready:
                            data.extend(acceptance.read_terminal(master))
                    self.fail(
                        f"{width}x{height} terminal did not show {text!r}\n{screen_text(data)}"
                    )

                try:
                    wait_for("Page 0/0")
                    time.sleep(1.0)
                    os.write(master, b"inspect page\r")
                    # The shortest screen scrolls the reply out of view.
                    if height > 16:
                        wait_for("page reply complete")
                    wait_for("[request-timer]")
                    wait_for("Page 1/1")
                    os.write(master, b"\x13")
                    wait_for("Page 1/1 - FAVORITE")
                    os.write(master, b"\x1b[1;7C")
                    wait_for("No other favorite")
                    self.assertEqual(
                        len(
                            [
                                r
                                for r in project.records()[1]
                                if r.get("type") == "message"
                                and r.get("message", {}).get("role") == "user"
                            ]
                        ),
                        1,
                    )
                    os.write(master, b"\x04")
                    child.wait(timeout=5)
                    self.assertEqual(child.returncode, 0)
                    self.assertEqual(termios.tcgetattr(slave), original)
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait(timeout=5)
                    os.close(master)
                    os.close(slave)

    def test_archive_favorite_timing_and_resume_share_durable_identities(self):
        with tempfile.TemporaryDirectory(prefix="spore-pages-") as directory:
            project = acceptance.Project(Path(directory))
            project.write_script(
                [
                    {"reply": acceptance.reply("OLD_ASSISTANT_CONTENT")},
                    {"reply": acceptance.reply("MIDDLE_ASSISTANT_CONTENT")},
                    {
                        "reply": acceptance.reply(
                            "Required constraint: preserve safe paths. Prior tasks completed."
                        )
                    },
                    {"reply": acceptance.reply("CURRENT_ASSISTANT_CONTENT")},
                ]
            )
            rpc = acceptance.Rpc(project)
            try:
                first = turn(
                    rpc, "OLD_USER_CONTENT. Required constraint: preserve safe paths."
                )
                turn(rpc, "middle prompt")
                session, _ = project.records()
                rpc.send("read_interaction", {"index": 0, "direction": 0, "offset": 0})
                response = rpc.reply()
                self.assertIn("result", response)
                old = response["result"]
                self.assertFalse(old["archived"])
                self.assertEqual(old["elapsed_ms"], first[-1]["data"]["elapsed_ms"])
                rpc.send(
                    "set_favorite",
                    {
                        "session": session,
                        "prompt_id": old["prompt_id"],
                        "favorite": True,
                    },
                )
                self.assertTrue(rpc.reply()["result"]["page"]["favorite"])
                rpc.send("compact")
                events = []
                while (message := rpc.receive()).get("method") == "event":
                    events.append(message["params"])
                self.assertTrue(message["result"]["compacted"], message)
                events += turn(rpc, "current prompt")
                self.assertEqual(events[-1]["data"]["status"], "completed")
                self.assertEqual(
                    sum(e["event"] == "context_archived" for e in events), 1
                )
                rpc.send("read_interaction", {"index": 0, "direction": 0, "offset": 0})
                archived = rpc.reply()["result"]
                self.assertTrue(archived["archived"])
                self.assertTrue(archived["favorite"])
                self.assertEqual(archived["total"], 3)
                self.assertEqual(archived["elapsed_ms"], old["elapsed_ms"])
                for content in ["OLD_USER_CONTENT", "OLD_ASSISTANT_CONTENT"]:
                    self.assertIn(content, archived["text"])
                self.assertEqual(archived["text"].count("[request-timer]"), 1)
                rpc.send("state")
                active = rpc.reply()["result"]
                self.assertEqual(active["page_count"], 3)
                # Compaction keeps the user instructions and drops the old replies.
                self.assertIn("OLD_USER_CONTENT", str(active["messages"]))
                self.assertNotIn("OLD_ASSISTANT_CONTENT", str(active["messages"]))
                self.assertIn("preserve safe paths", str(active["messages"]))
                for direction in [-1, 1]:
                    rpc.send(
                        "read_favorite",
                        {
                            "session": session,
                            "prompt_id": active["page"]["prompt_id"],
                            "direction": direction,
                        },
                    )
                    self.assertEqual(
                        rpc.reply()["result"]["prompt_id"], old["prompt_id"]
                    )
                _, before = project.records()
            finally:
                rpc.close()
            rpc = acceptance.Rpc(project, session)
            try:
                rpc.send("read_interaction", {"index": 0, "direction": 0, "offset": 0})
                self.assertEqual(rpc.reply()["result"], archived)
                rpc.send("state")
                self.assertEqual(rpc.reply()["result"]["messages"], active["messages"])
                self.assertEqual(project.records()[1], before)
            finally:
                rpc.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--backend", choices=["none", "bubblewrap"], default="none")
    args, remaining = parser.parse_known_args()
    acceptance.BACKEND = args.backend
    unittest.main(argv=[__file__, *remaining], verbosity=2)
