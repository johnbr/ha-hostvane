#!/bin/sh
# Shared smoke test: start an installed agent as its own user, wait for its
# token, check that it answers over TLS and prints a pairing string, stop it.
#   smoke.sh <path to hostvane> [user]
# Runs as root inside a CI container, where no init system is running.
set -eux

BIN=$1
USER_NAME=${2:-hostvane}
CONF=/etc/hostvane/hostvane.toml

"$BIN" version
"$BIN" check -c "$CONF"
install -d -m 0750 -o "$USER_NAME" -g "$USER_NAME" /run/hostvane
install -d -m 0700 -o "$USER_NAME" -g "$USER_NAME" /var/lib/hostvane

# The root SMART helper writes a report whether or not smartctl is there
# (without it, the report says so) and the agent's user can read it.
"$BIN" smart -c "$CONF"
su -s /bin/sh "$USER_NAME" -c "test -r /var/lib/hostvane/smart.json"

su -s /bin/sh "$USER_NAME" -c "exec $BIN run -c $CONF" &
pid=$!
i=0
until [ -s /var/lib/hostvane/token ]; do
    i=$((i + 1))
    [ $i -lt 60 ] || {
        echo "no token after 30 s" >&2
        exit 1
    }
    sleep 0.5
done
sleep 1

if command -v curl >/dev/null 2>&1; then
    curl -fsSk https://127.0.0.1:9640/v1/health
else
    wget -qO- --no-check-certificate https://127.0.0.1:9640/v1/health
fi
echo
"$BIN" pair -c "$CONF" | grep -q '^hostvane://'
kill "$pid"
wait "$pid" || true
