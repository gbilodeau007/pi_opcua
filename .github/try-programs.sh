#!/bin/bash
# Tries the server and the client of one download together, on this computer:
#   bash try-programs.sh FOLDER VERSION
# FOLDER is the unpacked download. RUN=wine runs Windows programs on Linux. TIMEOUT_MS is for
# slow (emulated) computers.
set -u
folder=$(cd "$1" && pwd) version=$2
exe=""; [ -e "$folder/pi_opcua_server" ] || exe=.exe
port=${PORT:-48440}
export PI_OPCUA_URL=opc.tcp://127.0.0.1:$port/
work=$(mktemp -d)
server=""
trap '[ -z "$server" ] || kill -KILL $server 2>/dev/null; rm -rf "$work"' EXIT
cd "$work"

pass() { echo "PASS $*"; }
fail() { echo "::error::$*"; echo "--- client"; tail -40 out; echo "--- server"; tail -20 server.log; exit 1; }
client() { ${RUN:-} "$folder/pi_opcua_client$exe" --timeout-ms "${TIMEOUT_MS:-5000}" "$@"; }
start() {
    ${RUN:-} "$folder/pi_opcua_server$exe" -c "$folder/pi_opcua_server.toml" --host 127.0.0.1 -p "$port" >> server.log 2>&1 &
    server=$!
    for _ in $(seq 60); do client endpoints > out 2>&1 && return 0; sleep 0.5; done
    fail "The server does not answer"
}
crash() { kill -KILL $server; wait $server 2>/dev/null; server=""; }

for p in server client; do
    ${RUN:-} "$folder/pi_opcua_$p$exe" --version > out 2>&1
    grep -qF "$version" out || fail "$p: not version $version"
done
pass "both programs are version $version"

start
[ "$(grep -c 'logins:' out)" = 7 ] || fail "Not all 7 endpoints"
pass "server with the example configuration: 7 endpoints"

client test --write > out 2>&1 || fail "Communication test"
pass "communication test: $(grep Result out | tr -d '\r')"
for policy in Basic256Sha256 Aes128Sha256RsaOaep Aes256Sha256RsaPss; do
    client -s encrypt --policy $policy --user operator --password plc123 test --write > out 2>&1 || fail "Encrypted test ($policy)"
    pass "the same encrypted with a login, $policy: $(grep Result out | tr -d '\r')"
done
client -s encrypt --user operator --password wrong read Commands.Mode > out 2>&1 && fail "A wrong password is accepted"
grep -q BadIdentityTokenRejected out || fail "A wrong password gives another error"
pass "a wrong password is refused"

# The server crashes under two connected clients, and comes back
client monitor Simulation.Counter -i 500 --seconds 25 > monitor.log 2>&1 & m=$!
client -s encrypt poll Simulation.Counter -i 1000 -c 25 > poll.log 2>&1 & p=$!
sleep 6; crash; sleep 3; start
for c in "monitor $m" "poll $p"; do
    set -- $c
    wait "$2"; code=$?
    cp "$1.log" out
    [ $code = 0 ] || fail "$1 after a restart: exit code $code"
    grep -q 'CONNECTION LOST' out || fail "$1 does not report the lost connection"
    sed '1,/CONNECTED AGAIN/d' out | grep -q 'Simulation.Counter' || fail "$1 gets no values after the restart"
    pass "$1 carries on after a restart: $(grep '^Connection lost' out | tr -d '\r')"
done

# It does not come back
client poll Simulation.Counter -i 1000 -c 10 > out 2>&1 & p=$!
sleep 4; crash
wait $p && fail "poll without a server ends as if all went well"
grep -q 'stopped without a connection' out || fail "poll without a server: another error"
pass "poll ends with an error when the server stays away"
