#!/usr/bin/env bash
# This script is bundled as install.sh in each release archive.
set -euo pipefail
fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
[[ $# == 0 ]] || fail 'Usage: ./install.sh'
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail 'This release requires Linux x86-64.'
package=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
[[ -f $package/VERSION ]] || fail 'The release VERSION file is missing.'
version=$(<"$package/VERSION")
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]] || fail 'The release version is invalid.'
name="spore-v$version-linux-x86_64.tar.gz"
# Support checksums beside the downloaded archive or inside the extracted folder.
verified=0
for directory in "$(dirname -- "$package")" "$package"; do
    manifest="$directory/$name.sha256"
    [[ -f $manifest ]] || continue
    archive="$directory/$name"
    [[ -f $archive ]] || archive="$(dirname -- "$package")/$name"
    [[ -f $archive ]] || fail "Checksum exists but $name is missing. Keep the archive beside the extracted folder."
    # Read only the expected archive entry. Never let a manifest name other files.
    expected=$(awk -v name="$name" '$2 == name || $2 == "*" name { print $1 }' "$manifest")
    [[ $expected =~ ^[0-9a-fA-F]{64}$ ]] || fail "Invalid checksum entry in $manifest."
    actual=$(sha256sum -- "$archive")
    actual=${actual%% *}
    [[ ${actual,,} == "${expected,,}" ]] || fail "Checksum mismatch for $name. Installation stopped."
    verified=1
done
if (( verified )); then
    printf 'Archive checksum verified.\n'
else
    printf 'Warning: no %s.sha256 found. Installing without checksum verification.\n' "$name" >&2
fi
for binary in spore-tui spore-server; do
    [[ -f $package/bin/$binary && -x $package/bin/$binary ]] || fail "Missing release executable: $binary"
done
home="${SPORE_HOME:-$HOME/.spore}"
local_bin="${LOCAL_BIN:-$HOME/.local/bin}"
mkdir -p -- "$home" "$local_bin"
home=$(cd -- "$home" && pwd)
local_bin=$(cd -- "$local_bin" && pwd)
command="$local_bin/spore"
if [[ -e $command || -L $command ]]; then
    [[ -L $command && $(readlink -- "$command") == "$home/bin/spore-tui" ]] \
        || fail "Refusing to replace an unrelated command: $command"
fi
# Do not follow installation-directory symlinks into unrelated locations.
for directory in bin sessions agent skills auth requests; do
    [[ ! -L $home/$directory ]] || fail "Refusing a symlinked installation directory: $home/$directory"
done
umask 077
install -d -m 700 "$home" "$home/bin" "$home/sessions" "$home/agent" "$home/skills" "$home/auth" "$home/requests"
for binary in spore-tui spore-server; do
    [[ ! -L $home/bin/$binary ]] || fail "Refusing a symlinked executable: $home/bin/$binary"
    temporary=$(mktemp "$home/bin/.$binary.XXXXXX")
    install -m 755 "$package/bin/$binary" "$temporary"
    mv -f -- "$temporary" "$home/bin/$binary"
done
# Preserve custom and previously installed skills. Install missing bundled skills.
for skill in "$package"/skills/*/; do
    [[ -f $skill/SKILL.md ]] || continue
    skill_name=$(basename -- "$skill")
    destination="$home/skills/$skill_name"
    if [[ -e $destination || -L $destination ]]; then
        printf 'Kept existing skill: %s\n' "$skill_name"
        continue
    fi
    cp -R -- "$skill" "$destination"
    chmod -R go-rwx -- "$destination"
done
ln -sfn -- "$home/bin/spore-tui" "$command"
printf 'Installed Spore %s\nCommand: %s\nRun: spore\n' "$version" "$command"
case ":$PATH:" in
    *":$local_bin:"*) ;;
    *) printf 'Add this directory to PATH: %s\n' "$local_bin" ;;
esac
if ! command -v bwrap >/dev/null 2>&1; then
    printf 'Note: the Bubblewrap backend requires bwrap on PATH. Isolation settings were not changed.\n'
fi
