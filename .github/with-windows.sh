#!/bin/bash
# Tries the server of a Raspberry Pi or a Linux PC with the Windows client, and the Windows server
# with the client of the Raspberry Pi or Linux PC, on Windows, in Git's bash:
#   QEMU=FOLDER-OF-QEMU bash with-windows.sh CARD-FOLDER WINDOWS-FOLDER ADDRESS arm64|armhf|amd64
# CARD-FOLDER comes from pi-card.sh or linux-card.sh (amd64), ADDRESS is this computer's in the
# network, and the last one is what the card's system must be. The Raspberry Pi or Linux PC is a
# whole virtual computer with an emulated processor, behind QEMU's own router, which passes port
# 4840 of this computer on to it (and 2222 for SSH). The Raspberry Pi isn't a real one: no Pi
# hardware, Debian's kernel.
set -u
card=$1 windows=$(cd "$2" && pwd) windows_url=opc.tcp://$3:4841/ url=opc.tcp://$3:4840/ system=$4
cd "$card"
pi=""
server=""
other="Raspberry Pi"; [ "$system" != amd64 ] || other="Linux PC"
starts=0
# The emulated processor is slow
patience=15000

step() { echo; echo "== $*"; }
pass() { echo "PASS $*"; }
fail() {
    echo "::error::$*"
    for f in out monitor.log poll.log; do [ ! -e $f ] || { echo "--- $f"; tail -30 $f; }; done
    echo "--- $other"; tail -60 "start-$starts.log" | tr -d '\r'
    exit 1
}
power_on() {
    starts=$((starts + 1))
    if [ "$system" = amd64 ]; then
        set -- "$QEMU/qemu-system-x86_64.exe" -M q35 -cpu qemu64
    else
        set -- "$QEMU/qemu-system-aarch64.exe" -M virt -cpu cortex-a72 -kernel kernel -initrd initrd \
            -append "root=/dev/vda2 rw rootwait net.ifnames=0 console=ttyAMA0"
    fi
    # Git's bash must not take /dev/vda2 for a file of Windows
    MSYS2_ARG_CONV_EXCL='*' "$@" -accel tcg,thread=multi -smp 4 -m 2048 \
        -drive file=card.qcow2,if=none,id=card -device virtio-blk-pci,drive=card -device virtio-rng-pci \
        -netdev user,id=net,hostfwd=tcp:0.0.0.0:4840-:4840,hostfwd=tcp:127.0.0.1:2222-:22 -device virtio-net-pci,netdev=net,id=lan \
        -display none -serial "file:start-$starts.log" -monitor tcp:127.0.0.1:4555,server=on,wait=off &
    pi=$!
}
power_cut() { [ -z "$pi" ] || { kill -KILL $pi; wait $pi 2>/dev/null; pi=""; }; }
trap 'crash_windows_server; power_cut' EXIT
cable() { # cable on|off
    exec 3<>/dev/tcp/127.0.0.1/4555 || fail "The virtual computer has no controls"
    echo "set_link lan $1" >&3
    sleep 1
    exec 3>&-
}
client() { "$windows/pi_opcua_client.exe" -u "$url" --timeout-ms $patience "$@"; }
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
        wait "$3"
        carries_on "$1" "$2" $?
    done
}
carries_on() { # carries_on AFTER-WHAT monitor|poll EXIT-CODE
    [ "$3" = 0 ] || fail "$2 after $1: exit code $3"
    grep -q 'CONNECTION LOST' "$2.log" || fail "$2 does not report the lost connection after $1"
    sed '1,/CONNECTED AGAIN/d' "$2.log" | grep -q Simulation.Counter || fail "$2 gets no values after $1"
    grep -E 'CONNECTION LOST|not back yet|CONNECTED AGAIN' "$2.log" | cut -c1-160 | sed 's/^/     /'
    pass "$2 carries on after $1: $(grep '^Connection lost' "$2.log" | tr -d '\r')"
}

# The other way round: the server here, the client in the Raspberry Pi or Linux PC
start_windows_server() {
    "$windows/pi_opcua_server.exe" -c "$windows/pi_opcua_server.toml" -p 4841 >> windows-server.log 2>&1 &
    server=$!
}
crash_windows_server() { [ -z "$server" ] || { kill -KILL $server; wait $server 2>/dev/null; server=""; }; }
on_pi() {
    ssh -q -i ~/.ssh/pi-key -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
        -o BatchMode=yes -o ConnectTimeout=30 root@127.0.0.1 "$1" < /dev/null
}
pi_client="/opt/opcua/pi_opcua_client -u $windows_url --timeout-ms $patience"
pi_client() { on_pi "cd /root && $pi_client $*"; }
# As two_clients. They go on without SSH, which may lose its connection too
two_pi_clients() {
    on_pi "cd /root && rm -f *.log *.code
        nohup sh -c '$pi_client monitor Simulation.Counter -i 500 --seconds $1 > monitor.log 2>&1; echo \$? > monitor.code' > /dev/null 2>&1 &
        nohup sh -c '$pi_client -s encrypt poll Simulation.Counter -i 1000 -c $1 > poll.log 2>&1; echo \$? > poll.code' > /dev/null 2>&1 &" ||
        fail "The clients do not start in the $other"
    begin=$SECONDS
    until on_pi 'cd /root && grep -q "Simulation.Counter" monitor.log && grep -q "Simulation.Counter" poll.log'; do
        [ $((SECONDS - begin)) -lt 30 ] || fail "No values before the trouble"
        sleep 1
    done
}
both_pi_clients_carry_on() { # AFTER-WHAT SECONDS-TO-WAIT-AT-MOST
    begin=$SECONDS
    until on_pi 'cd /root && [ -s monitor.code ] && [ -s poll.code ]'; do
        [ $((SECONDS - begin)) -lt "$2" ] || fail "The clients in the $other do not end"
        sleep 3
    done
    for c in monitor poll; do
        on_pi "cat /root/$c.log" > $c.log
        carries_on "$1" $c "$(on_pi "cat /root/$c.code")"
    done
}

step "Start the $other"
power_on
server_answers
grep -aoE 'THIS IS .*' start-1.log | tr -d '\r' | head -1
grep -aq "THIS IS .*, $system, kernel" start-1.log || fail "The server does not run in $other's system ($system)"
[ "$(grep -c 'logins:' out)" = 7 ] || fail "Not all 7 endpoints"
pass "7 endpoints at $url"

step "$other server, Windows client"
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

step "Pull the $other's network cable for 30 s"
two_clients 120
cable off
sleep 30
cable on
both_carry_on "a pulled cable"

step "Power failure at the $other"
two_clients 420
power_cut
sleep 3
power_on
server_answers
both_carry_on "a power failure"

step "Windows server, $other client"
mkdir -p ~/.ssh && cp key ~/.ssh/pi-key && chmod 600 ~/.ssh/pi-key
begin=$SECONDS
until on_pi true; do
    [ $((SECONDS - begin)) -lt 180 ] || fail "The $other takes no commands"
    sleep 3
done
on_pi '. /etc/os-release; echo "The client runs in $PRETTY_NAME, $(dpkg --print-architecture)"' | tee out
grep -q ", $system\$" out || fail "The client does not run in $other's system ($system)"
start_windows_server
begin=$SECONDS
until pi_client endpoints > out 2>&1; do
    [ $((SECONDS - begin)) -lt 60 ] || fail "The Windows server does not answer"
    sleep 1
done
[ "$(grep -c 'logins:' out)" = 7 ] || fail "Not all 7 endpoints"
pass "7 endpoints at $windows_url"
pi_client test --write > out 2>&1 || fail "Communication test"
pass "communication test: $(grep Result out)"
grep 'round trip' out
for policy in Basic256Sha256 Aes128Sha256RsaOaep Aes256Sha256RsaPss; do
    pi_client -s encrypt --policy $policy --user operator --password plc123 test --write > out 2>&1 || fail "Encrypted test ($policy)"
    pass "the same encrypted with a login, $policy: $(grep Result out)"
done
pi_client -s encrypt --user operator --password wrong read Commands.Mode > out 2>&1 && fail "A wrong password is accepted"
grep -q BadIdentityTokenRejected out || fail "A wrong password gives another error"
pass "a wrong password is refused"
# The Windows server's certificate must list the address the client uses
pi_client -s encrypt --strict-certs --pki-dir strict read Commands.Mode > out 2>&1 && fail "An unknown certificate is accepted"
grep -q BadCertificateUntrusted out || fail "An unknown certificate gives another error"
on_pi 'cd /root && mkdir -p strict/trusted && mv strict/rejected/* strict/trusted/' || fail "No rejected certificate"
pi_client -s encrypt --strict-certs --pki-dir strict read Commands.Mode > out 2>&1 || fail "The trusted certificate is refused"
pass "an unknown server certificate is refused, and accepted once it is trusted"

step "The Windows server crashes, and starts again after 5 s"
two_pi_clients 60
crash_windows_server
sleep 5
start_windows_server
both_pi_clients_carry_on "a crash of the server" 120

step "Pull the $other's network cable for 30 s, with the client in it"
two_pi_clients 120
cable off
sleep 30
cable on
both_pi_clients_carry_on "a pulled cable" 200
