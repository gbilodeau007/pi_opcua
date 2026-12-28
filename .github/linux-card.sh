#!/bin/bash
# Makes the disk for a virtual Linux PC whose OPC UA server starts by itself and that takes commands
# over SSH, on a computer with Linux:
#   sudo bash linux-card.sh IMAGE DOWNLOAD.tar.gz FOLDER
# IMAGE is Debian's "genericcloud" image (qcow2). FOLDER gets card.qcow2 and the SSH key.
set -eu
img=$1 download=$2 folder=$3
root=/mnt/linux
. "$(dirname "$0")/put-server.sh"
mkdir -p "$root" "$folder"
qemu-img convert -O raw "$img" linux.raw
loop=$(losetup --show -P -f linux.raw)
trap 'umount "$root" 2>/dev/null || true; losetup -d "$loop" 2>/dev/null || true' EXIT
udevadm settle || true
mount "${loop}p1" "$root"
sed -n 's/^PRETTY_NAME=//p' "$root/etc/os-release"
put_server "$root" "$download" "$folder" ttyS0
# No cloud to ask for settings: only the network's address, from the router
touch "$root/etc/cloud/cloud-init.disabled"
printf '[Match]\nName=en* eth*\n[Network]\nDHCP=yes\n' > "$root/etc/systemd/network/10-lan.network"
systemctl --root="$root" enable systemd-networkd systemd-networkd-wait-online
fstrim "$root" || true
umount "$root"
losetup -d "$loop"
trap - EXIT
qemu-img convert -c -O qcow2 linux.raw "$folder/card.qcow2"
rm linux.raw
chmod a+r "$folder"/*
ls -l "$folder"
