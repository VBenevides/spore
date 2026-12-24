# Release packaging and installation

## Scope

Spore packages Linux x86-64 binaries built with `STATIC=1`. The archive installer does not compile source or require Rust.

The [README](../README.md#install) covers installation and first use. [State storage](state.md) describes runtime data and cleanup.

## Install a downloaded release

Use Bash and standard GNU tools, including `tar`, `sha256sum`, `install`, `readlink`, and `mktemp`.

1. Download the archive from a trusted release source.
2. Download its matching checksum file when available.
3. Keep both files in the same directory.
4. Extract the archive and run its installer:

```sh
tar -xzf spore-v0.1.0-linux-x86_64.tar.gz
cd spore-v0.1.0-linux-x86_64
./install.sh
```

5. Ensure `~/.local/bin` is on `PATH`.
6. Run `spore` in your project directory.

### Checksum behavior

For version `0.1.0`, the installer looks for `spore-v0.1.0-linux-x86_64.tar.gz.sha256` beside the extracted directory or inside it. It verifies the named archive before installation writes. A malformed checksum, a mismatch, or a missing archive with a present checksum stops installation. Without a checksum file, installation continues with a warning.

Keep the original archive until installation finishes. The checksum checks the archive, not changes made to extracted files afterward. It is not a signature or proof of publisher identity. For verification before extraction, run this command in the download directory:

```sh
sha256sum -c spore-v0.1.0-linux-x86_64.tar.gz.sha256
```

### Installed resources and upgrades

| Resource | Source | Consumer and interface | Lifecycle and security boundary |
| --- | --- | --- | --- |
| `~/.spore/bin/spore-tui` | Archive `bin/spore-tui` | User through the `spore` symlink | Installer replaces the executable without compiling |
| `~/.spore/bin/spore-server` | Archive `bin/spore-server` | TUI child process over JSON-RPC stdio | Must remain beside the TUI executable |
| `~/.local/bin/spore` | Installer-created symlink | Shell through `PATH` | Installer refuses to replace an unrelated command |
| Built-in skills and references | Embedded binary resources | Skill discovery and explicit invocation | Updated with the binaries; no loose skill files are installed |
| `~/.spore/skills/<name>/` | User-installed files or local overrides | Native skill discovery | Existing files and permissions are preserved |
| Sessions, configuration, and credentials | Runtime state | Server and harness | Installer preserves contents; runtime retention still applies |

The installer creates `bin`, `sessions`, `agent`, `skills`, `auth`, and `requests` with owner-only directory permissions. It rejects symlinked installation subdirectories and symlinked destination executables.

Run the newer archive's installer to update the binaries and their embedded skills. Local skill files can override built-in skills and remain unchanged. Copies left by older installers are not deleted automatically. Review local customizations before moving obsolete copies outside the skill discovery root.

`SPORE_HOME` overrides the installation root, and `LOCAL_BIN` overrides the command directory. These are installer settings, not runtime state selectors. For a custom state location, configure `SPORE_STATE_DIR` separately as described in [state resolution](state.md#resolution-order).

Static binaries do not include external programs. The default backend still needs `bwrap` and usable unprivileged user namespaces. The installer reports missing `bwrap` without changing isolation settings.

## Generate a release

The generator requires Git, Make, Cargo, Rust, GNU `readelf`, `tar`, and `sha256sum`. Static compilation also requires the musl target and either Zig or `x86_64-linux-musl-gcc`.

### Ouro pin check

The server installs Ouro on request. The committed Ouro pin has four constants in `crates/spore-harness/src/extensions.rs`: `OURO_VERSION`, `OURO_COMMIT`, `OURO_INSTALLER`, and `OURO_INSTALLER_SHA256`.

The release generator runs `scripts/check_ouro.sh` before the build. The check does these steps:

1. Read the latest stable Ouro release from the GitHub API. Skip drafts and pre-releases.
2. Resolve the release tag to one commit with `git ls-remote`.
3. Build the `install.sh` URL at that commit and compute its SHA-256.
4. Compare the version, commit, URL, and hash with the constants.
5. Run the installer in a temporary directory and require an executable `ouro`.

A stale pin stops the release before the build. The error prints the expected values and the update command.

The generator writes `target/releases/<name>.release-notes.md`. The file contains the changelog entry and the four checked pin values. A published GitHub release uses the same text. An offline build writes that the pin was not checked.

The reuse path for an existing tag and archive runs `scripts/check_ouro.sh --pin-only`. It checks the pin but does not run the installer smoke test. The existing archive checksum is still verified before publication.

Use `--offline` only for a local build with no network:

```sh
./scripts/generate_release.sh --offline
```

The flag prints a warning and skips the pin check. The local artifact can contain a stale Ouro pin. The release notes state that the pin was not checked. `--offline` is rejected with `--publish`.

Run `scripts/update_ouro.sh` to resolve the latest stable release and update all four constants in one write. Then run `scripts/check_ouro.sh`, review the diff, and commit the constants.

The scripts need `curl`, `git`, `python3`, and `sha256sum`. The release host must have network access unless you use `--offline`.

1. Set the release version in the root `VERSION` file.
2. Add its release heading to `CHANGELOG.md`, such as `## [0.1.0] - 2026-11-30`.
3. Commit the release inputs and leave the working tree clean.
4. Install the musl target if it is missing:

```sh
rustup target add x86_64-unknown-linux-musl
```

5. Generate the archive:

```sh
./scripts/generate_release.sh
```

The script runs `make build STATIC=1 PROFILE=release TARGET=x86_64-unknown-linux-musl`. It rejects executables with an ELF interpreter or shared-library dependencies.

For version `0.1.0`, successful output is:

```text
target/releases/spore-v0.1.0-linux-x86_64.tar.gz
target/releases/spore-v0.1.0-linux-x86_64.tar.gz.sha256
```

The archive contains both binaries, `install.sh`, `VERSION`, and `CHANGELOG.md`. Default skills and references are embedded in the binaries, not exported as loose files.

The generator creates the local annotated tag `v0.1.0` after packaging. Existing tags or output files cause failure. Repository changes during the build also stop tag creation. If output publication fails after tagging, inspect the tag and output directory before retrying.

To regenerate a local release, use `--force`:

```sh
./scripts/generate_release.sh --force
```

Force deletes the local tag `v<VERSION>` and the archive and checksum for that version, then it runs again. It keeps other versions in `target/releases/` and never touches the remote. Force is not available with `--publish`.

No push, GitHub release creation, or asset upload happens without `--publish`.

### Publish with `--publish`

```sh
./scripts/generate_release.sh --publish
```

Prerequisites: `gh` is installed and authenticated, and `origin` is a GitHub SSH or HTTPS URL. Push the release commit first with `git push origin main`.

1. The script checks `gh`, its login, and that no GitHub release exists for the tag. It also reads the `CHANGELOG.md` entry of the version and stops if the entry has no content. These checks run before the build.
2. It builds the release as described above. If the local tag already points at the current commit and the archive and checksum exist, it reuses them.
3. It verifies the archive against its checksum file.
4. It pushes only `refs/tags/v<VERSION>`, without force. Git rejects a different tag already on the remote.
5. It creates the GitHub release with the archive and checksum attached. The release notes are one install sentence, the checked Ouro pin values, and the changelog entry of `VERSION`. The entry is every line between its `## [<VERSION>]` heading and the next `##` heading.

The script never pushes `main` and never overwrites a release. If the push or release step fails, fix the cause and run the command again.

## Packaging flow

This sequence covers local generation and installation. Arrows show commands and file transfers, not network publication.

```mermaid
sequenceDiagram
    participant Maintainer
    participant Generator
    participant Git
    participant Archive
    participant Installer
    participant Home
    Maintainer->>Generator: Run generate_release.sh
    Generator->>Git: Check version tag and clean tree
    Generator->>Generator: Build static binaries and package files
    Generator->>Archive: Write tar.gz and SHA-256 file
    Generator->>Git: Create local version tag
    Maintainer->>Installer: Extract archive and run install.sh
    opt Matching checksum file exists
        Installer->>Archive: Verify archive checksum
    end
    Installer->>Home: Copy binaries with embedded skills
    Installer->>Home: Create spore symlink
```

The generator prepares release files before creating the tag. The installer checks an available checksum before copying prebuilt files into the user's installation.

## Source and verification

- [Generator](../scripts/generate_release.sh): input checks, static build, archive, checksum, and local tag, and optional publication.
- [Installer](../scripts/install_release.sh): checksum policy and installation layout.
- [Makefile](../Makefile): build targets and native compiler selection.
- [TUI entry point](../crates/spore-tui/src/main.rs): sibling server lookup.
- [Regression tests](../tests/test_release_installer.py): isolated Git, archive, and installation checks with mocked compilation and ELF inspection.

Run the offline checks with:

```sh
bash -n scripts/generate_release.sh scripts/install_release.sh
shellcheck scripts/generate_release.sh scripts/install_release.sh
python3 -m unittest discover -s tests -p test_release_installer.py -v
```

These tests do not verify actual static compilation or a GitHub download. The release generator and network-dependent setup commands were not run for this documentation update.
