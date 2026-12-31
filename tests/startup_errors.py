"""Startup diagnostics and explicit sandbox scan budgets. Requires Bubblewrap."""

import json
import os
import pty
import select
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

import acceptance


def _collect_output(
    master: int, process: subprocess.Popen, deadline: float
) -> bytearray:
    output = bytearray()
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            try:
                output.extend(acceptance.read_terminal(master))
            except OSError:
                break
        if process.poll() is not None:
            # Drain final errors written after alternate-screen restoration.
            while select.select([master], [], [], 0.1)[0]:
                try:
                    output.extend(os.read(master, 65536))
                except OSError:
                    break
            break
    return output


class StartupErrors(unittest.TestCase):
    def test_terminal_retains_startup_denial_after_restoring_screen(self):
        with tempfile.TemporaryDirectory(prefix="spore-startup-") as directory:
            project = acceptance.Project(Path(directory))
            master, slave = pty.openpty()
            environment = os.environ.copy()
            environment["TERM"] = "xterm-256color"
            process = subprocess.Popen(
                [str(acceptance.TUI), *project.args(), "--sandbox-scan-limit", "0"],
                stdin=slave,
                stdout=slave,
                stderr=slave,
                env=environment,
            )
            os.close(slave)
            try:
                output = _collect_output(master, process, time.monotonic() + 12)
                self.assertEqual(process.wait(timeout=3), 1)
                restored = output.rpartition(b"\x1b[?1049l")[2]
                self.assertIn(b"sandbox scan limit must be between", restored)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                os.close(master)

    def test_scan_over_the_limit_starts_read_only_with_the_reason(self):
        with tempfile.TemporaryDirectory(prefix="spore-startup-") as directory:
            project = acceptance.Project(Path(directory))
            server = subprocess.run(
                [
                    str(acceptance.SERVER),
                    *project.args(),
                    "--backend",
                    "bubblewrap",
                    "--sandbox-scan-limit",
                    "1",
                ],
                input='{"jsonrpc":"2.0","id":"1","method":"initialize",'
                '"params":{"version":1}}\n',
                capture_output=True,
                text=True,
                timeout=20,
                check=False,
            )
            self.assertEqual(server.returncode, 0, server.stderr)
            state = json.loads(server.stdout.splitlines()[0])["result"]["state"]
            self.assertEqual(state["mode"], "plan")
            self.assertIn("sandbox scan exceeded", state["read_only_reason"])
            self.assertIn("READ-ONLY HOST INSPECTION", server.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
