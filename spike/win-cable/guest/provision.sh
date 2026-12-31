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

# For this script and the images' (image/*/provision.sh, boot.sh): the host's way out can be gone for
# minutes, and what needs it then fails at once, as a name can come back as not found.
#   again <tries> <command...>   until it succeeds. While Debian's mirror cannot be reached it waits, and
#                                that counts as no try; after 10 minutes of waiting it gives up.
#                                It says so in AGAIN_LOG, or on stderr
#   no_network                   for the reason of a failure: since when there is no network, or nothing
install -d /usr/local/lib/sekivm
cat > /usr/local/lib/sekivm/again.sh <<'EOF'
again_says() { if [ -n "${AGAIN_LOG:-}" ]; then echo "sekivm: $*" >> "$AGAIN_LOG"; else echo "sekivm: $*" >&2; fi; }
again() {
  local left=$1 waited=0 since from
  shift
  while :; do
    if "$@"; then return 0; fi
    since= from=$SECONDS
    until timeout 10 bash -c 'exec 3<>/dev/tcp/deb.debian.org/443' 2>/dev/null; do
      if [ -z "$since" ]; then
        since=$(date -u +%T)
        again_says "no network since $since UTC: waiting for deb.debian.org"
        echo "$since" > /run/sekivm-no-network
      fi
      [ $((waited + SECONDS - from)) -lt 600 ] || return 1
      sleep 5
    done
    if [ -n "$since" ]; then
      rm -f /run/sekivm-no-network
      waited=$((waited + SECONDS - from))
      again_says "the network is back at $(date -u +%T) UTC"
    else
      left=$((left - 1))
    fi
    [ $left -gt 0 ] || return 1
    again_says "again: $1"
    sleep 5
  done
}
no_network() {
  [ ! -s /run/sekivm-no-network ] || echo "; the VM has no network since $(cat /run/sekivm-no-network) UTC: does this computer reach https://deb.debian.org? Once it does, run the same command again: this image starts over, a finished one is kept"
}
EOF
. /usr/local/lib/sekivm/again.sh

# shellcheck source=/dev/null
. /etc/sekivm/cable.env
WIRES=${WIRES:-}
log "provisioning $VM (${WIRES:-${ADDR:-} ${MAC:-}}, mtu $MTU), kernel $(uname -r)"

dev=$(blkid -L CIDATA 2>/dev/null || blkid -L cidata 2>/dev/null) || fail "no seed disk (label CIDATA)"
mkdir -p /mnt/seed
mount -o ro "$dev" /mnt/seed || fail "mount $dev"
install -m 0755 /mnt/seed/sekivm-cable /usr/local/bin/sekivm-cable || fail "install sekivm-cable"
# onevm: spike/vz-wiring's guest scripts (gw-setup.sh, onevm/, sync/) for /opt/spike
if [ -f /mnt/seed/spike.tar ]; then
  mkdir -p /opt/spike
  tar -xf /mnt/seed/spike.tar -C /opt/spike --no-same-owner || fail "unpack spike.tar"
fi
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

units=sekivm-serve.service
if [ -z "$WIRES" ]; then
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
  units="$units sekivm-fwd.service"
else
  # onevm: one forwarder per cable (TAP wire-<name>, vsock <port>); a TAP that zone-setup.sh or
  # gw-setup.sh moved into a container stays there while its forwarder lives
  cat > /etc/systemd/system/sekivm-fwd@.service <<'EOF'
[Unit]
Description=sekimore-vm spike: the forwarder of wire %i (TAP wire-%i <-> vsock on the host)
After=local-fs.target

[Service]
EnvironmentFile=/etc/sekivm/wire-%i.env
RuntimeDirectory=sekivm
RuntimeDirectoryPreserve=yes
ExecStart=/usr/local/bin/sekivm-cable fwd -connect vsock:2:${PORT} -dev wire-%i -mac ${MAC} -addr=${ADDR} -mtu ${MTU} -state /run/sekivm/fwd-%i.state
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF
  for w in $WIRES; do
    IFS=: read -r name port m1 m2 m3 m4 m5 m6 addr <<EOW
$w
EOW
    printf 'PORT=%s\nMAC=%s:%s:%s:%s:%s:%s\nADDR=%s\nMTU=%s\n' "$port" "$m1" "$m2" "$m3" "$m4" "$m5" "$m6" "$addr" "$MTU" > "/etc/sekivm/wire-$name.env"
    units="$units sekivm-fwd@$name.service"
  done
  # a heartbeat on COM1 every second: the snapshot probe reads it to see where a restored VM is
  install -d /usr/local/lib/sekivm
  cat > /usr/local/lib/sekivm/heartbeat.sh <<'EOF'
#!/bin/sh
# COM1: ttyS0 on x86_64, the PL011 (ttyAMA0) on arm64
tty=/dev/ttyS0
[ "$(uname -m)" = aarch64 ] && tty=/dev/ttyAMA0
while :; do echo "SEKIVM-HB $(cut -d' ' -f1 /proc/uptime) $(date +%s)" > $tty; sleep 1; done
EOF
  chmod 0755 /usr/local/lib/sekivm/heartbeat.sh
  cat > /etc/systemd/system/sekivm-heartbeat.service <<'EOF'
[Unit]
Description=sekimore-vm spike: heartbeat on COM1

[Service]
ExecStart=/usr/local/lib/sekivm/heartbeat.sh
Restart=always

[Install]
WantedBy=multi-user.target
EOF
  units="$units sekivm-heartbeat.service"
  # the folder sync's agent: the host starts it (systemd-run, as /srv/work's owner) once Incus is set up
fi

systemctl daemon-reload
# shellcheck disable=SC2086 # a list of units
systemctl enable $units || fail "systemctl enable"
systemctl start sekivm-serve.service

# Now and then a connection to Debian's mirrors stalls: apt then waits for its timeout, 30 s, and goes on
printf 'Acquire::%s::Timeout "10";\n' http https > /etc/apt/apt.conf.d/90sekivm-timeout
up=$(cut -d. -f1 /proc/uptime); t0=$(date +%s)
packages() { apt-get -q update && DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends iperf3 iputils-ping ${WIRES:+socat python3 jq}; }
again 5 packages || fail "apt-get install iperf3 iputils-ping${WIRES:+ socat python3 jq}$(no_network)"
apt_s=$(($(date +%s) - t0))

# The measured boot has no NIC: do not wait for one, and cloud-init has done its work.
systemctl mask systemd-networkd-wait-online.service 2>/dev/null
touch /etc/cloud/cloud-init.disabled
sync
echo "ok $(iperf3 --version | head -n 1); apt ${apt_s}s, from ${up}s after the boot" > /var/lib/sekivm/provisioned
log "provisioned"
