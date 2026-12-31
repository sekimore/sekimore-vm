set -eu
mmdebstrap --variant=minbase --include=systemd-sysv,udev,kmod,linux-image-arm64,python3,procps,iproute2,dbus,rustc,ca-certificates trixie /r http://deb.debian.org/debian > /l/mm.txt 2>&1
cp -r /l/in /r/image; cp /etc/resolv.conf /r/etc/resolv.conf; mount --bind /dev /r/dev; mount -t proc p /r/proc
chroot /r bash -c 'apt-get -q update >/dev/null; bash /image/sync.sh && bash /image/agent.sh build && bash /image/agent.sh install' > /l/build.txt 2>&1
umount /r/dev /r/proc
chroot /r bash -c 'useradd -u 1000 dev; mkdir -p /srv/work; echo hi > /srv/work/f; ln -s /etc/shadow /srv/work/l; chown -hR 1000:1000 /srv/work'
echo /dev/vda / ext4 rw 0 0 > /r/etc/fstab; echo zone > /r/etc/hostname; chmod 0755 /r
cat > /r/etc/systemd/system/t.service <<'U'
[Unit]
After=multi-user.target
[Service]
Type=oneshot
StandardOutput=file:/dev/ttyAMA0
StandardError=file:/dev/ttyAMA0
ExecStart=/bin/sh -c 'timeout 400 python3 -u /image/client.py; echo CLIENT-ENDED $?; systemctl poweroff --no-block'
[Install]
WantedBy=graphical.target
U
chroot /r systemctl enable t.service; chroot /r systemctl set-default graphical.target; chroot /r systemctl disable sekivm-agent || true
chroot /r systemctl mask serial-getty@ttyAMA0 console-getty || true
tar -C / -cf /l/r.tar r
