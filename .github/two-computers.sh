#!/bin/bash
# Tries the server and the client on two computers:
#   sudo bash two-computers.sh DOWNLOAD.tar.gz SERVER-IMAGE CLIENT-IMAGE
# The images are cloud images (qcow2, x86-64). Both start as whole virtual computers, each with
# its own system, kernel, disk, name and address, joined by a virtual network switch on this
# computer. So the cable can be pulled, the network be slow and the power fail; real network
# cards, routers and Wi-Fi are not part of it. Needs KVM.
set -eu
download=$(realpath "$1") server_image=$(realpath "$2") client_image=$(realpath "$3")
work=$(mktemp -d)
cd "$work"
declare -A ip=([server]=10.77.0.11 [client]=10.77.0.12) mac=([server]=52:54:00:77:00:11 [client]=52:54:00:77:00:12) pid
url=opc.tcp://${ip[server]}:4840/

step() { echo; echo "== $*"; }
pass() { echo "PASS $*"; }
fail() {
    echo "::error::$*"
    for f in out monitor.log poll.log; do [ ! -e $f ] || { echo "--- $f"; tail -30 $f; }; done
    echo "--- server"; on server 'journalctl -u opcua --no-pager | tail -20' || tail -30 server.console
    exit 1
}
finish() {
    for c in "${!pid[@]}"; do kill -KILL "${pid[$c]}" 2>/dev/null || true; done
    ip link del opcua0 2>/dev/null || true
    rm -rf "$work"
}
trap finish EXIT

on() { # on COMPUTER COMMAND
    ssh -q -i key -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=3 \
        -o ServerAliveInterval=60 "root@${ip[$1]}" "$2"
}
power_on() { # power_on COMPUTER
    qemu-system-x86_64 -name "$1" -machine q35,accel=kvm -cpu host -smp 1 -m 1024 -display none -serial "file:$1.console" \
        -drive "file=$1.qcow2,if=virtio" -drive "file=$1-seed.img,if=virtio,format=raw" \
        -netdev "tap,id=n,ifname=opcua-$1,script=no,downscript=no" -device "virtio-net-pci,netdev=n,mac=${mac[$1]}" &
    pid[$1]=$!
}
wait_for() { # wait_for COMPUTER
    for _ in $(seq 90); do on "$1" true 2>/dev/null && return 0; sleep 2; done
    tail -40 "$1.console"; echo "::error::The $1 computer does not start"; exit 1
}
client() { on client "cd /root/opcua && ./pi_opcua_client -u $url $*"; }
start_server() {
    on server 'systemd-run -q --unit=opcua --working-directory=/root/opcua /root/opcua/pi_opcua_server -c /root/opcua/pi_opcua_server.toml'
    for _ in $(seq 30); do client endpoints > out 2>&1 && return 0; sleep 1; done
    fail "The server does not answer"
}
# two_clients SECONDS: both stay connected while something happens to the server
two_clients() {
    client monitor Simulation.Counter -i 500 --seconds "$1" > monitor.log 2>&1 & m=$!
    client -s encrypt poll Simulation.Counter -i 1000 -c "$1" > poll.log 2>&1 & p=$!
    sleep 6
    grep -q Simulation.Counter monitor.log && grep -q Simulation.Counter poll.log || fail "No values before the trouble"
}
both_carry_on() { # both_carry_on AFTER-WHAT
    for c in "monitor $m" "poll $p"; do
        set -- "$1" $c
        code=0; wait "$3" || code=$?
        [ $code = 0 ] || fail "$2 after $1: exit code $code"
        grep -q 'CONNECTION LOST' "$2.log" || fail "$2 does not report the lost connection after $1"
        sed '1,/CONNECTED AGAIN/d' "$2.log" | grep -q Simulation.Counter || fail "$2 gets no values after $1"
        grep -E 'CONNECTION LOST|not back yet|CONNECTED AGAIN' "$2.log" | cut -c1-200 | sed 's/^/     /'
        pass "$2 carries on after $1: $(grep '^Connection lost' "$2.log")"
    done
}

step "Start both computers"
ssh-keygen -q -t ed25519 -N '' -f key
ip link add opcua0 type bridge forward_delay 0
ip addr add 10.77.0.1/24 dev opcua0
ip link set opcua0 up
# Docker's firewall also filters bridges
iptables -I FORWARD -i opcua0 -o opcua0 -j ACCEPT
for c in server client; do
    ip tuntap add "opcua-$c" mode tap
    ip link set "opcua-$c" master opcua0 up
    image=${c}_image
    qemu-img create -q -f qcow2 -F qcow2 -b "${!image}" $c.qcow2 8G
    cat > user <<END
#cloud-config
hostname: opcua-$c
disable_root: false
users:
  - name: root
    ssh_authorized_keys: ["$(cat key.pub)"]
END
    cat > network <<END
version: 2
ethernets:
  lan:
    match: { macaddress: "${mac[$c]}" }
    addresses: [${ip[$c]}/24]
END
    cloud-localds --network-config=network $c-seed.img user
    power_on $c
done
tar xzf "$download"
mv pi_opcua-v* opcua
for c in server client; do
    wait_for $c
    tar cf - opcua | on $c 'tar xf - --no-same-owner -C /root && sync'
    on $c '. /etc/os-release; echo "$(hostname): $PRETTY_NAME, kernel $(uname -r)"'
done

step "Server on one, client on the other"
start_server
[ "$(grep -c "opc.tcp://${ip[server]}:4840" out)" -ge 7 ] || fail "Not all 7 endpoints at the network address"
pass "7 endpoints at ${ip[server]}"
client test --write > out 2>&1 || fail "Communication test"
pass "communication test: $(grep Result out)"
grep 'round trip' out
for policy in Basic256Sha256 Aes128Sha256RsaOaep Aes256Sha256RsaPss; do
    client -s encrypt --policy $policy --user operator --password plc123 test --write > out 2>&1 || fail "Encrypted test ($policy)"
    pass "the same encrypted with a login, $policy: $(grep Result out)"
done

step "Full certificate checks, by address"
client -s encrypt --strict-certs --pki-dir strict read Commands.Mode > out 2>&1 && fail "An unknown certificate is accepted"
grep -q BadCertificateUntrusted out || fail "An unknown certificate gives another error"
on client 'cd /root/opcua && mkdir -p strict/trusted && mv strict/rejected/* strict/trusted/'
client -s encrypt --strict-certs --pki-dir strict read Commands.Mode > out 2>&1 || fail "The trusted certificate is refused"
pass "an unknown server certificate is refused, and accepted once it is trusted"

step "Slow, unreliable network: 50 ms each way, 1 % of the packets lost"
for c in server client; do tc qdisc add dev "opcua-$c" root netem delay 50ms loss 1%; done
client -s encrypt test --write > out 2>&1 || fail "Communication test on a slow network"
pass "communication test, encrypted: $(grep Result out)"
grep 'round trip' out
for c in server client; do tc qdisc del dev "opcua-$c" root; done

step "Pull the server's network cable for 15 s"
two_clients 45
on server "ss -Htn state established 'sport = :4840'" > out
[ "$(grep -c "${ip[client]}" out)" -ge 2 ] || fail "The server does not see the client's address"
pass "the server sees both connections coming from ${ip[client]}"
ip link set opcua-server down
sleep 15
ip link set opcua-server up
both_carry_on "a pulled cable"

step "Power failure at the server"
two_clients 100
kill -KILL "${pid[server]}"; wait "${pid[server]}" 2>/dev/null || true
sleep 3
power_on server
wait_for server
start_server
both_carry_on "a power failure"
