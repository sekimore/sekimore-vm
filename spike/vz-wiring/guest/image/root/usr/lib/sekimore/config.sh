#!/bin/bash
# sekimore-config.service, early in boot: this VM's config disk (a tar: vm.env, role.env,
# authorized_keys) -> hostname, systemd-networkd files, ssh keys, the role's env; the data
# disk -> /var/lib/sekimore/data, formatted on the VM's first boot. See README "The contract".
set -u
C=/run/sekimore/config
mkdir -p "$C" /etc/spike
console() { if [ -c /dev/hvc0 ]; then echo "$*" > /dev/hvc0; fi; echo "$*"; }
# by_id <id> <fallback>: the virtio disk the host named (vfkit deviceId=), else by position
by_id() {
  for s in /sys/block/vd*/serial; do
    if [ "$(cat "$s" 2>/dev/null)" = "$1" ]; then echo "/dev/$(basename "$(dirname "$s")")"; return 0; fi
  done
  echo "$2"
}
cfg=$(by_id sekimore-config /dev/vdb)
if ! tar -xf "$cfg" -C "$C" 2>/dev/null || [ ! -f "$C/vm.env" ]; then
  console "SPIKE config.failed no config tar on $cfg"
  exit 1
fi
# shellcheck source=/dev/null
. "$C/vm.env"
install -m 0644 "$C/role.env" /etc/spike/env
# shellcheck source=/dev/null
. /etc/spike/env
# shellcheck source=/dev/null
. /opt/spike/common.sh
say "$SPIKE_VM.boot uptime=$(up)"

echo "$SEKIMORE_HOSTNAME" > /etc/hostname
hostname "$SEKIMORE_HOSTNAME"

mkdir -p /run/systemd/network
for nic in $SEKIMORE_NICS; do
  mv=SEKIMORE_NIC_${nic}_MAC; av=SEKIMORE_NIC_${nic}_ADDR; gv=SEKIMORE_NIC_${nic}_GW
  {
    echo "[Match]"
    echo "MACAddress=${!mv}"
    echo "[Network]"
    if [ "${!av}" = dhcp ]; then echo "DHCP=ipv4"; else echo "Address=${!av}"; fi
    [ -n "${!gv:-}" ] && echo "Gateway=${!gv}"
    echo "LinkLocalAddressing=no"
    echo "IPv6AcceptRA=no"
  } > "/run/systemd/network/10-sekimore-$nic.network"
done
[ -n "${SEKIMORE_DNS:-}" ] && echo "nameserver $SEKIMORE_DNS" > /etc/resolv.conf

for h in /root /home/debian; do
  install -d -m 0700 "$h/.ssh"
  install -m 0600 "$C/authorized_keys" "$h/.ssh/authorized_keys"
done
chown -R debian:debian /home/debian/.ssh
[ -f /etc/ssh/ssh_host_ed25519_key ] || ssh-keygen -q -t ed25519 -N '' -f /etc/ssh/ssh_host_ed25519_key

data=$(by_id sekimore-data /dev/vdc)
fmt=
if ! blkid -p "$data" >/dev/null 2>&1; then
  t=$(up)
  mkfs.ext4 -q -L sekimore-data "$data" && fmt=" (formatted on this first boot in $(since "$t")s)"
fi
mkdir -p /var/lib/sekimore/data
if ! mount -o noatime "$data" /var/lib/sekimore/data; then
  res config FAIL "cannot mount the data disk $data"
  console "SPIKE config.failed cannot mount the data disk $data"
  exit 1   # docker.service requires this unit: no store on the root clone by mistake
fi
res config PASS "config from $cfg, data disk $data on /var/lib/sekimore/data$fmt, at $(up)s"
