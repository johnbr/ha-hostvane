#!/bin/sh
# hostvane package post-remove: the .deb postrm and the .rpm %postun.
#   .deb: $1 = remove, purge, upgrade, ...  (purge also deletes the token,
#         certificate, configuration and the hostvane user)
#   .rpm: $1 = 0 on removal, 1 or more on an upgrade
# An .rpm removal keeps /var/lib/hostvane and the user, so a reinstall pairs
# with Home Assistant as before; delete them by hand to start over.
set -u

if [ "${1:-}" = purge ]; then
    rm -rf /etc/hostvane /var/lib/hostvane
    if id hostvane >/dev/null 2>&1; then
        userdel hostvane >/dev/null 2>&1 || true
    fi
    if getent group hostvane >/dev/null 2>&1; then
        groupdel hostvane >/dev/null 2>&1 || true
    fi
fi

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
fi
exit 0
