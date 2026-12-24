#!/usr/bin/env bash
# Check the committed Ouro pin against the latest stable Ouro release.
# The default path uses the network. Tests override the URL and tools.
set -euo pipefail

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
source_file=crates/spore-harness/src/extensions.rs
offline=0
pin_only=0
for arg in "$@"; do
    case "$arg" in
        --offline) offline=1 ;;
        --pin-only) pin_only=1 ;;
        *) fail 'Usage: ./scripts/check_ouro.sh [--offline | --pin-only]' ;;
    esac
done
[[ -f $source_file ]] || fail "Missing $source_file."
read_constant() {
    awk -v name="$1" '
        $1 == "const" && $2 == name ":" { active = 1 }
        active && match($0, /"[^"]*"/) {
            print substr($0, RSTART + 1, RLENGTH - 2)
            exit
        }
    ' "$source_file"
}
version=$(read_constant OURO_VERSION)
commit=$(read_constant OURO_COMMIT)
installer=$(read_constant OURO_INSTALLER)
checksum=$(read_constant OURO_INSTALLER_SHA256)
for value in "$version" "$commit" "$installer" "$checksum"; do
    [[ -n $value ]] || fail "Missing an Ouro pin constant in $source_file."
done
if (( offline )); then
    printf 'warning: offline build skips the Ouro pin check. The pin may be stale.\n' >&2
    exit 0
fi

api_url=${OURO_API_URL:-'https://api.github.com/repos/VBenevides/Ouro/releases?per_page=20'}
git_url=${OURO_GIT_URL:-'https://github.com/VBenevides/Ouro.git'}
raw_base=${OURO_RAW_BASE:-'https://raw.githubusercontent.com/VBenevides/Ouro'}
curl_cmd=${OURO_CURL:-curl}
git_cmd=${OURO_GIT:-git}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

releases="$work/releases.json"
if ! "$curl_cmd" -fsSL --max-time 30 \
    -H 'Accept: application/vnd.github+json' \
    "$api_url" -o "$releases"; then
    fail 'Cannot read the Ouro release list. Check the network connection.'
fi
tag=$(python3 - "$releases" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    releases = json.load(handle)
for release in releases:
    if release.get("draft") or release.get("prerelease"):
        continue
    tag = release.get("tag_name", "")
    if tag:
        print(tag)
        sys.exit(0)
sys.exit(2)
PY
) || fail 'No stable Ouro release is available.'
expected_version=${tag#v}

resolved=$("$git_cmd" ls-remote "$git_url" "refs/tags/$tag^{}" 2>/dev/null | awk 'NR == 1 { print $1 }' || true)
if [[ -z $resolved ]]; then
    resolved=$("$git_cmd" ls-remote "$git_url" "refs/tags/$tag" 2>/dev/null | awk 'NR == 1 { print $1 }' || true)
fi
[[ $resolved =~ ^[0-9a-fA-F]{40}$ ]] || fail "Cannot resolve Ouro tag $tag to one commit."
expected_installer="$raw_base/$resolved/install.sh"
script="$work/install.sh"
if ! "$curl_cmd" -fsSL --max-time 30 "$expected_installer" -o "$script"; then
    fail "Cannot download the Ouro installer at $resolved."
fi
expected_checksum=$(sha256sum "$script" | awk '{ print $1 }')

if [[ $expected_version != "$version" ||
    $resolved != "$commit" ||
    $expected_installer != "$installer" ||
    $expected_checksum != "$checksum" ]]; then
    printf 'error: the Ouro pin is stale.\n' >&2
    printf '  latest stable: %s (%s)\n' "$tag" "$resolved" >&2
    printf '  version: %s\n' "$expected_version" >&2
    printf '  installer: %s\n' "$expected_installer" >&2
    printf '  sha256: %s\n' "$expected_checksum" >&2
    fail 'Run ./scripts/update_ouro.sh and commit the result.'
fi

if (( ! pin_only )); then
    install_dir="$work/install"
    if ! OURO_INSTALL_DIR="$install_dir" OURO_VERSION="$expected_version" sh "$script"; then
        fail 'The Ouro installer smoke test failed. The committed pin stays unchanged.'
    fi
    [[ -x "$install_dir/ouro" ]] || fail 'The Ouro installer smoke test produced no executable.'
fi
printf 'Ouro pin matches %s (%s).\n' "$tag" "$resolved"
