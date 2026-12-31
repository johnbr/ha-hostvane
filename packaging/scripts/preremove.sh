#!/bin/sh
# hostvane package pre-remove: the .deb prerm and the .rpm %preun.
#   .deb: $1 = remove on removal; upgrade, deconfigure or failed-upgrade otherwise
#   .rpm: $1 = 0 on removal, 1 or more when an upgrade replaces this package
# Only a real removal stops the agent; an upgrade restarts it in postinstall.
set -u

case "${1:-}" in
remove | 0) ;;
*) exit 0 ;;
esac

if [ -d /run/systemd/system ]; then
    systemctl disable --now hostvane-smart.timer hostvane.service >/dev/null 2>&1 || true
fi
rm -f /etc/avahi/services/hostvane.service /etc/systemd/system/hostvane.service.d/intel-gpu.conf
rmdir /etc/systemd/system/hostvane.service.d 2>/dev/null || true
exit 0
