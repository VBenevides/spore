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
PIN_SOURCE = "internal/harness/extensions.go"


class ReleaseInstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.repo = self.root / "repo"
        (self.repo / "scripts").mkdir(parents=True)
        for name in (
            "check_ouro.sh",
            "generate_release.sh",
            "install_release.sh",
            "update_ouro.sh",
        ):
            shutil.copy2(ROOT / "scripts" / name, self.repo / "scripts" / name)
        (self.repo / "VERSION").write_text("1.2.3\n")
        (self.repo / "CHANGELOG.md").write_text(
            "# Changelog\n\n"
            "## [1.2.3] - 2026-11-30\n\n### Features\n\n- Added the notes fixture.\n\n"
            "## [1.2.2] - 2026-11-01\n\n- Older change.\n"
        )
        (self.repo / ".gitignore").write_text("/target/\n/build/\n")
        self.fixtures = self.root / "fixtures"
        self.fixtures.mkdir()
        self.ouro_tag = "v0.2.0"
        self.ouro_version = "0.2.0"
        self.ouro_commit = "a" * 40
        self.ouro_script = (
            "#!/bin/sh\n"
            "set -eu\n"
            'mkdir -p "$OURO_INSTALL_DIR"\n'
            "printf '#!/bin/sh\\nexit 0\\n' > \"$OURO_INSTALL_DIR/ouro\"\n"
            'chmod 0755 "$OURO_INSTALL_DIR/ouro"\n'
        )
        self.ouro_hash = hashlib.sha256(self.ouro_script.encode()).hexdigest()
        self.ouro_url = f"http://fixture.invalid/ouro/{self.ouro_commit}/install.sh"
        (self.fixtures / "releases.json").write_text(
            '[{"tag_name": "v0.2.0", "draft": false, "prerelease": false}]\n'
        )
        (self.fixtures / "install.sh").write_text(self.ouro_script)
        (self.repo / PIN_SOURCE).parent.mkdir(parents=True)
        self.write_pin()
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
mkdir -p build/release
for binary in spore-tui spore-server; do
 printf '#!/bin/sh\\nexit 0\\n' > "build/release/$binary"
 chmod +x "build/release/$binary"
done
""",
        )
        self.tool(
            "readelf",
            "#!/bin/sh\n[ \"$1\" != -h ] || echo 'Advanced Micro Devices X86-64'\nexit 0\n",
        )
        self.tool(
            "curl",
            f'''#!/bin/sh
set -eu
[ ! -f "{self.fixtures}/offline" ] || exit 7
out=
url=
while [ $# -gt 0 ]; do
    case "$1" in
        -o) out=$2; shift 2 ;;
        http*) url=$1; shift ;;
        *) shift ;;
    esac
done
printf '%s\n' "$url" >> "{self.fixtures}/curl.log"
case "$url" in
    *"/releases?"*) cp "{self.fixtures}/releases.json" "$out" ;;
    *"/install.sh")
        [ ! -f "{self.fixtures}/missing-installer" ] || exit 22
        cp "{self.fixtures}/install.sh" "$out"
        ;;
    *) exit 22 ;;
esac
''',
        )
        self.tool(
            "ouro-git",
            '#!/bin/sh\nprintf \'%s\\t%s\\n\' "$OURO_TEST_COMMIT" "$OURO_TEST_REF"\n',
        )
        self.env = dict(
            os.environ,
            PATH=f"{self.tools}:{os.environ['PATH']}",
            HOME=str(self.root / "home"),
            SPORE_HOME=str(self.root / "home/.spore"),
            LOCAL_BIN=str(self.root / "home/.local/bin"),
            OURO_API_URL="http://fixture.invalid/api/releases?per_page=20",
            OURO_GIT_URL="http://fixture.invalid/ouro.git",
            OURO_RAW_BASE="http://fixture.invalid/ouro",
            OURO_CURL=str(self.tools / "curl"),
            OURO_GIT=str(self.tools / "ouro-git"),
            OURO_TEST_COMMIT=self.ouro_commit,
            OURO_TEST_REF="refs/tags/v0.2.0",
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

    def generate(self, *args):
        command = ["bash", "scripts/generate_release.sh", *args]
        if "--publish" not in args:
            command.append("--offline")
        return subprocess.run(
            command,
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def generate_online(self, *args):
        return subprocess.run(
            ["bash", "scripts/generate_release.sh", *args],
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def check_ouro(self, *args):
        return subprocess.run(
            ["bash", "scripts/check_ouro.sh", *args],
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def update_ouro(self):
        return subprocess.run(
            ["bash", "scripts/update_ouro.sh"],
            cwd=self.repo,
            env=self.env,
            check=False,
            capture_output=True,
            text=True,
        )

    def set_release(self, releases, commit=None, ref=None):
        import json

        (self.fixtures / "releases.json").write_text(
            json.dumps(releases, separators=(",", ":")) + "\n"
        )
        if commit is not None:
            self.env["OURO_TEST_COMMIT"] = commit
        if ref is not None:
            self.env["OURO_TEST_REF"] = ref

    def write_pin(self, script=None, version=None, commit=None, url=None):
        if script is not None:
            (self.fixtures / "install.sh").write_text(script)
            self.ouro_script = script
            self.ouro_hash = hashlib.sha256(script.encode()).hexdigest()
        version = self.ouro_version if version is None else version
        commit = self.ouro_commit if commit is None else commit
        url = self.ouro_url if url is None else url
        (self.repo / PIN_SOURCE).write_text(
            "package harness\n\n// Offline fixture for the Ouro pin.\nconst (\n"
            f'\touroVersion = "{version}"\n'
            f'\touroCommit = "{commit}"\n'
            f'\touroInstaller       = "{url}"\n'
            f'\touroInstallerSHA256 = "{self.ouro_hash}"\n'
            ")\n"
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

    def test_release_archive_keeps_its_layout(self):
        self.extract()
        with tarfile.open(self.archive) as archive:
            names = sorted(m.name for m in archive.getmembers() if m.isfile())
        files = ("CHANGELOG.md", "VERSION", "bin/spore-server", "bin/spore-tui")
        self.assertEqual(
            names, [f"{self.package.name}/{file}" for file in (*files, "install.sh")]
        )

    def test_upgrade_replaces_binaries_and_keeps_state(self):
        self.extract()
        home = Path(self.env["SPORE_HOME"])
        state = {
            "config.yml": "provider: codex\n",
            "sessions/abc.jsonl": '{"version":1}\n',
            "auth/accounts.json": "{}\n",
        }
        for name, text in {
            **state,
            "bin/spore-tui": "rust",
            "bin/spore-server": "rust",
        }.items():
            (home / name).parent.mkdir(parents=True, exist_ok=True)
            (home / name).write_text(text)
        command = Path(self.env["LOCAL_BIN"]) / "spore"
        command.parent.mkdir(parents=True)
        command.symlink_to(home / "bin/spore-tui")
        result = self.install()
        self.assertEqual(result.returncode, 0, result.stderr)
        for name in ("spore-tui", "spore-server"):
            self.assertEqual(
                (home / "bin" / name).read_bytes(),
                (self.package / "bin" / name).read_bytes(),
            )
        for name, text in state.items():
            self.assertEqual((home / name).read_text(), text)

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

    def test_publish_notes_include_the_checked_ouro_pin(self):
        self.publish_setup()
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        notes = self.notes.read_text()
        self.assertIn(f"Version: {self.ouro_version}", notes)
        self.assertIn(f"Commit: {self.ouro_commit}", notes)
        self.assertIn(f"Installer: {self.ouro_url}", notes)
        self.assertIn(f"SHA-256: {self.ouro_hash}", notes)

    def test_offline_notes_state_the_pin_was_not_checked(self):
        result = self.generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("skips the Ouro pin check", result.stderr)
        notes = (
            self.repo / "target/releases/spore-v1.2.3-linux-x86_64.release-notes.md"
        ).read_text()
        self.assertIn("not checked because this build used --offline", notes)
        self.assertNotIn(self.ouro_commit, notes)
        self.assertIn("- Added the notes fixture.", notes)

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

    def test_force_recreates_the_local_tag_and_output(self):
        self.assertEqual(self.generate().returncode, 0)
        archive = self.repo / "target/releases/spore-v1.2.3-linux-x86_64.tar.gz"
        checksum = archive.with_suffix(".gz.sha256")
        archive.write_bytes(b"stale")
        checksum.write_text("stale\n")
        result = self.generate("--force")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Deleted local tag v1.2.3.", result.stdout)
        self.assertNotEqual(archive.read_bytes(), b"stale")
        self.assertNotEqual(checksum.read_text(), "stale\n")

    def test_force_moves_a_stale_tag_to_head(self):
        self.assertEqual(self.generate().returncode, 0)
        old = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("tag", "-d", "v1.2.3")
        (self.repo / "extra.txt").write_text("change\n")
        self.commit()
        self.git("tag", "-a", "v1.2.3", old, "-m", "stale")
        result = self.generate("--force")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.git("rev-parse", "v1.2.3^{commit}").stdout.strip(),
            self.git("rev-parse", "HEAD").stdout.strip(),
        )

    def test_force_keeps_output_from_other_versions(self):
        other = self.repo / "target/releases/spore-v0.0.1-linux-x86_64.tar.gz"
        other.parent.mkdir(parents=True, exist_ok=True)
        other.write_bytes(b"other version")
        result = self.generate("--force")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(other.read_bytes(), b"other version")

    def test_force_is_rejected_with_publish(self):
        result = self.generate("--force", "--publish")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--force cannot be used with --publish", result.stderr)

    def test_ouro_check_accepts_the_committed_pin(self):
        result = self.check_ouro()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Ouro pin matches v0.2.0", result.stdout)

    def test_ouro_check_stops_on_a_newer_stable_release(self):
        self.set_release(
            [{"tag_name": "v0.2.1", "draft": False, "prerelease": False}],
            commit="b" * 40,
            ref="refs/tags/v0.2.1",
        )
        result = self.check_ouro()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("stale", result.stderr)
        self.assertIn("./scripts/update_ouro.sh", result.stderr)

    def test_ouro_check_stops_on_a_changed_installer_hash(self):
        (self.fixtures / "install.sh").write_text(self.ouro_script + "\n")
        result = self.check_ouro()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("stale", result.stderr)

    def test_ouro_check_stops_on_a_changed_installer_commit(self):
        self.write_pin(url=f"http://fixture.invalid/ouro/{'b' * 40}/install.sh")
        result = self.check_ouro()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("stale", result.stderr)

    def test_ouro_check_skips_prereleases(self):
        self.set_release(
            [
                {"tag_name": "v0.3.0", "draft": False, "prerelease": True},
                {"tag_name": "v0.2.0", "draft": False, "prerelease": False},
                {"tag_name": "v0.1.9", "draft": True, "prerelease": False},
            ],
            commit=self.ouro_commit,
            ref="refs/tags/v0.2.0",
        )
        result = self.check_ouro()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_ouro_check_stops_when_no_stable_release_exists(self):
        self.set_release([{"tag_name": "v0.3.0", "draft": False, "prerelease": True}])
        result = self.check_ouro()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("No stable Ouro release", result.stderr)

    def test_publish_stops_when_the_ouro_network_fails(self):
        self.publish_setup()
        (self.fixtures / "offline").touch()
        result = self.publish()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Cannot read the Ouro release list", result.stderr)
        self.assertEqual(self.git("tag", "--list").stdout, "")

    def test_ouro_update_writes_all_four_constants(self):
        new_commit = "b" * 40
        new_script = self.ouro_script + "# new release\n"
        self.set_release(
            [{"tag_name": "v0.2.1", "draft": False, "prerelease": False}],
            commit=new_commit,
            ref="refs/tags/v0.2.1",
        )
        (self.fixtures / "install.sh").write_text(new_script)
        result = self.update_ouro()
        self.assertEqual(result.returncode, 0, result.stderr)
        text = (self.repo / PIN_SOURCE).read_text()
        self.assertIn('ouroVersion = "0.2.1"', text)
        self.assertIn(f'ouroCommit = "{new_commit}"', text)
        self.assertIn(f"{new_commit}/install.sh", text)
        self.assertIn(hashlib.sha256(new_script.encode()).hexdigest(), text)

    def test_ouro_check_stops_when_the_installer_is_missing(self):
        (self.fixtures / "missing-installer").touch()
        result = self.check_ouro()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Cannot download the Ouro installer", result.stderr)

    def test_ouro_smoke_failure_stops_the_release(self):
        self.write_pin(script="#!/bin/sh\nexit 1\n")
        result = self.check_ouro()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("smoke test failed", result.stderr)
        self.commit()
        self.publish_setup()
        result = self.publish()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("smoke test failed", result.stderr)
        self.assertEqual(self.git("tag", "--list").stdout, "")

    def test_force_and_publish_run_the_ouro_check(self):
        log = self.fixtures / "curl.log"
        result = self.generate_online("--force")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(log.exists())
        self.publish_setup()
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Reusing local tag", result.stdout)
        self.assertGreaterEqual(len(log.read_text().splitlines()), 4)

    def test_reuse_checks_the_pin_without_the_smoke_test(self):
        self.assertEqual(self.generate().returncode, 0)
        self.write_pin(script="#!/bin/sh\nexit 1\n")
        self.commit()
        self.git("tag", "-f", "-m", "release", "v1.2.3", "HEAD")
        self.publish_setup()
        result = self.publish()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Reusing local tag", result.stdout)

    def test_offline_build_prints_a_warning_and_publish_rejects_it(self):
        result = self.generate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("offline build skips the Ouro pin check", result.stderr)
        self.assertEqual(self.git("tag", "--list").stdout.strip(), "v1.2.3")
        result = self.generate_online("--publish", "--offline")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--offline cannot be used with --publish", result.stderr)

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
