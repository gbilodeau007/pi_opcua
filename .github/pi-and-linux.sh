#!/bin/bash
# Tries the Linux server with the Raspberry Pi client, and the Raspberry Pi server with the Linux
# client:
#   sudo bash pi-and-linux.sh PI-CARD-FOLDER LINUX-CARD-FOLDER arm64|armhf
# The folders come from pi-card.sh and linux-card.sh, and the last one is what the Raspberry Pi's
# system must be. Both are whole virtual computers with addresses of their own, joined by a virtual
# network switch on this computer. The Raspberry Pi's processor is emulated and slow, and it isn't
# a real Pi: no Pi hardware, Debian's kernel. The Linux PC needs KVM.
set -eu
declare -A card=([pi]=$(realpath "$1") [linux]=$(realpath "$2")) system=([pi]=$3 [linux]=amd64)
declare -A ip=([pi]=10.77.0.21 [linux]=10.77.0.22) mac=([pi]=52:54:00:77:00:21 [linux]=52:54:00:77:00:22)
declare -A name=([pi]="Raspberry Pi" [linux]="Linux PC") pid=()
work=$(mktemp -d)
cd "$work"
dhcp=""
# The emulated processor is slow
patience=15000

step() { echo; echo "== $*"; }
pass() { echo "PASS $*"; }
fail() {
    echo "::error::$*"
    for f in out monitor.log poll.log; do [ ! -e $f ] || { echo "--- $f"; tail -30 $f; }; done
    for c in pi linux; do echo "--- ${name[$c]}"; tail -30 "$c.console" | tr -d '\r' || true; done
    exit 1
}
finish() {
    for c in "${!pid[@]}"; do kill -KILL "${pid[$c]}" 2>/dev/null || true; done
    [ -z "$dhcp" ] || kill "$dhcp" 2>/dev/null || true
    ip link del opcua0 2>/dev/null || true
    rm -rf "$work"
}
trap finish EXIT

on() { # on COMPUTER COMMAND
    ssh -q -i "key-$1" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o BatchMode=yes \
        -o ConnectTimeout=20 "root@${ip[$1]}" "$2" < /dev/null
}
power_on() { # power_on COMPUTER
    if [ "$1" = pi ]; then
        set -- "$1" qemu-system-aarch64 -M virt -cpu cortex-a72 -accel tcg,thread=multi -smp 3 \
            -kernel "${card[pi]}/kernel" -initrd "${card[pi]}/initrd" \
            -append "root=/dev/vda2 rw rootwait net.ifnames=0 console=ttyAMA0"
    else
        set -- "$1" qemu-system-x86_64 -M q35 -cpu host -accel kvm -smp 1
    fi
    c=$1; shift
    "$@" -m 2048 -display none -monitor none -serial "file:$c.console" \
        -drive "file=${card[$c]}/card.qcow2,if=none,id=card" -device virtio-blk-pci,drive=card -device virtio-rng-pci \
        -netdev "tap,id=n,ifname=opcua-$c,script=no,downscript=no" -device "virtio-net-pci,netdev=n,mac=${mac[$c]},romfile=" &
    pid[$c]=$!
}
wait_for() { # wait_for COMPUTER: until it takes commands and its server runs
    begin=$SECONDS
    until on "$1" 'systemctl is-active -q opcua' 2>/dev/null; do
        [ $((SECONDS - begin)) -lt 600 ] && kill -0 "${pid[$1]}" || fail "The ${name[$1]} does not start"
        sleep 3
    done
    echo "The ${name[$1]} is ready $((SECONDS - begin)) s after power-on"
}

# two_clients SECONDS: both stay connected while something happens to the server
two_clients() {
    client="/opt/opcua/pi_opcua_client -u $url --timeout-ms $patience"
    on $C "cd /root && rm -f *.log *.code
        nohup sh -c '$client monitor Simulation.Counter -i 500 --seconds $1 > monitor.log 2>&1; echo \$? > monitor.code' > /dev/null 2>&1 &
        nohup sh -c '$client -s encrypt poll Simulation.Counter -i 1000 -c $1 > poll.log 2>&1; echo \$? > poll.code' > /dev/null 2>&1 &" ||
        fail "The clients do not start"
    begin=$SECONDS
    until on $C 'cd /root && grep -q Simulation.Counter monitor.log && grep -q Simulation.Counter poll.log'; do
        [ $((SECONDS - begin)) -lt 30 ] || fail "No values before the trouble"
        sleep 1
    done
}
both_carry_on() { # both_carry_on AFTER-WHAT SECONDS-TO-WAIT-AT-MOST
    begin=$SECONDS
    until on $C 'cd /root && [ -s monitor.code ] && [ -s poll.code ]'; do
        [ $((SECONDS - begin)) -lt "$2" ] || fail "The clients do not end after $1"
        sleep 3
    done
    for c in monitor poll; do
        on $C "cat /root/$c.log" > $c.log
        code=$(on $C "cat /root/$c.code")
        [ "$code" = 0 ] || fail "$c after $1: exit code $code"
        grep -q 'CONNECTION LOST' $c.log || fail "$c does not report the lost connection after $1"
        sed '1,/CONNECTED AGAIN/d' $c.log | grep -q Simulation.Counter || fail "$c gets no values after $1"
        grep -E 'CONNECTION LOST|not back yet|CONNECTED AGAIN' $c.log | cut -c1-160 | sed 's/^/     /'
        pass "$c carries on after $1: $(grep '^Connection lost' $c.log)"
    done
}
client() { on $C "cd /root && /opt/opcua/pi_opcua_client -u $url --timeout-ms $patience $*"; }

# together SERVER CLIENT SECONDS: the whole test; SECONDS is enough for the server to start
together() {
    S=$1 C=$2 url=opc.tcp://${ip[$1]}:4840/
    step "${name[$S]} server, ${name[$C]} client"
    client endpoints > out 2>&1 || fail "The server does not answer"
    [ "$(grep -c "opc.tcp://${ip[$S]}:4840" out)" -ge 7 ] || fail "Not all 7 endpoints at the network address"
    pass "7 endpoints at $url"
    client test --write > out 2>&1 || fail "Communication test"
    pass "communication test: $(grep Result out)"
    grep 'round trip' out
    for policy in Basic256Sha256 Aes128Sha256RsaOaep Aes256Sha256RsaPss; do
        client -s encrypt --policy $policy --user operator --password plc123 test --write > out 2>&1 || fail "Encrypted test ($policy)"
        pass "the same encrypted with a login, $policy: $(grep Result out)"
    done
    client -s encrypt --user operator --password wrong read Commands.Mode > out 2>&1 && fail "A wrong password is accepted"
    grep -q BadIdentityTokenRejected out || fail "A wrong password gives another error"
    pass "a wrong password is refused"
    client -s encrypt --strict-certs --pki-dir strict read Commands.Mode > out 2>&1 && fail "An unknown certificate is accepted"
    grep -q BadCertificateUntrusted out || fail "An unknown certificate gives another error"
    on $C 'cd /root && mkdir -p strict/trusted && mv strict/rejected/* strict/trusted/' || fail "No rejected certificate"
    client -s encrypt --strict-certs --pki-dir strict read Commands.Mode > out 2>&1 || fail "The trusted certificate is refused"
    pass "an unknown server certificate is refused, and accepted once it is trusted"

    step "The server of the ${name[$S]} crashes, and starts again after 5 s"
    two_clients 60
    on $S "ss -Htn state established 'sport = :4840'" > out
    [ "$(grep -c "${ip[$C]}" out)" -ge 2 ] || fail "The server does not see the client's address"
    pass "the server sees both connections coming from ${ip[$C]}"
    on $S 'systemctl kill -s KILL opcua; sleep 5; systemctl start opcua' || fail "The server does not start again"
    both_carry_on "a crash of the server" 120

    step "Pull the network cable of the ${name[$S]} for 30 s"
    two_clients 120
    ip link set "opcua-$S" down
    sleep 30
    ip link set "opcua-$S" up
    both_carry_on "a pulled cable" 200

    step "Power failure at the ${name[$S]}"
    two_clients "$3"
    kill -KILL "${pid[$S]}"; wait "${pid[$S]}" 2>/dev/null || true
    sleep 3
    power_on $S
    wait_for $S
    both_carry_on "a power failure" "$(($3 + 60))"
}

step "Start both computers"
ip link add opcua0 type bridge forward_delay 0
ip addr add 10.77.0.1/24 dev opcua0
ip link set opcua0 up
# Docker's firewall also filters bridges
iptables -I FORWARD -i opcua0 -o opcua0 -j ACCEPT
dnsmasq --keep-in-foreground --conf-file=/dev/null --port=0 --interface=opcua0 --bind-interfaces --leasefile-ro \
    --dhcp-range=10.77.0.0,static --dhcp-host="${mac[pi]},${ip[pi]}" --dhcp-host="${mac[linux]},${ip[linux]}" 2> dhcp.log &
dhcp=$!
for c in pi linux; do
    install -m 600 "${card[$c]}/key" "key-$c"
    ip tuntap add "opcua-$c" mode tap
    ip link set "opcua-$c" master opcua0 up
    power_on $c
done
for c in linux pi; do
    wait_for $c
    on $c '. /etc/os-release; echo "$PRETTY_NAME, $(dpkg --print-architecture), kernel $(uname -r)"' | tee out
    grep -q ", ${system[$c]}, kernel" out || fail "The ${name[$c]} has another system than ${system[$c]}"
done

together linux pi 120
together pi linux 420
