#!/usr/bin/env bash
# generic.sh <disk.raw> <mount point>: as root, after the VM is off. Takes out of the image what must
# differ between computers, or tells of this build (Issue #240); each computer makes its own at its
# first boot. Prints the names (not the contents) of key-like files that are left, for review.
set -euo pipefail
disk=${1:?usage: generic.sh <disk.raw> <mount point>}
r=${2:?usage: generic.sh <disk.raw> <mount point>}
name=$(basename "$(dirname "$disk")")
mkdir -p "$r"
loop=$(losetup -P --show -f "$disk")
done_() { umount "$r" 2>/dev/null || true; losetup -d "$loop" || true; }
trap done_ EXIT
udevadm settle || true
# the root file system of Debian's genericcloud image: partition 1, ext4
[ "$(blkid -o value -s TYPE "${loop}p1")" = ext4 ] || { echo "generic.sh: $disk: partition 1 is not ext4" >&2; exit 1; }
mount "${loop}p1" "$r"
# SSH host keys: made at the first boot, before sshd starts
rm -f "${r:?}"/etc/ssh/ssh_host_*
if [ -e "$r/usr/lib/systemd/system/ssh.service" ] || [ -e "$r/lib/systemd/system/ssh.service" ]; then
  cat > "$r/etc/systemd/system/sekivm-ssh-keys.service" <<'UNIT'
[Unit]
Description=sekimore-vm: SSH host keys of this computer
ConditionPathExistsGlob=!/etc/ssh/ssh_host_*_key
Before=ssh.service

[Service]
Type=oneshot
ExecStart=/usr/bin/ssh-keygen -A
UNIT
  mkdir -p "$r/etc/systemd/system/ssh.service.d"
  printf '[Unit]\nWants=sekivm-ssh-keys.service\nAfter=sekivm-ssh-keys.service\n' > "$r/etc/systemd/system/ssh.service.d/sekivm-keys.conf"
fi
# apt of the image's own again, when the build took the packages of a snapshot (apt-snapshot.sh)
src=$r/etc/apt/sources.list.d/debian.sources
if [ -f "$src.sekivm-own" ]; then
  mv "$src.sekivm-own" "$src"
  [ ! -f "$r/etc/apt/sources.list.sekivm-own" ] || mv "$r/etc/apt/sources.list.sekivm-own" "$r/etc/apt/sources.list"
  rm -f "${r:?}/etc/apt/apt.conf.d/90sekivm-snapshot"
  find "$r/var/lib/apt/lists" -maxdepth 1 -type f -delete
fi
! grep -rqs snapshot.debian.org "$r/etc/apt" || { echo "generic.sh: $disk: apt still names snapshot.debian.org" >&2; exit 1; }
# the machine's identity and systemd's secrets: made at the first boot
: > "$r/etc/machine-id"
[ -L "$r/var/lib/dbus/machine-id" ] || rm -f "${r:?}/var/lib/dbus/machine-id"
rm -f "${r:?}/var/lib/systemd/random-seed" "${r:?}/var/lib/systemd/credential.secret"
# Incus makes its server certificate when it finds none
rm -f "${r:?}/var/lib/incus/server.crt" "${r:?}/var/lib/incus/server.key"
# what cloud-init and the journal kept of the build
rm -rf "${r:?}/var/lib/cloud/instances" "${r:?}/var/lib/cloud/instance" "${r:?}/var/lib/cloud/data" "${r:?}/var/lib/cloud/sem"
[ ! -d "$r/var/log/journal" ] || find "$r/var/log/journal" -mindepth 1 -delete
(cd "$r" && find etc var/lib -xdev -type f \( -iname '*key*' -o -name '*.pem' -o -name '*.crt' -o -name '*secret*' \) \
  -not -path 'etc/ssl/certs/*' -not -path 'var/lib/dpkg/*' -not -path 'etc/apparmor.d/*' | sort | sed "s|^|$name |")
fstrim "$r" 2>/dev/null || true
