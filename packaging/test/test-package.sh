#!/bin/sh
# Installs a built .deb or .rpm in a fresh distribution container and checks
# install, upgrade (reinstall), the agent itself and removal.
#   test-package.sh <dist dir>      (run as root inside the container)
# The dist dir holds the packages and archive for this machine's architecture.
set -eux

DIST=$1
HERE=$(cd "$(dirname "$0")" && pwd)

if command -v dpkg >/dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq curl >/dev/null
    set -- "$DIST"/hostvane_*.deb
    deb=$1
    dpkg -i "$deb"
    dpkg -i "$deb" # an upgrade in place: postinst runs with the old version
else
    # Fedora's container image has no su, which smoke.sh runs the agent with.
    command -v su >/dev/null 2>&1 || dnf install -y -q util-linux >/dev/null
    set -- "$DIST"/hostvane-*.rpm
    rpm=$1
    rpm -i "$rpm"
    rpm -Uvh --replacepkgs "$rpm"
fi

id hostvane
test -f /etc/hostvane/hostvane.toml
test -x /usr/lib/systemd/system-sleep/hostvane
grep -q 'ExecStart=/usr/bin/hostvane run' /usr/lib/systemd/system/hostvane.service
grep -q 'ExecStart=/usr/bin/hostvane smart' /usr/lib/systemd/system/hostvane-smart.service
grep -q 'OnUnitActiveSec=' /usr/lib/systemd/system/hostvane-smart.timer
grep -q /usr/bin/hostvane /usr/lib/systemd/system-sleep/hostvane
test "$(stat -c %U:%a /var/lib/hostvane)" = hostvane:700
# The capability for an Intel GPU's counters goes only where there is one.
test -f /usr/share/hostvane/systemd-intel-gpu.conf
dropin=/etc/systemd/system/hostvane.service.d/intel-gpu.conf
if [ -e /sys/bus/event_source/devices/i915 ]; then test -f "$dropin"; else test ! -e "$dropin"; fi

sh "$HERE/smoke.sh" /usr/bin/hostvane

# A real run of this distribution's package manager, seen from the API.
if command -v dpkg >/dev/null 2>&1; then
    sh "$HERE/packages.sh" /usr/bin/hostvane apt apt-get install -y git gcc vim
else
    sh "$HERE/packages.sh" /usr/bin/hostvane dnf dnf install -y git gcc-c++ vim-enhanced
fi

if command -v dpkg >/dev/null 2>&1; then
    dpkg --purge hostvane
    if id hostvane; then
        echo "purge left the hostvane user" >&2
        exit 1
    fi
    test ! -e /etc/hostvane
else
    rpm -e hostvane
fi
test ! -e /usr/bin/hostvane
test ! -e /usr/lib/systemd/system/hostvane.service
test ! -e /usr/lib/systemd/system/hostvane-smart.timer
test ! -e /etc/systemd/system/hostvane.service.d

# The release archive and install.sh, with no init system: installs to
# /usr/local/bin and says how to start the agent by hand.
rm -rf /var/lib/hostvane
work=$(mktemp -d)
set -- "$DIST"/hostvane-*-linux.tar.gz
tar -C "$work" -xzf "$1"
set -- "$work"/hostvane-*/install.sh
installer=$1
"$installer" | tee "$work/out"
grep -q 'start .*/usr/local/bin/hostvane run' "$work/out"
sh "$HERE/smoke.sh" /usr/local/bin/hostvane
"$installer" --uninstall --purge
test ! -e /usr/local/bin/hostvane
echo "all package checks passed"
