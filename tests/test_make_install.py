"""Offline source-install checks for embedded skills and local overrides."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class MakeInstallTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        (self.root / "Makefile").write_bytes((ROOT / "Makefile").read_bytes())
        binaries = self.root / "binaries"
        binaries.mkdir()
        for name in ("spore-tui", "spore-server"):
            (binaries / name).write_text("placeholder")
        bundled = self.root / "skills/example"
        (bundled / "references").mkdir(parents=True)
        (bundled / "SKILL.md").write_text("bundled skill\n")
        (bundled / "references/guide.md").write_text("bundled reference\n")
        self.home = self.root / "state"

    def install(self):
        return subprocess.run(
            [
                "make",
                "install",
                "-o",
                "build",
                "include-ouro=0",
                f"SPORE_HOME={self.home}",
                f"LOCAL_BIN={self.root / 'local'}",
                f"TARGET_DIR={self.root / 'binaries'}",
            ],
            cwd=self.root,
            env=dict(os.environ),
            capture_output=True,
            text=True,
            check=False,
        )

    def test_source_install_does_not_copy_built_in_skills_or_references(self):
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.home / "bin/spore-tui").is_file())
        self.assertTrue((self.home / "bin/spore-server").is_file())
        self.assertTrue((self.root / "local/spore").is_symlink())
        self.assertEqual(list((self.home / "skills").iterdir()), [])
        self.assertEqual((self.home / "skills").stat().st_mode & 0o777, 0o700)

    def test_source_install_preserves_existing_skill_files_and_permissions(self):
        for name in ("example", "custom"):
            skill = self.home / "skills" / name / "SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text(f"local {name}\n")
            skill.chmod(0o640)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in ("example", "custom"):
            skill = self.home / "skills" / name / "SKILL.md"
            self.assertEqual(skill.read_text(), f"local {name}\n")
            self.assertEqual(skill.stat().st_mode & 0o777, 0o640)
        self.assertFalse((self.home / "skills/example/references").exists())
