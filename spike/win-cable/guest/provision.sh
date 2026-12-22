#!/bin/bash
# First boot of a gw VM or zone VM (OpenVMM's consomme NIC is attached for this boot only):
# install the cable's guest side from the seed, and iperf3 and ping from Debian, then tell the host.
# The host polls /var/lib/sekivm/provisioned over the control channel and powers the VM off.
# The measured boot has no NIC: the forwarder's TAP device (cable0) is the only link.
set -u
mkdir -p /var/lib/sekivm /var/log
exec > >(tee -a /var/log/sekivm-provision.log > /dev/console) 2>&1
log() { echo "sekivm: $*"; }
fail() { log "FAIL $*"; echo "FAIL $*" > /var/lib/sekivm/provisioned; exit 1; }

# shellcheck source=/dev/null
. /etc/sekivm/cable.env
log "provisioning $VM ($ADDR, $MAC, mtu $MTU), kernel $(uname -r)"

dev=$(blkid -L CIDATA 2>/dev/null || blkid -L cidata 2>/dev/null) || fail "no seed disk (label CIDATA)"
mkdir -p /mnt/seed
mount -o ro "$dev" /mnt/seed || fail "mount $dev"
install -m 0755 /mnt/seed/sekivm-cable /usr/local/bin/sekivm-cable || fail "install sekivm-cable"
umount /mnt/seed

printf 'tun\nvmw_vsock_virtio_transport\n' > /etc/modules-load.d/sekivm.conf
modprobe tun || fail "modprobe tun"
modprobe vmw_vsock_virtio_transport || fail "modprobe vmw_vsock_virtio_transport"

cat > /etc/systemd/system/sekivm-serve.service <<'EOF'
[Unit]
Description=sekimore-vm spike: control channel (vsock 1025)
After=local-fs.target

[Service]
ExecStart=/usr/local/bin/sekivm-cable serve -listen vsock:1025
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF

cat > /etc/systemd/system/sekivm-fwd.service <<'EOF'
[Unit]
Description=sekimore-vm spike: the cable's forwarder (cable0 <-> vsock 1024 on the host)
After=local-fs.target

[Service]
EnvironmentFile=/etc/sekivm/cable.env
RuntimeDirectory=sekivm
ExecStart=/usr/local/bin/sekivm-cable fwd -connect vsock:2:1024 -dev cable0 -mac ${MAC} -addr ${ADDR} -mtu ${MTU} -state /run/sekivm/fwd.state
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable sekivm-serve.service sekivm-fwd.service || fail "systemctl enable"
systemctl start sekivm-serve.service

ok=
for i in 1 2 3 4 5; do
  if apt-get -q update && DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends iperf3 iputils-ping; then
    ok=1; break
  fi
  log "apt attempt $i failed"; sleep 5
done
[ -n "$ok" ] || fail "apt-get install iperf3 iputils-ping"

# The measured boot has no NIC: do not wait for one, and cloud-init has done its work.
systemctl mask systemd-networkd-wait-online.service 2>/dev/null
touch /etc/cloud/cloud-init.disabled
sync
echo "ok $(iperf3 --version | head -n 1)" > /var/lib/sekivm/provisioned
log "provisioned"
