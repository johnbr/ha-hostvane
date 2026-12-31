#!/bin/bash
# Runs as root inside a fresh Gentoo stage3 container: generates the overlay
# from the release's source tarball (pycargoebuild needs portage, so this
# can't run on the Ubuntu runner), packs it into <outdir>, then emerges
# app-admin/hostvane from it with the crate's tests and checks the result.
#   test-gentoo.sh <source tarball> <outdir>
set -euxo pipefail

SRC=$1
OUT=$2
HERE=$(cd "$(dirname "$0")" && pwd)
base=$(basename "$SRC" .tar.gz)

emerge-webrsync -q
# Docker gives the container none of the namespaces portage's sandboxes use.
cat >>/etc/portage/make.conf <<'EOF'
FEATURES="${FEATURES} -sandbox -usersandbox -ipc-sandbox -network-sandbox -pid-sandbox -mount-sandbox"
EOF
emerge --quiet-build --oneshot app-portage/pycargoebuild dev-lang/rust-bin

overlay=/var/db/repos/hostvane
"$HERE/../gentoo/make-overlay.sh" "$SRC" "$overlay"
tar -C "$overlay" --sort=name --owner=0 --group=0 --numeric-owner -czf "$OUT/$base-gentoo-overlay.tar.gz" .
cat "$overlay"/app-admin/hostvane/hostvane-*.ebuild

mkdir -p /etc/portage/repos.conf /etc/portage/package.accept_keywords
printf '[hostvane]\nlocation = %s\n' "$overlay" >/etc/portage/repos.conf/hostvane.conf
printf '*/*::hostvane ~amd64 ~arm64\n' >/etc/portage/package.accept_keywords/hostvane
# The release doesn't exist yet when a pull request runs this: hand portage
# the source tarball the Manifest was made from.
cp "$SRC" /var/cache/distfiles/

FEATURES="test" emerge --verbose --quiet-build app-admin/hostvane 2>&1 | tee /tmp/emerge.log
if grep -n 'QA Notice' /tmp/emerge.log; then
    echo "portage raised QA notices" >&2
    exit 1
fi

ids=$(id hostvane)
grep -q '(video)' <<<"$ids"
grep -q '(portage)' <<<"$ids"
grep -q 'HOSTVANE_BINARY:=/usr/bin/hostvane' /etc/init.d/hostvane
grep -q 'HOSTVANE_BINARY:=/usr/bin/hostvane' /etc/init.d/hostvane-smart
grep -q 'ExecStart=/usr/bin/hostvane smart' /usr/lib/systemd/system/hostvane-smart.service
grep -q /usr/bin/hostvane /usr/lib/elogind/system-sleep/hostvane
grep -q 'ExecStart=/usr/bin/hostvane run' /usr/lib/systemd/system/hostvane.service
test -f /etc/hostvane/hostvane.toml
test -f /usr/share/hostvane/systemd-intel-gpu.conf

bash "$HERE/smoke.sh" /usr/bin/hostvane
# A real emerge, seen from the API: emerge.log is for the portage group only.
bash "$HERE/packages.sh" /usr/bin/hostvane portage emerge --oneshot --quiet-build sys-apps/which app-arch/gzip
# Its output carries the throwaway token: keep it out of the public log.
emerge --config app-admin/hostvane >/dev/null
emerge --unmerge app-admin/hostvane
test ! -e /usr/bin/hostvane
echo "gentoo overlay checks passed"
