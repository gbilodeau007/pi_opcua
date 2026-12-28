# For pi-card.sh and linux-card.sh:
#   put_server ROOT DOWNLOAD.tar.gz FOLDER SERIAL-PORT
# The system in ROOT gets the programs of the download, starts the server by itself, writes its log
# to the serial port and takes commands over SSH, with a key made for this card only, in FOLDER.
put_server() {
    root=$1 download=$2 folder=$3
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
    printf '[Journal]\nForwardToConsole=yes\nTTYPath=/dev/%s\n' "$4" > "$root/etc/systemd/journald.conf.d/99-try.conf"

    # SSH, with keys made here: the first start would take long to make its own
    ssh-keygen -q -t ed25519 -N '' -C try -f "$folder/key"
    install -d -m 700 "$root/root/.ssh"
    install -m 600 "$folder/key.pub" "$root/root/.ssh/authorized_keys"
    rm -f "$root"/etc/ssh/ssh_host_*
    ssh-keygen -A -f "$root"
    ln -sf /usr/lib/systemd/system/ssh.service "$root/etc/systemd/system/multi-user.target.wants/ssh.service"
}
