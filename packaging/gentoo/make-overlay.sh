#!/bin/sh
# Builds the Gentoo overlay for one release: the account packages, and the
# app-admin/hostvane ebuild with CRATES and crate licenses filled in by
# pycargoebuild, plus thin Manifests so it installs with no extra step.
#
#   packaging/gentoo/make-overlay.sh <source tarball> <outdir>
#
# <source tarball> is the release's hostvane-<version>.tar.gz (a git archive
# with prefix hostvane-<version>/), byte for byte the file the release
# serves: its hash goes into the Manifest. Needs pycargoebuild and network
# access to crates.io (the crates are hashed too).
set -eu

[ $# -eq 2 ] || {
    echo "usage: $0 <hostvane-VERSION.tar.gz> <outdir>" >&2
    exit 2
}
SRC=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$2

base=$(basename "$SRC" .tar.gz)
VERSION=${base#hostvane-}
case $VERSION in
[0-9]*) ;;
*)
    echo "$0: can't read a version from $SRC" >&2
    exit 2
    ;;
esac

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
tar -C "$WORK" -xzf "$SRC"
[ -f "$WORK/$base/agent/Cargo.lock" ] || {
    echo "$0: $SRC has no $base/agent/Cargo.lock" >&2
    exit 1
}

rm -rf "$OUT"
mkdir -p "$OUT"
cp -R "$HERE/metadata" "$HERE/profiles" "$HERE/acct-group" "$HERE/acct-user" "$HERE/app-admin" "$OUT/"
pkg=$OUT/app-admin/hostvane
ebuild=$pkg/hostvane-$VERSION.ebuild
mv "$pkg/hostvane.ebuild.in" "$ebuild"
sed -i '/make-overlay.sh fills in/,/^$/d' "$ebuild"

DISTDIR=$WORK/distfiles
mkdir -p "$DISTDIR"
pycargoebuild --distdir "$DISTDIR" --input "$ebuild" --output "$ebuild.new" "$WORK/$base/agent"
mv "$ebuild.new" "$ebuild"

cp "$SRC" "$DISTDIR/"
python3 "$HERE/manifest.py" "$ebuild" "$DISTDIR" >"$pkg/Manifest"
echo "overlay for hostvane $VERSION in $OUT ($(grep -c '^DIST ' "$pkg/Manifest") distfiles)"
