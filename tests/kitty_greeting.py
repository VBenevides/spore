"""Check native image protocol lifecycle in a PTY, without claiming visual support."""

import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time
import unittest
from pathlib import Path

import acceptance

DELETE_PLACEMENT = b"a=d,d=i"


class KittyGreeting(unittest.TestCase):
    def start_case(self, term, disabled, directory, height=30):
        project = acceptance.Project(Path(directory))
        project.write_script([])
        master, slave = pty.openpty()
        original = termios.tcgetattr(slave)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, 100, 0, 0))
        env = self.case_environment(term, disabled)
        child = subprocess.Popen(
            [str(acceptance.TUI), *project.args()],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
            start_new_session=True,
        )
        return master, slave, original, child

    def case_environment(self, term, disabled):
        env = os.environ.copy()
        for key in [
            "TMUX",
            "STY",
            "NO_COLOR",
            "SPORE_ASCII",
            "SPORE_NO_IMAGES",
            "TERM_PROGRAM",
        ]:
            env.pop(key, None)
        env.update(TERM=term, COLORTERM="truecolor")
        if disabled:
            env["SPORE_NO_IMAGES"] = "1"
        return env

    def wait_for(self, data, master, token, start=0):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if token in data[start:]:
                return
            if select.select([master], [], [], 0.05)[0]:
                chunk = os.read(master, 65536)
                data.extend(chunk)
                if b"\x1b[6n" in chunk:
                    os.write(master, b"\x1b[1;1R")
        self.fail(f"PTY did not emit expected lifecycle token {token!r}")

    def test_native_and_fallback_lifecycle(self):
        for term, disabled, native in [
            ("xterm-kitty", False, True),
            ("xterm-ghostty", False, True),
            ("xterm-256color", False, False),
            ("xterm-kitty", True, False),
        ]:
            with (
                self.subTest(term=term, disabled=disabled),
                tempfile.TemporaryDirectory(prefix="spore-kitty-") as directory,
            ):
                master, slave, original, child = self.start_case(
                    term, disabled, directory
                )
                data = bytearray()

                def wait_for(token, start=0, data=data, master=master):
                    deadline = time.monotonic() + 10
                    while time.monotonic() < deadline:
                        if token in data[start:]:
                            return
                        if select.select([master], [], [], 0.05)[0]:
                            data.extend(os.read(master, 65536))
                    self.fail(f"PTY did not emit expected lifecycle token {token!r}")

                try:
                    self.check_initial(native, data, master)
                    self.check_settings_page(native, data, master)
                    self.check_resize(native, data, master, slave, child)
                    self.check_shutdown(native, data, master, child, slave, original)
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait(timeout=5)
                    os.close(master)
                    os.close(slave)

    def test_same_size_resize_keeps_settings_logo_placement(self):
        for term in ["xterm-kitty", "xterm-ghostty"]:
            with (
                self.subTest(term=term),
                tempfile.TemporaryDirectory(prefix="spore-kitty-resize-") as directory,
            ):
                master, slave, original, child = self.start_case(
                    term, False, directory, height=50
                )
                data = bytearray()
                try:
                    self.wait_for(data, master, b"c=16,r=8,C=1,q=2")
                    self.wait_for(data, master, b"UNSANDBOXED")
                    self.collect_for(data, master, 0.5)
                    start = len(data)
                    os.write(master, b"/settings\r")
                    self.wait_for(data, master, b"Settings", start)
                    # Drain the completed frame before testing another redraw.
                    self.collect_for(data, master, 0.2)
                    start = len(data)
                    os.kill(child.pid, signal.SIGWINCH)
                    os.write(master, b"\x1b[B")
                    self.collect_for(data, master, 0.5)
                    for command in [b"a=d", b"a=t", b"a=p"]:
                        self.assertFalse(
                            command in data[start:],
                            f"same-size resize unexpectedly emitted {command!r}",
                        )
                    os.write(master, b"\x1b")
                    self.collect_for(data, master, 0.2)
                    start = len(data)
                    fcntl.ioctl(
                        slave, termios.TIOCSWINSZ, struct.pack("HHHH", 55, 110, 0, 0)
                    )
                    os.kill(child.pid, signal.SIGWINCH)
                    self.wait_for(data, master, b"a=d,d=I", start)
                    self.wait_for(data, master, b"a=t,f=32", start)
                    self.wait_for(data, master, b"a=p", start)
                    self.check_shutdown(
                        True, data, master, child, slave, original, uploads=2
                    )
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait(timeout=5)
                    os.close(master)
                    os.close(slave)

    def collect_for(self, data, master, seconds):
        deadline = time.monotonic() + seconds
        while (remaining := deadline - time.monotonic()) > 0:
            if select.select([master], [], [], remaining)[0]:
                data.extend(os.read(master, 65536))

    def check_initial(self, native, data, master):
        self.wait_for(data, master, b"Ready")
        if not native:
            self.assertNotIn(b"\x1b_G", data)
            return
        self.wait_for(data, master, b"c=16,r=8,C=1,q=2")
        self.assertEqual(data.count(b"a=t,f=32,s=144,v=140"), 1)

    def check_settings_page(self, native, data, master):
        start = len(data)
        os.write(master, b"/settings\r")
        self.wait_for(data, master, b"Settings", start)
        if not native:
            return
        self.wait_for(data, master, DELETE_PLACEMENT, start)
        deleted = data.rfind(DELETE_PLACEMENT)
        self.assertNotIn(b"a=p", data[deleted:])

    def check_resize(self, native, data, master, slave, child):
        start = len(data)
        os.write(master, b"\x1b")
        if not native:
            time.sleep(0.15)
            return
        self.wait_for(data, master, b"a=p", start)
        start = len(data)
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 120, 0, 0))
        os.kill(child.pid, signal.SIGWINCH)
        self.wait_for(data, master, DELETE_PLACEMENT, start)
        self.wait_for(data, master, b"a=p", start)

    def check_shutdown(self, native, data, master, child, slave, original, uploads=1):
        os.write(master, b"\x04")
        self.wait_for(data, master, b"\x1b[?1049l")
        child.wait(timeout=5)
        self.assertEqual(child.returncode, 0)
        self.assertEqual(termios.tcgetattr(slave), original)
        if not native:
            self.assertNotIn(b"\x1b_G", data)
            return
        self.assertEqual(data.count(b"a=t,f=32,s=144,v=140"), uploads)
        self.assertLess(data.rfind(b"a=d,d=I"), data.rfind(b"\x1b[?1049l"))
        self.assertIn(b"a=d,d=I", data)


if __name__ == "__main__":
    unittest.main(verbosity=2)
