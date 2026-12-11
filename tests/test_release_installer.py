"""Offline release packaging and installer regression checks."""

import hashlib
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class ReleaseInstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.repo = self.root / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        for name in (
            "generate_release.sh",
            "install_release.sh",
            "sync_version.sh",
        ):
            shutil.copy2(ROOT / "scripts" / name, self.repo / "scripts" / name)
        (self.repo / "VERSION").write_text("1.2.3\n")
        (self.repo / "Cargo.toml").write_text(
            '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.2.3"\n'
        )
        (self.repo / "CHANGELOG.md").write_text(
            "# Changelog\n\n"
            "## [1.2.3] - 2026-11-30\n\n### Features\n\n- Added the notes fixture.\n\n"
            "## [1.2.2] - 2026-11-01\n\n- Older change.\n"
        )
        (self.repo / ".gitignore").write_text("/target/\n")
        skill = self.repo / "skills" / "example"
        (skill / "references").mkdir(parents=True)
        (skill / "SKILL.md").write_text("Example skill\n")
        (skill / "references" / "guide.md").write_text("Reference\n")
        self.tools = self.root / "tools"
        self.tools.mkdir()
        # Mock compilation only. Packaging, Git, checksums, and installation are real.
        self.tool(
            "make",
            """#!/bin/sh
mkdir -p target/x86_64-unknown-linux-musl/release
for binary in spore-tui spore-server; do
 printf '#!/bin/sh\\nexit 0\\n' > "target/x86_64-unknown-linux-musl/release/$binary"
 chmod +x "target/x86_64-unknown-linux-musl/release/$binary"
done
""",
        )
        self.tool(
            "readelf",
            "#!/bin/sh\n[ \"$1\" != -h ] || echo 'Advanced Micro Devices X86-64'\nexit 0\n",
        )
        self.env = dict(
            os.environ,
            PATH=f"{self.tools}:{os.environ['PATH']}",
            HOME=str(self.root / "home"),
            SPORE_HOME=str(self.root / "home/.spore"),
            LOCAL_BIN=str(self.root / "home/.local/bin"),
        )
        self.git("init", "-q")
        self.git("config", "user.name", "Release Test")
        self.git("config", "user.email", "release@example.invalid")
        self.commit()

    def tool(self, name, content):
        path = self.tools / name
        path.write_text(content)
        path.chmod(0o755)

    def git(self, *args):
        return subprocess.run(
            ["git", *args],
            cwd=self.repo,
            env=self.env,
            check=True,
            capture_output=True,
            text=True,
        )

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "test fixture")

    def generate(self):
        return subprocess.run(
            ["bash", "scripts/generate_release.sh"],
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def extract(self):
        result = self.generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.download = self.root / "download"
        self.download.mkdir()
        self.archive = self.download / "spore-v1.2.3-linux-x86_64.tar.gz"
        shutil.copy2(self.repo / "target/releases" / self.archive.name, self.archive)
        self.checksum = self.archive.with_suffix(".gz.sha256")
        shutil.copy2(self.repo / "target/releases" / self.checksum.name, self.checksum)
        with tarfile.open(self.archive) as archive:
            archive.extractall(self.download, filter="data")
        self.package = self.download / "spore-v1.2.3-linux-x86_64"

    def install(self):
        return subprocess.run(
            ["bash", str(self.package / "install.sh")],
            cwd=self.root,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def test_release_tag_checksum_and_install(self):
        self.extract()
        self.assertEqual(self.git("tag", "--list").stdout.strip(), "v1.2.3")
        self.assertEqual(
            self.checksum.read_text().split()[0],
            hashlib.sha256(self.archive.read_bytes()).hexdigest(),
        )
        self.assertNotEqual(self.generate().returncode, 0)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("checksum verified", result.stdout)
        home = self.root / "home/.spore"
        self.assertTrue((self.root / "home/.local/bin/spore").is_symlink())
        self.assertEqual((home.stat().st_mode & 0o777), 0o700)
        self.assertEqual(list((home / "skills").iterdir()), [])
        custom = home / "skills/example/SKILL.md"
        custom.parent.mkdir()
        custom.write_text("custom")
        self.assertEqual(self.install().returncode, 0)
        self.assertEqual((home / "skills/example/SKILL.md").read_text(), "custom")

    def test_release_installer_ignores_loose_skill_files(self):
        self.extract()
        # Even an extracted directory containing old-style loose skills must not copy them.
        shutil.copytree(
            self.repo / "skills", self.package / "skills", dirs_exist_ok=True
        )
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(list((Path(self.env["SPORE_HOME"]) / "skills").iterdir()), [])

    def test_release_installer_preserves_local_skills_and_permissions(self):
        self.extract()
        for name in ("example", "custom"):
            skill = Path(self.env["SPORE_HOME"]) / "skills" / name / "SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text(f"local {name}\n")
            skill.chmod(0o640)
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in ("example", "custom"):
            skill = Path(self.env["SPORE_HOME"]) / "skills" / name / "SKILL.md"
            self.assertEqual(skill.read_text(), f"local {name}\n")
            self.assertEqual(skill.stat().st_mode & 0o777, 0o640)

    def test_release_packages_no_loose_skills_or_references(self):
        with (self.repo / ".gitignore").open("a") as ignore:
            ignore.write(
                "/skills/local-only/\n/skills/example/references/private.txt\n"
            )
        self.commit()
        local = self.repo / "skills/local-only"
        local.mkdir()
        (local / "SKILL.md").write_text("Ignored local skill")
        (self.repo / "skills/example/references/private.txt").write_text(
            "Local fixture"
        )
        global_skill = Path(self.env["SPORE_HOME"]) / "skills/global-only"
        global_skill.mkdir(parents=True)
        (global_skill / "SKILL.md").write_text("Global fixture")
        self.extract()
        self.assertFalse((self.package / "skills").exists())

    def test_checksum_mismatch_stops_before_installation(self):
        self.extract()
        with self.archive.open("ab") as archive:
            archive.write(b"corrupt")
        result = self.install()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Checksum mismatch", result.stderr)
        self.assertFalse((self.root / "home/.spore").exists())

    def test_missing_checksum_installs(self):
        self.extract()
        self.checksum.unlink()
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("without checksum", result.stderr)

    def test_missing_archive_with_checksum_fails(self):
        self.extract()
        self.archive.unlink()
        self.assertNotEqual(self.install().returncode, 0)

    def test_changelog_and_clean_tree_are_required(self):
        (self.repo / "CHANGELOG.md").unlink()
        self.assertNotEqual(self.generate().returncode, 0)
        (self.repo / "CHANGELOG.md").write_text("## [1.2.30]\n")
        self.commit()
        self.assertNotEqual(self.generate().returncode, 0)
        (self.repo / "CHANGELOG.md").write_text("## [1.2.3]\n")
        self.assertNotEqual(self.generate().returncode, 0)
        self.assertEqual(self.git("tag", "--list").stdout, "")

    def test_cargo_version_mismatch_stops_before_build_and_tag(self):
        (self.repo / "Cargo.toml").write_text(
            '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "1.2.2"\n'
        )
        self.commit()
        result = self.generate()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Cargo version differs from VERSION", result.stderr)
        self.assertEqual(self.git("tag", "--list").stdout, "")
        self.assertFalse((self.repo / "target").exists())

    def test_dynamic_binary_creates_no_tag(self):
        self.tool(
            "readelf",
            "#!/bin/sh\ncase $1 in -h) echo 'Advanced Micro Devices X86-64';; -l) echo INTERP;; esac\n",
        )
        self.assertNotEqual(self.generate().returncode, 0)
        self.assertEqual(self.git("tag", "--list").stdout, "")

    def publish_setup(self):
        remote = self.root / "remote.git"
        subprocess.run(["git", "init", "-q", "--bare", str(remote)], check=True)
        self.git("remote", "add", "origin", "git@github.com:example/spore.git")
        self.git(
            "config", f"url.{remote}.insteadOf", "git@github.com:example/spore.git"
        )
        self.log = self.root / "gh.log"
        self.notes = self.root / "gh.notes"
        # Record the value that follows --notes, byte for byte.
        self.tool(
            "gh",
            f'''#!/bin/sh
echo "$@" >> "{self.log}"
case "$1 $2" in "release view") exit 1;; esac
while [ $# -gt 0 ]; do
    if [ "$1" = --notes ]; then printf '%s' "$2" > "{self.notes}"; fi
    shift
done
exit 0
''',
        )
        return remote

    def publish(self):
        return subprocess.run(
            ["bash", "scripts/generate_release.sh", "--publish"],
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def test_publish_pushes_only_tag_and_creates_release(self):
        remote = self.publish_setup()
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        tags = subprocess.run(
            ["git", "-C", str(remote), "tag", "--list"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        self.assertEqual(tags.strip(), "v1.2.3")
        branches = subprocess.run(
            ["git", "-C", str(remote), "branch", "--list"],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
        self.assertEqual(branches.strip(), "")
        create = [
            line
            for line in self.log.read_text().splitlines()
            if line.startswith("release create")
        ]
        self.assertEqual(len(create), 1)
        self.assertIn("spore-v1.2.3-linux-x86_64.tar.gz.sha256", create[0])
        self.assertIn("--verify-tag", create[0])

    def test_publish_notes_are_the_changelog_entry_of_the_version(self):
        self.publish_setup()
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        notes = self.notes.read_text()
        self.assertIn("Static Linux x86-64 release.", notes)
        self.assertIn("### Features", notes)
        self.assertIn("- Added the notes fixture.", notes)
        self.assertNotIn("## [1.2.3]", notes)
        self.assertNotIn("Older change", notes)

    def test_publish_stops_before_build_when_the_entry_is_empty(self):
        self.publish_setup()
        (self.repo / "CHANGELOG.md").write_text(
            "## [1.2.3] - 2026-11-30\n\n## [1.2.2] - 2026-11-01\n\n- Older change.\n"
        )
        self.commit()
        result = self.publish()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no content for the release notes", result.stderr)
        self.assertEqual(self.git("tag", "--list").stdout, "")

    def test_publish_stops_before_build_when_release_exists(self):
        self.publish_setup()
        self.tool("gh", "#!/bin/sh\nexit 0\n")
        self.assertNotEqual(self.publish().returncode, 0)
        self.assertEqual(self.git("tag", "--list").stdout, "")

    def test_publish_resumes_from_local_build_for_same_commit(self):
        self.publish_setup()
        self.assertEqual(self.generate().returncode, 0)
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Reusing local tag", result.stdout)

    def test_unknown_option_is_rejected(self):
        result = subprocess.run(
            ["bash", "scripts/generate_release.sh", "--other"],
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Usage", result.stderr)


if __name__ == "__main__":
    unittest.main()
