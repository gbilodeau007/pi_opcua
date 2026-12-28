#!/bin/bash
# Tries the Raspberry Pi server with the Windows client, on Windows, in Git's bash:
#   QEMU=qemu-system-aarch64.exe bash pi-and-windows.sh CARD-FOLDER CLIENT-FOLDER ADDRESS arm64|armhf
# CARD-FOLDER comes from pi-card.sh, ADDRESS is this computer's in the network, and the last one is
# what the card's system must be (64 or 32 bit). The Raspberry Pi
# is a whole virtual computer with an emulated ARM processor, behind QEMU's own router, which
# passes port 4840 of this computer on to it. It isn't a real Pi: no Pi hardware, Debian's kernel.
set -u
card=$1 client=$(cd "$2" && pwd)/pi_opcua_client.exe url=opc.tcp://$3:4840/ system=$4
cd "$card"
pi=""
starts=0
# The emulated processor is slow
patience=15000

step() { echo; echo "== $*"; }
pass() { echo "PASS $*"; }
fail() {
    echo "::error::$*"
    for f in out monitor.log poll.log; do [ ! -e $f ] || { echo "--- $f"; tail -30 $f; }; done
    echo "--- Raspberry Pi"; tail -60 "start-$starts.log" | tr -d '\r'
    exit 1
}
power_on() {
    starts=$((starts + 1))
    # Git's bash must not take /dev/vda2 for a file of Windows
    MSYS2_ARG_CONV_EXCL='*' "$QEMU" -M virt -accel tcg,thread=multi -cpu cortex-a72 -smp 4 -m 2048 \
        -kernel kernel -initrd initrd \
        -append "root=/dev/vda2 rw rootwait net.ifnames=0 console=ttyAMA0" \
        -drive file=card.qcow2,if=none,id=card -device virtio-blk-pci,drive=card -device virtio-rng-pci \
        -netdev user,id=net,hostfwd=tcp:0.0.0.0:4840-:4840 -device virtio-net-pci,netdev=net,id=lan \
        -display none -serial "file:start-$starts.log" -monitor tcp:127.0.0.1:4555,server=on,wait=off &
    pi=$!
}
power_cut() { [ -z "$pi" ] || { kill -KILL $pi; wait $pi 2>/dev/null; pi=""; }; }
trap power_cut EXIT
cable() { # cable on|off
    exec 3<>/dev/tcp/127.0.0.1/4555 || fail "The virtual computer has no controls"
    echo "set_link lan $1" >&3
    sleep 1
    exec 3>&-
}
client() { "$client" -u "$url" --timeout-ms $patience "$@"; }
server_answers() {
    begin=$SECONDS
    until client endpoints > out 2>&1; do
        [ $((SECONDS - begin)) -lt 600 ] && kill -0 $pi 2>/dev/null || fail "The server does not answer"
        sleep 3
    done
    echo "The server answers $((SECONDS - begin)) s after power-on"
}
# two_clients SECONDS: both stay connected while something happens to the server
two_clients() {
    client monitor Simulation.Counter -i 500 --seconds "$1" > monitor.log 2>&1 & m=$!
    client -s encrypt poll Simulation.Counter -i 1000 -c "$1" > poll.log 2>&1 & p=$!
    sleep 10
    grep -q 'Simulation.Counter' monitor.log && grep -q 'Simulation.Counter' poll.log || fail "No values before the trouble"
}
both_carry_on() { # both_carry_on AFTER-WHAT
    for c in "monitor $m" "poll $p"; do
        set -- "$1" $c
        wait "$3"; code=$?
        [ $code = 0 ] || fail "$2 after $1: exit code $code"
        grep -q 'CONNECTION LOST' "$2.log" || fail "$2 does not report the lost connection after $1"
        sed '1,/CONNECTED AGAIN/d' "$2.log" | grep -q Simulation.Counter || fail "$2 gets no values after $1"
        grep -E 'CONNECTION LOST|not back yet|CONNECTED AGAIN' "$2.log" | cut -c1-160 | sed 's/^/     /'
        pass "$2 carries on after $1: $(grep '^Connection lost' "$2.log" | tr -d '\r')"
    done
}

step "Start the Raspberry Pi"
power_on
server_answers
grep -aoE 'THIS IS .*' start-1.log | tr -d '\r' | head -1
grep -aq "THIS IS .*, $system, kernel" start-1.log || fail "The server does not run in Raspberry Pi OS ($system)"
[ "$(grep -c 'logins:' out)" = 7 ] || fail "Not all 7 endpoints"
pass "7 endpoints at $url"

step "Windows client"
client test --write > out 2>&1 || fail "Communication test"
pass "communication test: $(grep Result out | tr -d '\r')"
grep 'round trip' out
for policy in Basic256Sha256 Aes128Sha256RsaOaep Aes256Sha256RsaPss; do
    client -s encrypt --policy $policy --user operator --password plc123 test --write > out 2>&1 || fail "Encrypted test ($policy)"
    pass "the same encrypted with a login, $policy: $(grep Result out | tr -d '\r')"
done
client -s encrypt --user operator --password wrong read Commands.Mode > out 2>&1 && fail "A wrong password is accepted"
grep -q BadIdentityTokenRejected out || fail "A wrong password gives another error"
pass "a wrong password is refused"
client write Commands.Motor_Start TRUE > out 2>&1 || fail "Write"
sleep 2
client read Status.Motor_Running > out 2>&1 && grep -q TRUE out || fail "The motor does not follow its command"
pass "Motor_Running follows Motor_Start"

step "Pull the Raspberry Pi's network cable for 30 s"
two_clients 120
cable off
sleep 30
cable on
both_carry_on "a pulled cable"

step "Power failure at the Raspberry Pi"
two_clients 420
power_cut
sleep 3
power_on
server_answers
both_carry_on "a power failure"
