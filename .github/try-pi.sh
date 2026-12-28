#!/bin/bash
# Tries the Raspberry Pi programs in a Raspberry Pi OS image, on an ARM computer with Linux:
#   sudo bash try-pi.sh IMAGE DOWNLOAD.tar.gz VERSION
# The system of the image runs in a container, with this computer's kernel and network. If the
# processor can't run 32-bit programs, those are emulated.
set -eu
img=$1 download=$2 version=$3
here=$(cd "$(dirname "$0")" && pwd)
root=/mnt/pi
mkdir -p "$root"
loop=$(losetup --show -P -f "$img")
trap 'umount "$root" 2>/dev/null || true; losetup -d "$loop" || true' EXIT
udevadm settle || true
mount "${loop}p2" "$root"
sed -n 's/^PRETTY_NAME=//p' "$root/etc/os-release"

# An emulator that is already set up must not pass for the processor
[ ! -e /proc/sys/fs/binfmt_misc/qemu-arm ] || echo -1 > /proc/sys/fs/binfmt_misc/qemu-arm
if chroot "$root" /bin/true 2>/dev/null; then
    echo "The processor runs these programs itself"
    timeout=5000
else
    echo "The processor can't run the programs of this system: they are emulated"
    timeout=30000
    [ -e /proc/sys/fs/binfmt_misc/register ] || mount -t binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc
    printf '%s' ':try-pi-arm:M::\x7fELF\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x28\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-arm-static:FC' \
        > /proc/sys/fs/binfmt_misc/register
    chroot "$root" /bin/true
fi

mkdir -p "$root/root/try"
cp "$download" "$here/try-programs.sh" "$root/root/try/"
systemd-nspawn -q -D "$root" --pipe --setenv=TIMEOUT_MS=$timeout bash -euc '
    cd /root/try
    tar xzf ./*.tar.gz
    dpkg --print-architecture
    bash try-programs.sh pi_opcua-v*/ '"$version"
