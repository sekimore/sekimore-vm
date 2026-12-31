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
cp /r/boot/vmlinuz-* /l/vmlinuz; cp /r/boot/initrd.img-* /l/initrd
truncate -s 3G /d.raw; mke2fs -q -t ext4 -d /r /d.raw
timeout 600 qemu-system-aarch64 -M virt,gic-version=3 -cpu max,pauth-impdef=on -accel tcg,thread=multi -smp 3 -m 1500 -nographic -no-reboot -kernel /l/vmlinuz -initrd /l/initrd -append 'root=/dev/vda rw console=ttyAMA0 quiet' -drive if=virtio,format=raw,file=/d.raw,cache=unsafe -nic none > /l/console.txt 2>&1
