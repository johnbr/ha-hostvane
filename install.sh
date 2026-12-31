#!/bin/sh
# hostvane installer. Installs or upgrades the agent binary, a `hostvane`
# service user, /etc/hostvane/hostvane.toml (only if missing) and an OpenRC or
# systemd service, starts it, and prints the pairing string for Home Assistant.
#
#   sudo ./install.sh [path/to/hostvane]        install or upgrade
#   sudo ./install.sh --uninstall [--purge]     remove; --purge also deletes the
#                                               config, token, certificate and user
#
# Run it from an extracted release archive (binary beside this script) or a
# repository checkout (pass the binary you built).
set -eu

BIN_DIR=/usr/local/bin
CONF_DIR=/etc/hostvane
STATE_DIR=/var/lib/hostvane
USER_NAME=hostvane
INTEL_DROPIN=/etc/systemd/system/hostvane.service.d/intel-gpu.conf
HERE=$(cd "$(dirname "$0")" && pwd)

die() {
    echo "install.sh: $*" >&2
    exit 1
}

[ "$(id -u)" -eq 0 ] || die "run as root (sudo ./install.sh)"

init_system() {
    if [ -d /run/systemd/system ]; then
        echo systemd
    elif command -v openrc-run >/dev/null 2>&1 && [ -d /run/openrc ]; then
        echo openrc
    else
        echo none
    fi
}

contrib() {
    f="$HERE/contrib/$1"
    [ -f "$f" ] || die "missing $f: run this from a release archive or a repository checkout"
    echo "$f"
}

ensure_user() {
    id "$USER_NAME" >/dev/null 2>&1 && return 0
    nologin=$(command -v nologin || echo /bin/false)
    if command -v useradd >/dev/null 2>&1; then
        groupadd --system "$USER_NAME" 2>/dev/null || true
        useradd --system --gid "$USER_NAME" --home-dir "$STATE_DIR" --no-create-home \
            --shell "$nologin" --comment "hostvane agent" "$USER_NAME"
    elif command -v adduser >/dev/null 2>&1; then
        addgroup -S "$USER_NAME" 2>/dev/null || true
        adduser -S -D -H -h "$STATE_DIR" -s "$nologin" -G "$USER_NAME" "$USER_NAME"
    else
        die "neither useradd nor adduser is available to create the $USER_NAME user"
    fi
}

uninstall() {
    purge=$1
    case $(init_system) in
    systemd)
        systemctl disable --now hostvane hostvane-smart.timer 2>/dev/null || true
        rm -f /etc/systemd/system/hostvane.service /etc/systemd/system/hostvane-smart.service \
            /etc/systemd/system/hostvane-smart.timer "$INTEL_DROPIN"
        rmdir "$(dirname "$INTEL_DROPIN")" 2>/dev/null || true
        systemctl daemon-reload
        ;;
    openrc)
        for s in hostvane-smart hostvane; do
            rc-service "$s" stop 2>/dev/null || true
            rc-update del "$s" default 2>/dev/null || true
            rm -f "/etc/init.d/$s"
        done
        ;;
    esac
    rm -f "$BIN_DIR/hostvane"
    for d in /usr/lib/systemd/system-sleep /usr/lib/elogind/system-sleep /lib/elogind/system-sleep /lib64/elogind/system-sleep; do
        rm -f "$d/hostvane"
    done
    rm -f /etc/avahi/services/hostvane.service
    if [ "$purge" = 1 ]; then
        rm -f /etc/conf.d/hostvane
        rm -rf "$CONF_DIR" "$STATE_DIR"
        if id "$USER_NAME" >/dev/null 2>&1; then
            userdel "$USER_NAME" 2>/dev/null || deluser "$USER_NAME" 2>/dev/null || true
        fi
        echo "hostvane removed, with its configuration, token and certificate."
    else
        echo "hostvane removed. $CONF_DIR and $STATE_DIR were kept (--purge removes them)."
    fi
}

case "${1:-}" in
--uninstall)
    if [ "${2:-}" = --purge ]; then uninstall 1; else uninstall 0; fi
    exit 0
    ;;
-h | --help)
    sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
esac

BIN=${1:-$HERE/hostvane}
[ -f "$BIN" ] || die "no agent binary at $BIN (pass its path)"
"$BIN" version >/dev/null 2>&1 || die "$BIN does not run on this machine (wrong architecture or C library?)"

ensure_user
install -d -m 0755 "$BIN_DIR"
install -m 0755 "$BIN" "$BIN_DIR/hostvane.new"
mv -f "$BIN_DIR/hostvane.new" "$BIN_DIR/hostvane"

install -d -m 0755 "$CONF_DIR"
if [ ! -f "$CONF_DIR/hostvane.toml" ]; then
    install -m 0644 "$(contrib hostvane.toml)" "$CONF_DIR/hostvane.toml"
fi
"$BIN_DIR/hostvane" check -c "$CONF_DIR/hostvane.toml" >/dev/null || die "$CONF_DIR/hostvane.toml is not valid"
install -d -m 0700 -o "$USER_NAME" -g "$USER_NAME" "$STATE_DIR"

# Intel GPU: opening its counters takes a capability, which the agent gives up
# as soon as it has. "[gpu] enabled = false" in hostvane.toml leaves it out.
caps=$("$BIN_DIR/hostvane" caps -c "$CONF_DIR/hostvane.toml")
if [ "$(init_system)" = systemd ]; then
    if [ -n "$caps" ]; then
        install -d -m 0755 "$(dirname "$INTEL_DROPIN")"
        install -m 0644 "$(contrib systemd/intel-gpu.conf)" "$INTEL_DROPIN"
    else
        rm -f "$INTEL_DROPIN"
    fi
elif [ -n "$caps" ]; then
    if setcap "$caps=p" "$BIN_DIR/hostvane" 2>/dev/null; then
        echo "Gave the agent $caps, to open the Intel GPU's counters as it starts."
    else
        echo "No Intel GPU readings: setcap (from libcap) is missing, or can't mark files in $BIN_DIR."
    fi
fi

case $(init_system) in
systemd)
    install -m 0644 "$(contrib systemd/hostvane.service)" /etc/systemd/system/hostvane.service
    # Disk health: smartctl needs root, so a timer runs it, not the agent.
    install -m 0644 "$(contrib systemd/hostvane-smart.service)" /etc/systemd/system/hostvane-smart.service
    install -m 0644 "$(contrib systemd/hostvane-smart.timer)" /etc/systemd/system/hostvane-smart.timer
    systemctl daemon-reload
    systemctl enable hostvane >/dev/null
    systemctl restart hostvane
    systemctl enable --now hostvane-smart.timer >/dev/null
    ;;
openrc)
    install -m 0755 "$(contrib openrc/hostvane.initd)" /etc/init.d/hostvane
    [ -f /etc/conf.d/hostvane ] || install -m 0644 "$(contrib openrc/hostvane.confd)" /etc/conf.d/hostvane
    rc-update add hostvane default >/dev/null
    rc-service hostvane restart
    # Disk health: smartctl needs root, so its own small service runs it.
    install -m 0755 "$(contrib openrc/hostvane-smart.initd)" /etc/init.d/hostvane-smart
    rc-update add hostvane-smart default >/dev/null
    rc-service hostvane-smart restart
    ;;
none)
    echo "No systemd or OpenRC found: start '$BIN_DIR/hostvane run' as the $USER_NAME user yourself."
    exit 0
    ;;
esac

# The sleep hook, so a suspend shows as "asleep" in HA rather than "offline".
# elogind and systemd each read one directory; install into those present.
for d in /usr/lib/systemd/system-sleep /usr/lib/elogind/system-sleep /lib/elogind/system-sleep /lib64/elogind/system-sleep; do
    if [ -d "$d" ]; then
        install -m 0755 "$(contrib sleep/hostvane)" "$d/hostvane"
        hook_installed=1
    fi
done
if [ -z "${hook_installed:-}" ] && [ -d /run/systemd/system ]; then
    install -d -m 0755 /usr/lib/systemd/system-sleep
    install -m 0755 "$(contrib sleep/hostvane)" /usr/lib/systemd/system-sleep/hostvane
fi

# GPU readings: nvidia-smi needs the group that owns /dev/nvidiactl
# (usually video).
if [ -e /dev/nvidiactl ]; then
    gpu_group=$(stat -c %G /dev/nvidiactl)
    if [ "$gpu_group" != root ] && ! id -nG "$USER_NAME" | tr ' ' '\n' | grep -qx "$gpu_group"; then
        if command -v usermod >/dev/null 2>&1; then
            usermod -a -G "$gpu_group" "$USER_NAME"
        else
            addgroup "$USER_NAME" "$gpu_group"
        fi
        group_restart=1
    fi
fi

# Package progress: portage's log is for its own group only. "[packages]
# enabled = false" in hostvane.toml leaves the agent out of it.
for group in $("$BIN_DIR/hostvane" groups -c "$CONF_DIR/hostvane.toml" 2>/dev/null); do
    if ! id -nG "$USER_NAME" | tr ' ' '\n' | grep -qx "$group"; then
        if command -v usermod >/dev/null 2>&1; then
            usermod -a -G "$group" "$USER_NAME"
        else
            addgroup "$USER_NAME" "$group"
        fi
        echo "Added $USER_NAME to the $group group, to read the package manager's log."
        group_restart=1
    fi
done

# Discovery: announce the agent over mDNS where avahi is installed.
if [ -d /etc/avahi/services ]; then
    port=$("$BIN_DIR/hostvane" port -c "$CONF_DIR/hostvane.toml" 2>/dev/null || echo 9640)
    host_id=$("$BIN_DIR/hostvane" id -c "$CONF_DIR/hostvane.toml" 2>/dev/null || true)
    if [ -n "$host_id" ]; then
        sed -e "s/@PORT@/$port/" -e "s/@HOST_ID@/$host_id/" "$(contrib avahi/hostvane.service)" \
            >/etc/avahi/services/hostvane.service
        chmod 0644 /etc/avahi/services/hostvane.service
    fi
fi

if [ -n "${group_restart:-}" ]; then
    case $(init_system) in
    systemd) systemctl restart hostvane ;;
    openrc) rc-service hostvane restart ;;
    esac
fi

if ! command -v smartctl >/dev/null 2>&1; then
    echo "Disk health (SMART) needs smartctl: install smartmontools to get it."
fi

i=0
while [ ! -s "$STATE_DIR/token" ] && [ $i -lt 20 ]; do
    sleep 0.5
    i=$((i + 1))
done
echo
echo "hostvane $("$BIN_DIR/hostvane" version | cut -d' ' -f2) is running."
echo "In Home Assistant, add the hostvane integration and paste this pairing string."
echo "Treat it like a password: it carries the API token."
echo
"$BIN_DIR/hostvane" pair -c "$CONF_DIR/hostvane.toml" || echo "(run 'sudo hostvane pair' once the service has started)"
