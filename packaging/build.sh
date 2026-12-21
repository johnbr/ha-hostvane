#!/bin/sh
# Builds the release archive, .deb and .rpm for one architecture from an
# agent binary that is already built (CI builds a static musl one).
#
#   packaging/build.sh <x86_64|aarch64> <path/to/hostvane> <outdir>
#
# Needs nfpm on PATH (or NFPM=/path/to/nfpm). The version comes from
# agent/Cargo.toml. Run it from anywhere; paths resolve against the repo.
set -eu

[ $# -eq 3 ] || {
    echo "usage: $0 <x86_64|aarch64> <binary> <outdir>" >&2
    exit 2
}
ARCH=$1
BIN=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
mkdir -p "$3"
OUT=$(cd "$3" && pwd)
REPO=$(cd "$(dirname "$0")/.." && pwd)
NFPM=${NFPM:-nfpm}

case $ARCH in
x86_64) PKG_ARCH=amd64 ;;
aarch64) PKG_ARCH=arm64 ;;
*)
    echo "$0: unknown architecture $ARCH" >&2
    exit 2
    ;;
esac
VERSION=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO/agent/Cargo.toml" | head -1)
[ -n "$VERSION" ] || {
    echo "$0: no version in agent/Cargo.toml" >&2
    exit 1
}
"$BIN" version | grep -qx "hostvane $VERSION" || {
    echo "$0: $BIN does not report version $VERSION" >&2
    exit 1
}

# Reproducible archives: fixed owner, order and time (the last commit's).
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$REPO" log -1 --format=%ct 2>/dev/null || date +%s)}
export SOURCE_DATE_EPOCH

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# 1. The release archive: binary + install.sh + contrib, installed to
#    /usr/local/bin by install.sh.
name=hostvane-$VERSION-$ARCH-linux
mkdir -p "$WORK/$name"
install -m 0755 "$BIN" "$WORK/$name/hostvane"
install -m 0755 "$REPO/install.sh" "$WORK/$name/install.sh"
cp -R "$REPO/contrib" "$WORK/$name/contrib"
install -m 0644 "$REPO/LICENSE" "$REPO/README.md" "$WORK/$name/"
tar -C "$WORK" --sort=name --owner=0 --group=0 --numeric-owner \
    --mtime="@$SOURCE_DATE_EPOCH" -czf "$OUT/$name.tar.gz" "$name"

# 2. Packages: the same files, with the binary in /usr/bin.
STAGE=$WORK/stage
mkdir -p "$STAGE"
install -m 0755 "$BIN" "$STAGE/hostvane"
sed 's:/usr/local/bin/hostvane:/usr/bin/hostvane:g' "$REPO/contrib/systemd/hostvane.service" >"$STAGE/hostvane.service"
sed 's:/usr/local/bin/hostvane:/usr/bin/hostvane:g' "$REPO/contrib/systemd/hostvane-smart.service" >"$STAGE/hostvane-smart.service"
sed 's:/usr/local/bin/hostvane:/usr/bin/hostvane:g' "$REPO/contrib/sleep/hostvane" >"$STAGE/sleep-hook"
if grep -q /usr/local/bin "$STAGE/hostvane.service" "$STAGE/hostvane-smart.service" "$STAGE/sleep-hook"; then
    echo "$0: /usr/local/bin left in a packaged file" >&2
    exit 1
fi
# nfpm expands variables in some fields but not in file paths: fill them in.
sed -e "s|\${STAGE}|$STAGE|g" -e "s|\${PKG_ARCH}|$PKG_ARCH|g" -e "s|\${VERSION}|$VERSION|g" \
    "$REPO/packaging/nfpm.yaml" >"$WORK/nfpm.yaml"
cd "$REPO"
for fmt in deb rpm; do
    "$NFPM" package --config "$WORK/nfpm.yaml" --packager "$fmt" --target "$OUT/"
done
ls -l "$OUT"
