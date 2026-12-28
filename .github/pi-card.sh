#!/bin/bash
# Makes the card for a virtual Raspberry Pi whose OPC UA server starts by itself, on an ARM
# computer with Linux:
#   sudo bash pi-card.sh IMAGE DOWNLOAD.tar.gz FOLDER
# IMAGE is a 64-bit Raspberry Pi OS image; it is changed. FOLDER gets card.qcow2, kernel and
# initrd. The virtual computer can't start the Pi's own kernel, so it gets Debian's.
set -eu
img=$1 download=$2 folder=$3
root=/mnt/pi
mkdir -p "$root" "$folder"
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

mkdir -p "$root/opt/opcua" "$root/etc/systemd/system/multi-user.target.wants" "$root/etc/systemd/journald.conf.d"
tar xzf "$download" --strip-components=1 --no-same-owner -C "$root/opt/opcua"
cat > "$root/etc/systemd/system/opcua.service" <<'END'
[Unit]
Wants=network-online.target
After=network-online.target
[Service]
WorkingDirectory=/opt/opcua
ExecStartPre=/bin/sh -c '. /etc/os-release; echo "THIS IS $PRETTY_NAME, $(dpkg --print-architecture), kernel $(uname -r)"'
ExecStart=/opt/opcua/pi_opcua_server -c /opt/opcua/pi_opcua_server.toml
END
ln -sf /etc/systemd/system/opcua.service "$root/etc/systemd/system/multi-user.target.wants/opcua.service"
# The log goes to the serial port, and from there to the test
printf '[Journal]\nForwardToConsole=yes\nTTYPath=/dev/ttyAMA0\n' > "$root/etc/systemd/journald.conf.d/99-try.conf"

mkdir -p "$root/etc/initramfs-tools/conf.d"
echo 'MODULES=most' > "$root/etc/initramfs-tools/conf.d/try"
systemd-nspawn -q -D "$root" --resolv-conf=replace-host --pipe sh -euc '
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -q
    apt-get install -y -q linux-image-arm64
    version=$(ls /boot | sed -n "s/^vmlinuz-\(.*-arm64\)$/\1/p" | sort -V | tail -n1)
    [ -s "/boot/initrd.img-$version" ] || update-initramfs -c -k "$version"
    cp "/boot/vmlinuz-$version" /root/kernel
    cp "/boot/initrd.img-$version" /root/initrd
    apt-get clean' > "$folder/kernel.log" 2>&1 || { tail -30 "$folder/kernel.log"; echo "::error::No kernel for the virtual computer"; exit 1; }
mv "$root/root/kernel" "$root/root/initrd" "$folder/"
fstrim "$root" || true
umount "$root"
losetup -d "$loop"
trap - EXIT
qemu-img convert -c -O qcow2 "$img" "$folder/card.qcow2"
chmod a+r "$folder"/*
ls -l "$folder"
