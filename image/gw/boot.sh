#!/bin/bash
# The gw VM image's boot and shutdown (Issue #80), run by provision.sh as root at the end of the
# provisioning boot. Its last step leaves what the host boots directly (crates/vmm/src/boot.rs)
# in /var/lib/sekivm/boot: vmlinuz, initrd.img, and "info" with RELEASE, ROOT (the root partition's
# UUID), both sha256, and BASE (the kernel of the base image). The host takes them once, now, and never reads them from this disk again.
set -eu
base=$(uname -r)

# systemd reads /proc/self/mountinfo at most 5 times in a second, then not for the rest of it. A
# boot mounts more than that at once, so /boot/efi, and all that needs local-fs.target, waited
# 0.5 to 0.8 s for nothing.
install -d /etc/systemd/system.conf.d
cat > /etc/systemd/system.conf.d/sekivm-boot.conf <<'E'
[Manager]
ManagerEnvironment=SYSTEMD_DEFAULT_MOUNT_RATE_LIMIT_BURST=1000
E

# The kernel comes with the image, so a build must take Debian's newest. The base image (cached on
# the host, and rebuilt by Debian only now and then) may have an older one than the security
# archive: install the current one, and fail without it.
#
# python3-gi: unattended-upgrades holds a shutdown while an upgrade runs. Without python3-gi it
# cannot listen for the shutdown: it asks every 3 s, so each shutdown waits up to 3 s for nothing,
# and one during an upgrade was held for 0.1 s in a test; with it, for logind's whole limit (30 s).
meta=linux-image-cloud-$(dpkg --print-architecture)
ok=
for i in 1 2 3 4 5; do
  # Error-Mode: by default a failed update only warns, and the old lists would name an old kernel
  if apt-get -q -o APT::Update::Error-Mode=any update &&
    DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends "$meta" python3-gi; then
    ok=1; break
  fi
  echo "boot.sh: apt attempt $i failed" >&2; sleep 5
done
[ -n "$ok" ] || { echo "boot.sh: could not get Debian's current kernel ($meta) and python3-gi" >&2; exit 1; }
apt-cache policy | grep -q -- '-security' || { echo "boot.sh: no security archive in apt's sources" >&2; exit 1; }
apt-get -q clean
python3 -c 'import dbus.mainloop.glib, gi.repository.GLib'
rel=$(dpkg-query -W -f '${Depends}' "$meta" | sed -n 's/^linux-image-\([^ ,]*\).*/\1/p')
[ -f "/boot/vmlinuz-$rel" ] || { echo "boot.sh: no kernel of $meta ('$rel')" >&2; exit 1; }

# a newer one installed here later would not be what boots
kernels=$(dpkg-query -W -f '${db:Status-Abbrev} ${Package}\n' 'linux-image-*' | sed -n 's/^ii *//p')
# shellcheck disable=SC2086 # a list of packages
apt-mark hold $kernels

# So the VM only tells: some minutes after a boot and then every hour, unless it did so in the last
# 12 hours, it looks which kernel Debian has now, and "sekimore-vm status" reads it from this file ("<release> <Unix time>"). A failed look
# leaves the file as it was, with its old time.
install -d /usr/local/lib/sekivm
cat > /usr/local/lib/sekivm/newest-kernel.sh <<'E'
#!/bin/sh
# newest-kernel.sh [--now]: --now takes apt's lists as they are; without it they are fetched, unless
# the last look that worked was in the last 12 hours (a time in the future does not count)
set -eu
f=/var/lib/sekivm/newest-kernel
if [ "${1:-}" != --now ]; then
  [ -z "$(find "$f" -mmin -720 ! -newermt now 2>/dev/null)" ] || exit 0
  # apt does not wait for the lock of its lists, and apt-daily may have it
  i=0
  until apt-get -q -o APT::Update::Error-Mode=any update >/dev/null; do
    i=$((i + 1)); [ $i -lt 5 ] || exit 1
    sleep 30
  done
fi
r=$(apt-cache show --no-all-versions "linux-image-cloud-$(dpkg --print-architecture)" |
  sed -n 's/^Depends:.*linux-image-\([^ ,]*\).*/\1/p')
[ -n "$r" ] || { echo "newest-kernel.sh: no kernel in apt's lists" >&2; exit 1; }
echo "$r $(date +%s)" > "$f.new"
mv "$f.new" "$f"
E
chmod 0755 /usr/local/lib/sekivm/newest-kernel.sh
cat > /etc/systemd/system/sekivm-newest-kernel.service <<'E'
[Unit]
Description=Which kernel Debian has now
[Service]
Type=oneshot
ExecStart=/usr/local/lib/sekivm/newest-kernel.sh
Nice=10
TimeoutStartSec=15min
E
cat > /etc/systemd/system/sekivm-newest-kernel.timer <<'E'
[Unit]
Description=Which kernel Debian has now
[Timer]
OnBootSec=5min
OnUnitInactiveSec=1h
RandomizedDelaySec=5min
[Install]
WantedBy=timers.target
E
systemctl enable -q sekivm-newest-kernel.timer
/usr/local/lib/sekivm/newest-kernel.sh --now

# A direct boot from a disk without the kernel's modules would come up without vsock, so without
# a word to the host. The initrd says so on the console and powers off, which ends the VMM (a reset
# ends OpenVMM, but vfkit starts the VM again by itself).
cat > /etc/initramfs-tools/scripts/local-bottom/sekivm-modules <<'E'
#!/bin/sh
case ${1:-} in prereqs) exit 0 ;; esac
case " $(cat /proc/cmdline) " in *" sekivm.boot=direct "*) ;; *) exit 0 ;; esac
r=$(uname -r)
[ -e "$rootmnt/usr/lib/modules/$r/modules.dep" ] && exit 0
echo "sekivm: this disk has no modules for $r, the kernel booted directly: build the image again" > /dev/console
sleep 1
poweroff -f
# never on with the boot, should that fail
while :; do sleep 60; done
E
chmod 0755 /etc/initramfs-tools/scripts/local-bottom/sekivm-modules
update-initramfs -u -k "$rel"

out=/var/lib/sekivm/boot
rm -rf "$out"; install -d "$out"
# arm64's vmlinuz is gzip and the VMMs load only the raw Image; x86_64's bzImage passes unchanged
zcat -f "/boot/vmlinuz-$rel" > "$out/vmlinuz"
cp "/boot/initrd.img-$rel" "$out/initrd.img"
root=$(findmnt -n -o PARTUUID /)
[ -n "$root" ] || { echo "no PARTUUID of the root partition" >&2; exit 1; }
sum() { sha256sum "$1" | cut -d' ' -f1; }
echo "RELEASE=$rel ROOT=$root KERNEL=$(sum "$out/vmlinuz") INITRD=$(sum "$out/initrd.img") BASE=$base" > "$out/info"
