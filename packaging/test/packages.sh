#!/bin/sh
# Follows a real package run with an installed agent: starts it as its own
# user, runs the command, and requires the API to show the run while it lasts
# and as the last one afterwards.
#   packages.sh <path to hostvane> <portage|apt|dnf> <command...>
# Runs as root inside a CI container. The command should take 10 s or more:
# the agent looks every 2 s.
set -eu

BIN=$1
MANAGER=$2
shift 2
CONF=/etc/hostvane/hostvane.toml
OUT=$(mktemp -d)

install -d -m 0750 -o hostvane -g hostvane /run/hostvane
install -d -m 0700 -o hostvane -g hostvane /var/lib/hostvane
su -s /bin/sh hostvane -c "exec $BIN run -c $CONF" &
agent=$!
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

# The packages part of a reading, on one line.
packages() {
    url=https://127.0.0.1:9640/v1/metrics
    auth="Authorization: Bearer $(cat /var/lib/hostvane/token)"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSk -H "$auth" "$url"
    else
        wget -qO- --no-check-certificate --header "$auth" "$url"
    fi | sed -n 's/.*"packages":\({.*}\),"clock":.*/\1/p'
}

"$@" >"$OUT/run" 2>&1 &
run=$!
while kill -0 "$run" 2>/dev/null; do
    packages >>"$OUT/seen"
    sleep 0.5
done
wait "$run" || {
    tail -n 40 "$OUT/run"
    exit 1
}
sleep 3
last=$(packages)
kill "$agent"
wait "$agent" || true

grep '"active":true' "$OUT/seen" | sed 's/"\(elapsed\|started\|eta\|remaining\)":[^,]*,//g' | uniq
echo "$last"
fail() {
    echo "packages.sh: $*" >&2
    exit 1
}
grep -q "\"manager\":\"$MANAGER\",\"active\":true" "$OUT/seen" || fail "the run was never seen"
grep '"active":true' "$OUT/seen" | grep -q '"total":[1-9]' || fail "no package count"
grep '"active":true' "$OUT/seen" | grep -q '"current":\[{"n":[1-9]' || fail "no current package"
echo "$last" | grep -q '"active":false' || fail "still active after it ended"
counts=$(echo "$last" | sed -n 's/.*"last":{"finished":[0-9.]*,"done":\([0-9]*\),"total":\([0-9]*\)}.*/\1 \2/p')
[ -n "$counts" ] && [ "${counts% *}" = "${counts#* }" ] && [ "${counts% *}" -gt 0 ] || fail "last run: done, total = '$counts'"
echo "package run followed: $MANAGER, $counts"
