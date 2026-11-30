"""Startup diagnostics and explicit sandbox scan budgets. Requires Bubblewrap."""

import os
import pty
import select
import subprocess
import time
import unittest

import acceptance


def _collect_output(
    master: int, process: subprocess.Popen, deadline: float
) -> bytearray:
    output = bytearray()
    while time.monotonic() < deadline:
        if select.select([master], [], [], 0.1)[0]:
            try:
                output.extend(os.read(master, 65536))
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
        import tempfile
        from pathlib import Path

        with tempfile.TemporaryDirectory(prefix="spore-startup-") as directory:
            project = acceptance.Project(Path(directory))
            master, slave = pty.openpty()
            environment = os.environ.copy()
            environment["TERM"] = "xterm-256color"
            process = subprocess.Popen(
                [
                    str(acceptance.TUI),
                    *project.args(),
                    "--backend",
                    "bubblewrap",
                    "--sandbox-scan-limit",
                    "1",
                ],
                stdin=slave,
                stdout=slave,
                stderr=slave,
                env=environment,
            )
            os.close(slave)
            try:
                output = _collect_output(master, process, time.monotonic() + 12)
                self.assertEqual(process.wait(timeout=3), 1)
                self.assertIn(b"secret-path scan exceeds 1 entries", output)
                self.assertIn(b"--sandbox-scan-limit", output)
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                os.close(master)


if __name__ == "__main__":
    unittest.main(verbosity=2)
