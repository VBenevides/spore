#!/usr/bin/env bash
# Build a static Linux x86-64 release and create its local Git tag.
# With --publish, also push the tag and create the GitHub release.
set -euo pipefail

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
read_pin() {
    awk -v name="$1" '
        $1 == "const" && $2 == name ":" { active = 1 }
        active && match($0, /"[^"]*"/) {
            print substr($0, RSTART + 1, RLENGTH - 2)
            exit
        }
    ' crates/spore-harness/src/extensions.rs
}
ouro_pin_note() {
    local version commit installer checksum
    version=$(read_pin OURO_VERSION)
    commit=$(read_pin OURO_COMMIT)
    installer=$(read_pin OURO_INSTALLER)
    checksum=$(read_pin OURO_INSTALLER_SHA256)
    [[ -n $version && -n $commit && -n $installer && -n $checksum ]] \
        || fail 'The Ouro pin is incomplete.'
    printf 'Ouro pin:\n- Version: %s\n- Commit: %s\n- Installer: %s\n- SHA-256: %s' \
        "$version" "$commit" "$installer" "$checksum"
}
cd "$root"
publish=0
force=0
offline=0
for arg in "$@"; do
    case "$arg" in
        --publish) (( ! force )) || fail '--force cannot be used with --publish.'; publish=1 ;;
        --force) (( ! publish )) || fail '--force cannot be used with --publish.'; force=1 ;;
        --offline) (( ! publish )) || fail '--offline cannot be used with --publish.'; offline=1 ;;
        *) fail 'Usage: ./scripts/generate_release.sh [--publish | --force] [--offline]' ;;
    esac
done
[[ -f VERSION ]] || fail 'VERSION is required.'
version=$(<VERSION)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$ ]] || fail 'VERSION must contain one semantic version.'
[[ -f CHANGELOG.md ]] || fail 'CHANGELOG.md is required.'
# Match a release heading, not a version mentioned in another entry.
awk -v version="$version" '$1 == "##" && ($2 == "[" version "]" || $2 == version) { found=1 } END { exit !found }' CHANGELOG.md \
    || fail "CHANGELOG.md has no release heading for $version."
tag="v$version"
git rev-parse --verify HEAD >/dev/null
[[ -z $(git status --porcelain --untracked-files=normal) ]] || fail 'Commit or remove pending changes before generating a release.'
bash scripts/sync_version.sh --check
head=$(git rev-parse HEAD)
name="spore-v$version-linux-x86_64"
output="$root/target/releases"
archive="$output/$name.tar.gz"
checksum="$archive.sha256"
notes_file="$output/$name.release-notes.md"
# The release notes carry the changelog entry of this version.
changes=$(awk -v version="$version" '
    $1 == "##" { if (on) exit; on = ($2 == "[" version "]" || $2 == version); next }
    on { print }' CHANGELOG.md)
changes=${changes#"${changes%%[![:space:]]*}"}

if (( publish )); then
    # Check publication prerequisites before the long build.
    command -v gh >/dev/null 2>&1 || fail 'GitHub CLI (gh) is required for --publish.'
    gh auth status --hostname github.com >/dev/null 2>&1 || fail 'Authenticate GitHub CLI with gh auth login before publishing.'
    # Use origin explicitly so GH_REPO cannot redirect publication elsewhere.
    remote=$(git config --get remote.origin.url || true)
    [[ $remote =~ ^(git@github\.com:|https://github\.com/)([^/]+/[^/]+)$ ]] || fail 'Publishing requires a GitHub origin using SSH or HTTPS.'
    repo=${BASH_REMATCH[2]%.git}
    if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then
        fail "GitHub release $tag already exists."
    fi
    [[ -n $changes ]] || fail "The CHANGELOG.md entry for $version has no content for the release notes."
fi

if (( force )); then
    if git show-ref --verify --quiet "refs/tags/$tag"; then
        git tag --delete "$tag" >/dev/null || fail "Cannot delete local tag $tag."
        printf 'Deleted local tag %s.\n' "$tag"
    fi
    for file in "$archive" "$checksum" "$notes_file"; do
        if [[ -e $file || -L $file ]]; then
            rm -f -- "$file" || fail "Cannot delete $file."
            printf 'Deleted %s.\n' "$file"
        fi
    done
fi

reuse=0
if git show-ref --verify --quiet "refs/tags/$tag"; then
    # Resume a publication whose local build already succeeded for this commit.
    if (( publish )) && [[ $(git rev-parse "$tag^{commit}") == "$head" && -f $archive && -f $checksum ]]; then
        reuse=1
    else
        fail "Tag $tag already exists."
    fi
fi

build_release() {
    [[ ! -e $archive && ! -e $checksum ]] || fail "Release output for $version already exists in $output."
    local binary source headers program dynamic
    work=$(mktemp -d "$output/.installer.XXXXXX")
    trap 'rm -rf -- "$work"' EXIT
    make build STATIC=1 PROFILE=release TARGET=x86_64-unknown-linux-musl
    mkdir -p "$work/$name/bin"
    for binary in spore-tui spore-server; do
        source="target/x86_64-unknown-linux-musl/release/$binary"
        [[ -x $source ]] || fail "Missing executable: $source"
        headers=$(readelf -h "$source")
        [[ $headers == *'Advanced Micro Devices X86-64'* ]] || fail "$source is not an x86-64 ELF executable."
        program=$(readelf -l "$source")
        dynamic=$(readelf -d "$source")
        [[ $program != *INTERP* && $dynamic != *'(NEEDED)'* ]] || fail "$source is not statically linked."
        install -m 755 "$source" "$work/$name/bin/$binary"
    done
    # Default skills and references are embedded in the binaries, not shipped as loose files.
    install -m 755 scripts/install_release.sh "$work/$name/install.sh"
    printf '%s\n' "$version" > "$work/$name/VERSION"
    cp CHANGELOG.md "$work/$name/CHANGELOG.md"
    tar -czf "$work/$name.tar.gz" -C "$work" "$name"
    (cd "$work" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
    [[ $(git rev-parse HEAD) == "$head" && -z $(git status --porcelain --untracked-files=normal) ]] \
        || fail 'The repository changed during the build. No tag was created.'
    # No force flag: a concurrent tag creation must fail rather than replace a tag.
    git tag -a "$tag" "$head" -m "Release $version"
    mv -- "$work/$name.tar.gz" "$archive"
    mv -- "$work/$name.tar.gz.sha256" "$checksum"
    printf 'Created local tag: %s\nArchive: %s\nChecksum: %s\n' "$tag" "$archive" "$checksum"
}

mkdir -p "$output"
if (( offline )); then
    printf 'warning: offline build skips the Ouro pin check. The pin may be stale.\n' >&2
    pin_note='Ouro pin was not checked because this build used --offline.'
elif (( reuse )); then
    bash scripts/check_ouro.sh --pin-only || fail 'The Ouro pin is not current. No tag or archive was created.'
    pin_note=$(ouro_pin_note)
else
    bash scripts/check_ouro.sh || fail 'The Ouro pin is not current. No tag or archive was created.'
    pin_note=$(ouro_pin_note)
fi
notes=$(printf 'Static Linux x86-64 release. Download the archive and checksum, extract the archive, then run ./install.sh.\n\n%s' "$pin_note")
if [[ -n $changes ]]; then
    notes+=$'\n\n'"$changes"
fi
printf '%s\n' "$notes" > "$notes_file"
if (( reuse )); then
    printf 'Reusing local tag %s and existing release files.\n' "$tag"
else
    build_release
fi

if (( ! publish )); then
    printf 'No tag or artifact was pushed.\n'
    exit 0
fi

# Verify the files that will be uploaded.
expected=$(awk -v file="$name.tar.gz" '$2 == file || $2 == "*" file { print $1 }' "$checksum")
[[ $expected =~ ^[0-9a-fA-F]{64}$ ]] || fail 'The release checksum entry is invalid.'
actual=$(sha256sum -- "$archive")
[[ ${actual%% *} == "${expected,,}" ]] || fail 'Release archive checksum mismatch. Publication stopped.'
# Push only this tag, without force. Git rejects a different tag already on the remote.
git push origin "refs/tags/$tag:refs/tags/$tag"
gh release create "$tag" "$archive" "$checksum" \
    --repo "$repo" --verify-tag --title "Version $version" \
    --notes "$notes"
printf 'Published %s to %s. The main branch was not pushed.\n' "$tag" "$repo"
