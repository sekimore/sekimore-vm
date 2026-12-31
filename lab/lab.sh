set -eu
P=$(cat /l/dir)
tar -C / -xf /old/r.tar; rm -rf /r/image; cp -r /l/in /r/image
mkdir -p "/r$P/debug/deps"; cp /l/target/debug/sekimore-vm "/r$P/debug/"; cp /l/bin/* "/r$P/debug/deps/"; ln -s "$P/debug/deps" /r/image/deps
sed -i "s|^ExecStart=.*|ExecStart=/bin/sh -c 'FILES=$1 timeout 1500 bash /image/run.sh; echo LAB-ENDED \$?; systemctl poweroff --no-block'|" /r/etc/systemd/system/t.service
chroot /r systemctl mask tmp.mount; chmod 1777 /r/tmp
cp /r/boot/vmlinuz-* /vmlinuz; cp /r/boot/initrd.img-* /initrd
cp /etc/resolv.conf /r/etc/resolv.conf; mount --bind /dev /r/dev; mount -t proc p /r/proc
chroot /r bash -c 'apt-get -q update >/dev/null; bash /image/sync.sh && bash /image/agent.sh build && bash /image/agent.sh install' > /l/build.txt 2>&1
umount /r/dev /r/proc
truncate -s 4G /d.raw; mke2fs -q -t ext4 -d /r /d.raw
timeout 1800 qemu-system-aarch64 -M virt,gic-version=3 -cpu max,pauth-impdef=on -accel tcg,thread=multi -smp 3 -m 2000 -nographic -no-reboot -kernel /vmlinuz -initrd /initrd -append 'root=/dev/vda rw console=ttyAMA0 quiet' -drive if=virtio,format=raw,file=/d.raw,cache=unsafe -nic none > /l/console.txt 2>&1
