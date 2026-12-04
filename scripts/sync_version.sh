#!/usr/bin/env bash
# Copy the release version into Cargo's workspace metadata.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
version=$(<VERSION)
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]]; then
    printf 'error: VERSION must contain one semantic version.\n' >&2
    exit 1
fi

current=$(awk '/^\[/ { workspace = ($0 == "[workspace.package]") }
    workspace && /^version = / { print $3 }' Cargo.toml)
if [[ $current == "\"$version\"" ]]; then
    exit 0
fi
if [[ ${1-} == --check ]]; then
    printf 'error: Cargo version differs from VERSION. Run make sync-version and commit the generated files.\n' >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
tmp=$work/Cargo.toml
cp -- Cargo.toml "$work/original"
awk -v version="$version" '/^\[/ { workspace = ($0 == "[workspace.package]") }
    workspace && /^version = / { $0 = "version = \"" version "\""; count++ }
    { print }
    END { if (count != 1) exit 1 }' Cargo.toml > "$tmp"
cp -- "$tmp" Cargo.toml
if ! "${CARGO:-cargo}" update --workspace --offline; then
    cp -- "$work/original" Cargo.toml
    printf 'error: Could not update Cargo.lock offline. Fetch dependencies and retry make sync-version.\n' >&2
    exit 1
fi
