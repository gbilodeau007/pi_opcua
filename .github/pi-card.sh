#!/bin/bash
# Makes the card for a virtual Raspberry Pi whose OPC UA server starts by itself and that takes
# commands over SSH, on an ARM computer with Linux:
#   sudo bash pi-card.sh IMAGE DOWNLOAD.tar.gz FOLDER
# IMAGE is a Raspberry Pi OS image, 64 or 32 bit; it is changed. FOLDER gets card.qcow2, kernel,
# initrd and the SSH key, which is made for this card only. The virtual computer can't start the Pi's own kernel, so it gets Debian's, always
# with 64 bit: that is also how 32-bit Raspberry Pi OS starts on a Pi 4.
set -eu
img=$1 download=$2 folder=$3
root=/mnt/pi
. "$(dirname "$0")/put-server.sh"
mkdir -p "$root" "$folder"

kernel=$(mktemp -d)
docker run --rm -v "$kernel:/out" debian:13 sh -euc '
    export DEBIAN_FRONTEND=noninteractive
    apt="apt-get -q -o Acquire::Retries=3 -o Acquire::http::Timeout=15"
    $apt update
    $apt install -y --no-install-recommends initramfs-tools busybox zstd
    echo MODULES=most > /etc/initramfs-tools/conf.d/try
    $apt install -y --no-install-recommends linux-image-arm64
    version=$(ls /lib/modules)
    [ -s "/boot/initrd.img-$version" ] || update-initramfs -c -k "$version"
    cp "/boot/vmlinuz-$version" /out/kernel
    cp "/boot/initrd.img-$version" /out/initrd
    mkdir /out/modules
    cp -a "/lib/modules/$version" /out/modules/' > "$kernel/log" 2>&1 ||
    { tail -30 "$kernel/log"; echo "::error::No kernel for the virtual computer"; exit 1; }
cp "$kernel/kernel" "$kernel/initrd" "$folder/"

truncate -s +2G "$img"
echo ', +' | sfdisk -q -N 2 "$img"
loop=$(losetup --show -P -f "$img")
trap 'umount "$root" 2>/dev/null || true; losetup -d "$loop" 2>/dev/null || true' EXIT
udevadm settle || true
e2fsck -fp "${loop}p2" || [ $? -le 1 ]
resize2fs "${loop}p2"
mount "${loop}p2" "$root"
sed -n 's/^PRETTY_NAME=//p' "$root/etc/os-release"

# Nobody answers the questions of the first start, and the card has other names here
: > "$root/etc/fstab"
for unit in userconfig bluetooth ModemManager \
    cloud-init-local cloud-init-main cloud-init-network cloud-init cloud-config cloud-final; do
    ln -sf /dev/null "$root/etc/systemd/system/$unit.service"
done

put_server "$root" "$download" "$folder" ttyAMA0
ln -sf /dev/null "$root/etc/systemd/system/regenerate_ssh_host_keys.service"
cp -a "$kernel"/modules/* "$root/lib/modules/"
fstrim "$root" || true
umount "$root"
losetup -d "$loop"
trap - EXIT
qemu-img convert -c -O qcow2 "$img" "$folder/card.qcow2"
chmod a+r "$folder"/*
ls -l "$folder"
