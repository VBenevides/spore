#!/usr/bin/env bash
# Download the latest Spore release and its checksum, verify them, and install.
# Usage: curl -fsSL <raw-url>/scripts/get_spore.sh | bash
# Optional: SPORE_VERSION=0.1.0 selects a version. SPORE_REPO=owner/name selects a repository.
set -euo pipefail
fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail 'This release requires Linux x86-64.'
for tool in curl tar sha256sum awk; do
    command -v "$tool" >/dev/null 2>&1 || fail "$tool is required."
done
repo=${SPORE_REPO:-VBenevides/spore}
[[ $repo =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ ]] || fail 'SPORE_REPO must look like owner/name.'
base="https://github.com/$repo/releases"
version=${SPORE_VERSION:-}
if [[ -z $version ]]; then
    # The latest-release URL redirects to /tag/v<version>.
    final=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$base/latest") || fail "Could not find the latest release of $repo."
    version=${final##*/tag/v}
    [[ $final == */tag/v* ]] || fail "Could not read the latest version from $final."
fi
version=${version#v}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]] || fail "Invalid version: $version"
name="spore-v$version-linux-x86_64"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
printf 'Downloading Spore %s...\n' "$version"
curl -fsSL -o "$work/$name.tar.gz" "$base/download/v$version/$name.tar.gz" || fail "Could not download $name.tar.gz."
curl -fsSL -o "$work/$name.tar.gz.sha256" "$base/download/v$version/$name.tar.gz.sha256" || fail "Could not download the checksum. Installation stopped."
# Verify before extraction. Read only the expected archive entry.
expected=$(awk -v file="$name.tar.gz" '$2 == file || $2 == "*" file { print $1 }' "$work/$name.tar.gz.sha256")
[[ $expected =~ ^[0-9a-fA-F]{64}$ ]] || fail 'The checksum file has no valid entry for the archive.'
actual=$(sha256sum -- "$work/$name.tar.gz")
[[ ${actual%% *} == "${expected,,}" ]] || fail 'Checksum mismatch. Installation stopped.'
# Accept only entries inside the release folder.
while IFS= read -r entry; do
    [[ $entry == "$name" || $entry == "$name/"* && $entry != *..* ]] || fail "Unexpected archive entry: $entry"
done < <(tar -tzf "$work/$name.tar.gz")
tar -xzf "$work/$name.tar.gz" -C "$work"
# The installer finds the archive and checksum beside the extracted folder and checks them again.
bash "$work/$name/install.sh"
