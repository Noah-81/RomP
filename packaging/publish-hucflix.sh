#!/usr/bin/env bash
# Publish a signed Hucflix release hucflix-test-N on Noah-81/Rompagnons, under the
# Rompagnons-* names only (the updater looks for no other name), plus the Windows installer.
# Each file gets its .sha512 and its Ed25519 .sig: 9 files on the release. Release notes come
# from the file named by $NOTES (Markdown).
#
# Usage: packaging/publish-hucflix.sh <N> <commit-sha> <folder>
#   <folder> holds the romp-Windows and romp-Linux artifacts downloaded from a
#   `gh workflow run build.yml -R Noah-81/Rompagnons -f version=nightly -f hucflix_build=<N>`
#   run; build with version=nightly so the files are named *-nightly-*, and with
#   hucflix_build=<N> so the app accepts the hucflix-test-N channel.
#
# The private key is only passed to the openssl commands below; it is never read,
# displayed, copied or moved.
set -euo pipefail

N=$1
SHA=$2
SRC=$3
# Resolve the source folder to an absolute path now: a relative one would point nowhere after
# the cd into $WORK below.
SRC=$(cd "$SRC" && pwd)
TAG="hucflix-test-$N"
KEY=~/.config/hucflix-signature/ed25519.pem
PUB=~/.config/hucflix-signature/ed25519.pub.pem

ZIP=$(find "$SRC" -name 'Rompagnons-nightly-windows-x86_64.zip' | head -n 1)
IMG=$(find "$SRC" -name 'Rompagnons-nightly-x86_64.AppImage' | head -n 1)
SETUP=$(find "$SRC" -name 'Rompagnons-Setup-x86_64.exe' | head -n 1)
test -n "$ZIP" && test -n "$IMG" && test -n "$SETUP"

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"

cp "$ZIP" Rompagnons-nightly-windows-x86_64.zip
cp "$IMG" Rompagnons-nightly-x86_64.AppImage
cp "$SETUP" Rompagnons-Setup-x86_64.exe

for f in Rompagnons-nightly-windows-x86_64.zip Rompagnons-nightly-x86_64.AppImage \
         Rompagnons-Setup-x86_64.exe; do
  sha512sum "$f" > "$f.sha512"
  openssl pkeyutl -sign -rawin -inkey "$KEY" -in "$f" -out "$f.sig"
  test "$(stat -c %s "$f.sig")" = 64
  openssl pkeyutl -verify -rawin -pubin -inkey "$PUB" -in "$f" -sigfile "$f.sig"
done

gh release create "$TAG" -R Noah-81/Rompagnons --target "$SHA" --latest \
  --title "Rompagnons · Version de test $N" --notes-file "${NOTES:?NOTES must name the release notes file}" \
  Rompagnons-nightly-windows-x86_64.zip Rompagnons-nightly-windows-x86_64.zip.sha512 \
  Rompagnons-nightly-windows-x86_64.zip.sig Rompagnons-nightly-x86_64.AppImage \
  Rompagnons-nightly-x86_64.AppImage.sha512 Rompagnons-nightly-x86_64.AppImage.sig \
  Rompagnons-Setup-x86_64.exe Rompagnons-Setup-x86_64.exe.sha512 \
  Rompagnons-Setup-x86_64.exe.sig
