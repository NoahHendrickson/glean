#!/usr/bin/env bash
# Builds, signs and publishes a glean release on GitHub, which running
# copies of glean then offer as an update.
#
# Usage:
#   scripts/release.sh notes.md                # release notes from a file
#   scripts/release.sh "Fixes audio drift."     # or as text
#
# Before running it: bump `version` in Cargo.toml, commit, and push.
#
# It uploads three files to the release v<version>:
#   glean.exe           the release build
#   glean.exe.minisig   its minisign signature, trusted comment "glean <version>"
#   latest.json         version, notes, date, download URL, signature, SHA-256
#
# The signing key is ~/.config/rewind-release/rewind.key (unencrypted, so no
# password prompt; it keeps the name from before glean was renamed). Its
# public key is built into glean (src/update.rs); glean refuses any update
# not signed with it.
#
# 0.4.0 is the bridge from rewind: copies of rewind 0.3.x install an update
# only from a URL under github.com/NoahHendrickson/rewind, signed
# "rewind <version>". So 0.4.0 is signed that way and its URL uses the old
# repo name, which GitHub redirects to the renamed repo. glean accepts both.

set -euo pipefail

die() {
    echo "release: $*" >&2
    exit 1
}

cd "$(dirname "$0")/.."

[ $# -eq 1 ] && [ -n "$1" ] || die "usage: scripts/release.sh <notes file | \"notes text\">"

repo="NoahHendrickson/glean"
key="$HOME/.config/rewind-release/rewind.key"
target="x86_64-pc-windows-msvc"

for tool in cargo cargo-xwin minisign gh jq shasum git; do
    command -v "$tool" >/dev/null || die "$tool is not installed"
done
[ -f "$key" ] || die "signing key not found at $key"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[[ "$version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
    die "Cargo.toml version \"$version\" isn't major.minor.patch"
tag="v$version"

# The bridge release (see the top of this file).
if [ "$version" = "0.4.0" ]; then
    signed_as="rewind"
    url_repo="NoahHendrickson/rewind"
else
    signed_as="glean"
    url_repo="$repo"
fi

# A clean tree, so the release is exactly the tagged commit.
[ -z "$(git status --porcelain)" ] || die "the git tree is dirty; commit or stash first"

# A new version: no tag or release for it yet, here or on GitHub.
git fetch --quiet --tags origin
git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null && die "tag $tag already exists"
[ -z "$(git ls-remote --tags origin "refs/tags/$tag")" ] || die "tag $tag already exists on GitHub"
gh release view "$tag" --repo "$repo" >/dev/null 2>&1 && die "release $tag already exists on GitHub"

# The commit must be on GitHub already, since the tag is created there.
commit=$(git rev-parse HEAD)
[ -n "$(git branch -r --contains "$commit")" ] || die "commit $commit isn't pushed yet; push first"

# Release notes: a file, or the text given.
mkdir -p dist
rm -f dist/glean.exe dist/glean.exe.minisig dist/latest.json dist/notes.md
if [ -f "$1" ]; then
    cp "$1" dist/notes.md
else
    printf '%s\n' "$1" > dist/notes.md
fi

echo "release: testing"
cargo test --quiet --locked

echo "release: building glean $version"
cargo xwin build --release --locked --target "$target"
cp "target/$target/release/glean.exe" dist/glean.exe

echo "release: signing"
minisign -S -s "$key" -m dist/glean.exe -t "$signed_as $version"

# Check the signature with the public key built into glean, so a release
# signed with the wrong key never goes out.
pubkey=$(sed -n 's/^pub const PUBLIC_KEY: &str = "\(.*\)";$/\1/p' src/update.rs)
[ -n "$pubkey" ] || die "couldn't read PUBLIC_KEY from src/update.rs"
minisign -V -P "$pubkey" -m dist/glean.exe -x dist/glean.exe.minisig >/dev/null ||
    die "the signature doesn't verify with the public key in src/update.rs"

sha256=$(shasum -a 256 dist/glean.exe | cut -d ' ' -f 1)
size=$(wc -c < dist/glean.exe | tr -d ' ')
[ "$size" -le $((50 * 1024 * 1024)) ] || die "glean.exe is over 50 MB; glean would refuse it"

jq -n \
    --arg version "$version" \
    --rawfile notes dist/notes.md \
    --arg pub_date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    --arg url "https://github.com/$url_repo/releases/download/$tag/glean.exe" \
    --rawfile signature dist/glean.exe.minisig \
    --arg sha256 "$sha256" \
    '{version: $version, notes: $notes, pub_date: $pub_date, url: $url, signature: $signature, sha256: $sha256}' \
    > dist/latest.json

echo "release: glean.exe $size bytes, SHA-256 $sha256"
echo "release: publishing $tag"
gh release create "$tag" dist/glean.exe dist/glean.exe.minisig dist/latest.json \
    --repo "$repo" \
    --target "$commit" \
    --title "glean $version" \
    --notes-file dist/notes.md \
    --latest

echo "release: done: https://github.com/$repo/releases/tag/$tag"
