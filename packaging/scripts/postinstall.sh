#!/bin/sh
# hostvane package post-install: the .deb postinst and the .rpm %post.
#   .deb: $1 = configure, $2 = the version being upgraded from (empty on a first install)
#   .rpm: $1 = 1 on a first install, 2 or more on an upgrade
#
# A Debian package starts its service on install; a Red Hat one leaves that to
# the administrator. Upgrades restart a running agent in both.
set -u

USER_NAME=hostvane
STATE_DIR=/var/lib/hostvane
CONF=/etc/hostvane/hostvane.toml

case "${1:-}" in
configure)
    format=deb
    if [ -z "${2:-}" ]; then first=1; else first=0; fi
    ;;
1)
    format=rpm
    first=1
    ;;
[0-9]*)
    format=rpm
    first=0
    ;;
*)
    # abort-upgrade, abort-remove and the like: nothing to do.
    exit 0
    ;;
esac

if ! id "$USER_NAME" >/dev/null 2>&1; then
    nologin=$(command -v nologin || echo /bin/false)
    getent group "$USER_NAME" >/dev/null 2>&1 || groupadd --system "$USER_NAME"
    useradd --system --gid "$USER_NAME" --home-dir "$STATE_DIR" --no-create-home \
        --shell "$nologin" --comment "hostvane agent" "$USER_NAME"
fi
install -d -m 0700 -o "$USER_NAME" -g "$USER_NAME" "$STATE_DIR"

# GPU readings: nvidia-smi needs the group that owns /dev/nvidiactl.
if [ -e /dev/nvidiactl ]; then
    gpu_group=$(stat -c %G /dev/nvidiactl)
    if [ "$gpu_group" != root ] && ! id -nG "$USER_NAME" | tr ' ' '\n' | grep -qx "$gpu_group"; then
        usermod -a -G "$gpu_group" "$USER_NAME" || true
    fi
fi

# Intel GPU: opening its counters takes a capability, which the agent gives up
# as soon as it has. "[gpu] enabled = false" in hostvane.toml leaves it out.
dropin=/etc/systemd/system/hostvane.service.d/intel-gpu.conf
if [ -n "$(/usr/bin/hostvane caps -c "$CONF" 2>/dev/null)" ]; then
    install -d -m 0755 "$(dirname "$dropin")"
    install -m 0644 /usr/share/hostvane/systemd-intel-gpu.conf "$dropin"
else
    rm -f "$dropin"
fi

if ! /usr/bin/hostvane check -c "$CONF" >/dev/null 2>&1; then
    echo "hostvane: $CONF is not valid; run 'hostvane check -c $CONF' to see why." >&2
fi

# Discovery: announce the agent over mDNS where avahi is installed.
if [ -d /etc/avahi/services ]; then
    port=$(/usr/bin/hostvane port -c "$CONF" 2>/dev/null || echo 9640)
    host_id=$(/usr/bin/hostvane id -c "$CONF" 2>/dev/null || true)
    if [ -n "$host_id" ]; then
        sed -e "s/@PORT@/$port/" -e "s/@HOST_ID@/$host_id/" /usr/share/hostvane/avahi-hostvane.service \
            >/etc/avahi/services/hostvane.service
        chmod 0644 /etc/avahi/services/hostvane.service
    fi
fi

if [ ! -d /run/systemd/system ]; then
    echo "hostvane: systemd is not running; start '/usr/bin/hostvane run' as the $USER_NAME user yourself."
    exit 0
fi

systemctl daemon-reload || true
if [ "$first" = 1 ]; then
    if [ "$format" = deb ]; then
        systemctl enable --now hostvane.service hostvane-smart.timer || true
        echo "hostvane is running. In Home Assistant, add the hostvane integration and paste"
        echo "the pairing string that 'sudo hostvane pair' prints (it carries the API token)."
    else
        echo "Start hostvane with 'sudo systemctl enable --now hostvane hostvane-smart.timer'. Then, in Home Assistant,"
        echo "add the hostvane integration and paste the pairing string that 'sudo hostvane pair'"
        echo "prints (it carries the API token)."
    fi
else
    systemctl try-restart hostvane.service || true
    # Upgrades from before the disk-health timer existed: turn it on where
    # the agent itself is enabled.
    if systemctl is-enabled --quiet hostvane.service 2>/dev/null; then
        systemctl enable --now hostvane-smart.timer >/dev/null 2>&1 || true
    fi
fi
exit 0
