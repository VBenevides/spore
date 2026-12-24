"""Offline checks for optional Ouro skill installation through Make."""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path


class MakeInstallOuroTests(unittest.TestCase):
    def run_install(self, setting=None, available=True, fail=False):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        repo = Path(__file__).resolve().parents[1]
        (root / "Makefile").write_bytes((repo / "Makefile").read_bytes())
        binaries = root / "binaries"
        binaries.mkdir()
        for name in ("spore-tui", "spore-server"):
            (binaries / name).write_text("placeholder")
        tools = root / "tools"
        tools.mkdir()
        if available:
            ouro = tools / "ouro"
            ouro.write_text(
                '#!/bin/sh\n[ "$1" = skill ] || exit 3\n'
                + ("exit 2\n" if fail else "printf 'fresh skill\\n'\n")
            )
            ouro.chmod(0o700)
        destination = root / "home/skills/ouro-quality/SKILL.md"
        destination.parent.mkdir(parents=True)
        destination.write_text("existing skill\n")
        args = [
            "make",
            "install",
            "-o",
            "build",
            f"SPORE_HOME={root / 'home'}",
            f"LOCAL_BIN={root / 'local'}",
            f"TARGET_DIR={binaries}",
        ]
        if setting is not None:
            args.append(f"include-ouro={setting}")
        env = dict(os.environ, PATH=f"{tools}:/usr/bin:/bin")
        result = subprocess.run(
            args, cwd=root, env=env, capture_output=True, text=True, check=False
        )
        return result, destination.read_text()

    def test_default_updates_existing_skill(self):
        result, skill = self.run_install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(skill, "fresh skill\n")

    def test_disabled_preserves_existing_skill(self):
        result, skill = self.run_install("0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(skill, "existing skill\n")

    def test_missing_ouro_does_not_fail_install(self):
        result, skill = self.run_install(available=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("skipped ouro-quality", result.stdout)
        self.assertEqual(skill, "existing skill\n")

    def test_failed_generation_preserves_existing_skill(self):
        result, skill = self.run_install(fail=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(skill, "existing skill\n")

    def test_invalid_setting_fails(self):
        result, skill = self.run_install("2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("include-ouro must be 0 or 1", result.stderr)
        self.assertEqual(skill, "existing skill\n")
