#!/usr/bin/env bash
# Resolve the latest stable Ouro release and update the committed pin.
# The default path uses the network. Tests override the URL and tools.
set -euo pipefail

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
source_file=crates/spore-harness/src/extensions.rs
[[ -f $source_file ]] || fail "Missing $source_file."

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
version=${tag#v}

commit=$("$git_cmd" ls-remote "$git_url" "refs/tags/$tag^{}" 2>/dev/null | awk 'NR == 1 { print $1 }' || true)
if [[ -z $commit ]]; then
    commit=$("$git_cmd" ls-remote "$git_url" "refs/tags/$tag" 2>/dev/null | awk 'NR == 1 { print $1 }' || true)
fi
[[ $commit =~ ^[0-9a-fA-F]{40}$ ]] || fail "Cannot resolve Ouro tag $tag to one commit."

installer="$raw_base/$commit/install.sh"
script="$work/install.sh"
if ! "$curl_cmd" -fsSL --max-time 30 "$installer" -o "$script"; then
    fail "Cannot download the Ouro installer at $commit."
fi
checksum=$(sha256sum "$script" | awk '{ print $1 }')

python3 - "$source_file" "$version" "$commit" "$installer" "$checksum" <<'PY'
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
values = {
    "OURO_VERSION": sys.argv[2],
    "OURO_COMMIT": sys.argv[3],
    "OURO_INSTALLER": sys.argv[4],
    "OURO_INSTALLER_SHA256": sys.argv[5],
}
text = path.read_text(encoding="utf-8")
for name, value in values.items():
    pattern = re.compile(rf'(^const {re.escape(name)}: &str =\s*)"[^"]*";', re.MULTILINE)
    text, count = pattern.subn(rf'\g<1>"{value}";', text)
    if count != 1:
        raise SystemExit(f"expected one {name} constant, found {count}")
temporary = path.with_suffix(path.suffix + ".tmp")
temporary.write_text(text, encoding="utf-8")
temporary.replace(path)
PY

printf 'Updated the Ouro pin to %s (%s).\n' "$tag" "$commit"
printf 'Run ./scripts/check_ouro.sh, then commit the constants.\n'
