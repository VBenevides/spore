"""VERSION is the only version source of the Go build."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class VersionSourceTests(unittest.TestCase):
    def test_a_changed_version_file_changes_both_binaries(self):
        with tempfile.TemporaryDirectory() as temporary:
            copy = Path(temporary)
            for name in ("go.mod", "go.sum", "version.go", "Makefile"):
                shutil.copy2(ROOT / name, copy / name)
            for name in ("cmd", "internal", "docs", "skills", "extensions"):
                shutil.copytree(ROOT / name, copy / name)
            (copy / "VERSION").write_text("9.8.7-test\n")
            built = subprocess.run(
                ["make", "build"],
                cwd=copy,
                env=dict(os.environ, GOFLAGS="-buildvcs=false"),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(built.returncode, 0, built.stderr)
            for name, label in (
                ("spore-tui", "spore"),
                ("spore-server", "spore-server"),
            ):
                output = subprocess.run(
                    [str(copy / "build/go" / name), "--version"],
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout
                self.assertEqual(output.strip(), f"{label} 9.8.7-test")


if __name__ == "__main__":
    unittest.main()
