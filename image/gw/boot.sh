#!/bin/bash
# The gw VM image's boot and shutdown (Issue #80), run by provision.sh as root at the end of the
# provisioning boot. Its last step leaves what the host boots directly (crates/vmm/src/boot.rs)
# in /var/lib/sekivm/boot: vmlinuz, initrd.img, and "info" with RELEASE, ROOT (the root partition's
# UUID) and both sha256. The host takes them once, now, and never reads them from this disk again.
set -eu
rel=$(uname -r)

# systemd reads /proc/self/mountinfo at most 5 times in a second, then not for the rest of it. A
# boot mounts more than that at once, so /boot/efi, and all that needs local-fs.target, waited
# 0.5 to 0.8 s for nothing.
install -d /etc/systemd/system.conf.d
cat > /etc/systemd/system.conf.d/sekivm-boot.conf <<'E'
[Manager]
ManagerEnvironment=SYSTEMD_DEFAULT_MOUNT_RATE_LIMIT_BURST=1000
E

# unattended-upgrades.service keeps a shutdown from cutting an upgrade short: it holds a logind
# delay lock and waits for a running unattended-upgrade. With none running it still takes 0.5 to
# 3 s to let go. Upgrades run only in apt-daily-upgrade.service, so it runs for as long as that
# does, instead of always.
systemctl disable unattended-upgrades.service
install -d /etc/systemd/system/apt-daily-upgrade.service.d
cat > /etc/systemd/system/apt-daily-upgrade.service.d/sekivm-shutdown.conf <<'E'
[Service]
ExecStartPre=/usr/bin/systemctl start unattended-upgrades.service
ExecStopPost=-/usr/bin/systemctl stop --no-block unattended-upgrades.service
E
systemctl daemon-reload

# The kernel comes with the image: a newer one installed here would not be what boots.
kernels=$(dpkg-query -W -f '${db:Status-Abbrev} ${Package}\n' 'linux-image-*' | sed -n 's/^ii *//p')
# shellcheck disable=SC2086 # a list of packages
apt-mark hold $kernels

# A direct boot from a disk without the kernel's modules would come up without vsock, so without
# a word to the host. The initrd says so on the console and resets, which ends the VMM.
cat > /etc/initramfs-tools/scripts/local-bottom/sekivm-modules <<'E'
#!/bin/sh
case ${1:-} in prereqs) exit 0 ;; esac
case " $(cat /proc/cmdline) " in *" sekivm.boot=direct "*) ;; *) exit 0 ;; esac
r=$(uname -r)
[ -e "$rootmnt/usr/lib/modules/$r/modules.dep" ] && exit 0
echo "sekivm: this disk has no modules for $r, the kernel booted directly: build the image again" > /dev/console
sleep 1
reboot -f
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
echo "RELEASE=$rel ROOT=$root KERNEL=$(sum "$out/vmlinuz") INITRD=$(sum "$out/initrd.img")" > "$out/info"
