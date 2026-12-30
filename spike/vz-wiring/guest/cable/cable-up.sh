#!/bin/bash
# CABLE=vsock (Issues #43, #59): the wires over vsock, run by cloud-init before the VM's setup
# script (gw-setup.sh, onevm/zone-setup.sh), which finds each wire's NIC by its MAC.
#   - Installs sekivm-cable (spike/win-cable, linux/arm64) from the seed ISO.
#   - One forwarder per wire (sekivm-fwd@<wire>, enabled: back after a restart): a TAP device
#     wire-<x> with the wire's MAC <-> vsock CID 2 port <p>. vfkit hands that connection to the
#     host relay's unix socket. The TAP stands where the socketpair NIC was; a TAP moved into a
#     gateway's or a container's netns keeps working while its forwarder runs.
#   - The zone VM bootstraps over its first wire: the TAP gets the address, then the default
#     route and the resolver (CABLE_BOOT), as the socketpair NIC got them from netplan.
# Env (/etc/spike/cable.env): CABLE_WIRES ("dev,port,mac,addr ..."; addr may be empty) CABLE_MTU
#   CABLE_BOOT (the bootstrap gateway, zone VM only). One row per wire: <vm>.cable.<x>.
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/cable.env

fail_all() {
  for _w in $CABLE_WIRES; do res "cable.${_w%%,*}" FAIL "$1"; done
  exit 1
}

seed=$(blkid -t TYPE=iso9660 -o device 2>/dev/null | head -n 1)
[ -n "$seed" ] || fail_all "no seed ISO (iso9660) to install sekivm-cable from"
mkdir -p /mnt/spike-seed
mount -o ro "$seed" /mnt/spike-seed || fail_all "mount $seed failed"
install -m 0755 /mnt/spike-seed/sekivm-cable /usr/local/bin/sekivm-cable
rc=$?
umount /mnt/spike-seed
[ $rc = 0 ] || fail_all "sekivm-cable is not on the seed ISO ($seed)"

printf 'tun\nvmw_vsock_virtio_transport\n' > /etc/modules-load.d/spike-cable.conf
modprobe tun 2>/dev/null
modprobe vmw_vsock_virtio_transport 2>/dev/null

mkdir -p /etc/sekivm
cat > /etc/systemd/system/sekivm-fwd@.service <<'EOF'
[Unit]
Description=sekimore-vm spike: the forwarder of %i (TAP %i <-> vsock to the Mac's relay)
After=local-fs.target
Before=network.target

[Service]
EnvironmentFile=/etc/sekivm/%i.env
RuntimeDirectory=sekivm
RuntimeDirectoryPreserve=yes
ExecStart=/usr/local/bin/sekivm-cable fwd -connect vsock:2:${PORT} -dev %i -mac ${MAC} -addr=${ADDR} -mtu ${MTU} -state /run/sekivm/fwd-%i.state
Restart=always
RestartSec=1
StartLimitIntervalSec=0

[Install]
WantedBy=multi-user.target
EOF
units=
for w in $CABLE_WIRES; do
  IFS=, read -r dev port mac addr <<EOW
$w
EOW
  printf 'PORT=%s\nMAC=%s\nADDR=%s\nMTU=%s\n' "$port" "$mac" "$addr" "${CABLE_MTU:-65520}" > "/etc/sekivm/$dev.env"
  units="$units sekivm-fwd@$dev.service"
done
systemctl daemon-reload
# shellcheck disable=SC2086 # a list of units
systemctl enable -q --now $units || true

# fwd_state <dev>: the forwarder's state line ("connected connects=1 tx=..")
fwd_state() { cat "/run/sekivm/fwd-$1.state" 2>/dev/null; }
# shellcheck disable=SC2329 # called through wait_for
fwd_up() { case $(fwd_state "$1") in connected*) return 0 ;; esac; return 1; }
for w in $CABLE_WIRES; do
  IFS=, read -r dev port mac addr <<EOW
$w
EOW
  x=${dev#wire-}
  t=$(up)
  if ! wait_for 30 if_by_mac "$mac"; then
    res "cable.$x" FAIL "no TAP with $mac after 30s: $(systemctl is-active "sekivm-fwd@$dev") $(journalctl -u "sekivm-fwd@$dev" -n 2 --no-pager -o cat 2>/dev/null | tr '\n' ' ' | cut -c1-200)"
    continue
  fi
  # the forwarder writes its state every second; the relay may not have the other side yet
  if wait_for 60 fwd_up "$dev"; then
    res "cable.$x" PASS "TAP $dev ($mac) <-> vsock 2:$port, connected to the relay $(since "$t")s after the start: $(fwd_state "$dev")"
  else
    res "cable.$x" FAIL "TAP $dev ($mac) up, but no stream to the relay (vsock 2:$port) within 60s: $(fwd_state "$dev"); $(journalctl -u "sekivm-fwd@$dev" -n 2 --no-pager -o cat 2>/dev/null | tr '\n' ' ' | cut -c1-200)"
  fi
done

if [ -n "${CABLE_BOOT:-}" ]; then
  first=${CABLE_WIRES%% *}
  bdev=${first%%,*}
  ip route replace default via "$CABLE_BOOT" dev "$bdev" 2>/dev/null
  # no netplan for a TAP: the resolver the socketpair NIC got from netplan, by hand
  rm -f /etc/resolv.conf
  echo "nameserver $CABLE_BOOT" > /etc/resolv.conf
fi
exit 0
