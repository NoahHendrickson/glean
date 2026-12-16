#!/usr/bin/env bash
# Builds, signs and publishes a Reverie release on GitHub, which running
# copies of Reverie then offer as an update.
#
# Usage:
#   scripts/release.sh notes.md                # release notes from a file
#   scripts/release.sh "Fixes audio drift."     # or as text
#
# Before running it: bump `version` in Cargo.toml (and Cargo.lock) in a pull
# request, merge it once its checks pass, and run this on the merged main.
#
# It uploads three files to the release v<version>:
#   reverie.exe           the release build
#   reverie.exe.minisig   its minisign signature, trusted comment "reverie <version>"
#   latest.json           version, notes, date, download URL, signature, SHA-256
#
# The signing key is ~/.config/rewind-release/rewind.key (unencrypted, so no
# password prompt; it keeps the app's first name, rewind). Its public key is
# built into Reverie (src/update.rs); Reverie refuses any update not signed
# with it.

set -euo pipefail

die() {
    echo "release: $*" >&2
    exit 1
}

cd "$(dirname "$0")/.."

[ $# -eq 1 ] && [ -n "$1" ] || die "usage: scripts/release.sh <notes file | \"notes text\">"

# The GitHub repository, owner/name: the one place this script names it.
repo="NoahHendrickson/reverie"
name="reverie"  # the exe, and the trusted comment Reverie accepts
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
rm -f dist/$name.exe dist/$name.exe.minisig dist/latest.json dist/notes.md
if [ -f "$1" ]; then
    cp "$1" dist/notes.md
else
    printf '%s\n' "$1" > dist/notes.md
fi

echo "release: testing"
cargo test --quiet --locked

echo "release: building Reverie $version"
cargo xwin build --release --locked --target "$target"
cp "target/$target/release/$name.exe" dist/$name.exe

echo "release: signing"
minisign -S -s "$key" -m dist/$name.exe -t "$name $version"

# Check the signature with the public key built into Reverie, so a release
# signed with the wrong key never goes out.
pubkey=$(sed -n 's/^pub const PUBLIC_KEY: &str = "\(.*\)";$/\1/p' src/update.rs)
[ -n "$pubkey" ] || die "couldn't read PUBLIC_KEY from src/update.rs"
minisign -V -P "$pubkey" -m dist/$name.exe -x dist/$name.exe.minisig >/dev/null ||
    die "the signature doesn't verify with the public key in src/update.rs"

# The download address and the signed name Reverie accepts (DOWNLOAD_PREFIX
# and SIGNED_NAME in src/update.rs).
grep -qF "\"$repo\"" src/update.rs || die "src/update.rs doesn't name the repository $repo"
grep -qF "const SIGNED_NAME: &str = \"$name\";" src/update.rs || die "src/update.rs doesn't sign as $name"

sha256=$(shasum -a 256 dist/$name.exe | cut -d ' ' -f 1)
size=$(wc -c < dist/$name.exe | tr -d ' ')
[ "$size" -le $((50 * 1024 * 1024)) ] || die "$name.exe is over 50 MB; Reverie would refuse it"

jq -n \
    --arg version "$version" \
    --rawfile notes dist/notes.md \
    --arg pub_date "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    --arg url "https://github.com/$repo/releases/download/$tag/$name.exe" \
    --rawfile signature dist/$name.exe.minisig \
    --arg sha256 "$sha256" \
    '{version: $version, notes: $notes, pub_date: $pub_date, url: $url, signature: $signature, sha256: $sha256}' \
    > dist/latest.json

echo "release: $name.exe $size bytes, SHA-256 $sha256"
echo "release: publishing $tag"
gh release create "$tag" dist/$name.exe dist/$name.exe.minisig dist/latest.json \
    --repo "$repo" \
    --target "$commit" \
    --title "Reverie $version" \
    --notes-file dist/notes.md \
    --latest

echo "release: done: https://github.com/$repo/releases/tag/$tag"
