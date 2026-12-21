#!/bin/bash
# mmdebstrap's customize hook (image/build.sh): what the packages do not do for a zone VM.
#   customize.sh <root> <in>
set -euo pipefail
R=$1
IN=$2
# shellcheck source=/dev/null
. "$IN/build.env"

# The kernel's modules from Debian's kernel package (not the package itself: no initramfs-tools,
# no /boot; the host boots the kernel directly). Not the trees a zone VM never needs.
k=$(mktemp -d)
dpkg-deb --fsys-tarfile "$IN/kernel.deb" | tar -x -C "$k" ./usr/lib/modules
m=$k/usr/lib/modules/$KERNEL_ABI/kernel
for d in drivers/gpu drivers/media sound drivers/net/wireless drivers/infiniband drivers/staging drivers/iio \
         drivers/bluetooth net/bluetooth drivers/hid drivers/input drivers/usb drivers/net/usb drivers/scsi \
         drivers/ata drivers/mmc drivers/phy drivers/nfc net/wireless net/mac80211 drivers/thunderbolt; do
  rm -rf "${m:?}/$d"
done
mkdir -p "$R/usr/lib/modules"
cp -a "$k/usr/lib/modules/$KERNEL_ABI" "$R/usr/lib/modules/"
rm -rf "$k"
chroot "$R" depmod -a "$KERNEL_ABI"

# our components, enabled; networkd for the network (the config service writes its files).
# Not cp -a: that would give /usr, /etc, ... the times of the builder's copies, which differ
# between the builder VM and a container; every time here is SOURCE_DATE_EPOCH.
tar -C "$IN/components/root" --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 -cf - . \
  | tar -C "$R" -xpf - --no-overwrite-dir
chroot "$R" systemctl enable -q systemd-networkd.service systemd-networkd-wait-online.service \
  sekimore-config.service sekimore-guest-agent.service sekimore-vsock-ssh.service sekimore-role.service
# nothing a zone VM needs at boot or at idle
chroot "$R" systemctl mask -q e2scrub_all.timer e2scrub_reap.service serial-getty@hvc0.service
# vsock 22 is sekimore-vsock-ssh.service (socat to sshd), not systemd's own sshd-vsock socket
mkdir -p "$R/etc/systemd/system-generators"
ln -sf /dev/null "$R/etc/systemd/system-generators/systemd-ssh-generator"

# the person's login (as in Debian's cloud images): debian, sudo without a password, docker
chroot "$R" useradd -m -s /bin/bash -G sudo,docker debian
echo 'debian ALL=(ALL) NOPASSWD:ALL' > "$R/etc/sudoers.d/90-debian"
chmod 0440 "$R/etc/sudoers.d/90-debian"

# the journal is in memory (journald.conf.d): no /var/log/journal. Its ACLs (systemd-tmpfiles)
# stick on tmpfs, in the builder VM, but not on a container's overlayfs: the same bytes in both.
rm -rf "$R/var/log/journal"

# what must differ per VM is made at its first boot: machine-id, ssh host key, hostname
: > "$R/etc/machine-id"
rm -f "$R/var/lib/dbus/machine-id" "$R"/etc/ssh/ssh_host_*
: > "$R/etc/hostname"
echo '/dev/vda / ext4 rw,noatime 0 0' > "$R/etc/fstab"
