#!/bin/bash
# The zone VM image, on top of the guest provisioning (spike/win-cable/guest/provision.sh: the
# forwarders and the control channel). Runs once as root in the provisioning boot, while the VM
# still has its NAT NIC (the zone VM has no NIC afterwards; its only links are the wires).
#
# Incus with two unprivileged system containers, sandbox (wire a) and trusted (wire b):
#   - each with its own uid range (security.idmap.isolated), nesting for its own dockerd (DinD),
#     no guest API, limits on memory, CPU, processes and its root's size (a btrfs pool's quota)
#   - /srv/work at /work in both, idmapped (shift), from a nosuid,nodev mount of the VM: the flags
#     come with the bind mount
#   - AF_VSOCK denied: by AppArmor (raw.apparmor), whichever call asks for the socket, and by one
#     more rule in Incus's generated seccomp policy (raw.seccomp); nested containers inherit both
#   - everything a container needs at start is its config, not set at run time: its wire's TAP as
#     eth0 (nictype=physical), eth0's address and default route (raw.lxc lxc.net.0.ipv4.*), and
#     /etc/resolv.conf in its root before its first start, so its dockerd starts with the gateway
#     as DNS
# The wires' TAPs are persistent: sekivm-wire-taps.service creates them at boot, down, and
# sekivm-zones.service then starts the containers, which take them (boot.autostart=false: not
# Incus). A wire's forwarder attaches to its TAP inside the container's network namespace, never
# in the VM's. So a forwarder that ends leaves eth0, its address and its routes in place, and the
# next one attaches again; a container restart moves the TAP to the VM (down) and back while the
# forwarder holds it. A gw VM restart does not reach this side: the relay on the host keeps the
# forwarder's connection.
# The wires: /etc/sekivm/wire-<name>.env (PORT, MAC, MTU) from the guest provisioning; this adds
# CT, the wire's container. The zone side gets no address in the VM.
# Writes "ok <detail>" or "FAIL <why>" to /var/lib/sekivm/zone-image; the log is
# /var/log/sekivm-zone-image.log.
set -u
out=/var/lib/sekivm/zone-image
mkdir -p /var/lib/sekivm
rm -f "$out"
trap '[ -s "$out" ] || echo "FAIL exited early (line $LINENO)" > "$out"' EXIT
exec >> /var/log/sekivm-zone-image.log 2>&1
log() { echo "zone-image: $*"; }
fail() { log "FAIL $*"; echo "FAIL $*" > "$out"; exit 1; }
t0=$(date +%s)

# the containers: name, wire, n (10.100.n.0/24), memory, CPUs, processes, root size
CONTAINERS="sandbox:a:1 trusted:b:2"
CT_MEM=768MiB CT_CPUS=2 CT_PROCS=2000 CT_DISK=3GiB POOL_SIZE=8GiB
# AF_VSOCK, by which a container could reach the other wire's relay on the host. AppArmor judges
# where the kernel makes the socket. seccomp alone is not enough: it does not see io_uring's
# IORING_OP_SOCKET, and LXC drops the rule for x86's 32-bit calls without a word (libseccomp has
# only a pseudo number for "socket" there, and LXC takes that as "not on this architecture")
VSOCK_AA='deny network vsock,'
# and seccomp, so that socket() fails as on a kernel without vsock: AF_VSOCK (40), EAFNOSUPPORT
# (97). LXC's syntax; raw.seccomp replaces Incus's whole policy, so it is the generated one plus this
VSOCK_DENY='socket errno 97 [0,40,SCMP_CMP_EQ]'
IMG=sekivm-zone

for c in $CONTAINERS; do
  w=$(echo "$c" | cut -d: -f2)
  [ -f "/etc/sekivm/wire-$w.env" ] || fail "no /etc/sekivm/wire-$w.env: the guest provisioning did not run with wire $w"
  # the wire's container, for its forwarder; no address in the VM
  sed -i '/^CT=/d; s/^ADDR=.*/ADDR=/' "/etc/sekivm/wire-$w.env"
  echo "CT=${c%%:*}" >> "/etc/sekivm/wire-$w.env"
done

pkgs="incus-base mmdebstrap btrfs-progs apparmor jq curl ca-certificates"
ok=
for i in 1 2 3 4 5; do
  # shellcheck disable=SC2086 # a list of packages
  if apt-get -q update && DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends $pkgs; then
    ok=1; break
  fi
  log "apt attempt $i failed"; sleep 5
done
[ -n "$ok" ] || fail "apt-get install $pkgs"
t_apt=$(date +%s)

# what Incus and the containers' dockerd need from the kernel (the containers cannot load modules)
MODULES="overlay br_netfilter bridge veth nf_tables nft_compat nft_chain_nat nft_ct nft_masq nf_nat
nf_conntrack x_tables ip_tables iptable_filter iptable_nat ip6_tables ip6table_filter ip6table_nat
xt_conntrack xt_MASQUERADE xt_addrtype xt_nat xt_tcpudp xt_mark xt_comment btrfs"
missing=
for m in $MODULES; do modprobe "$m" 2>/dev/null || missing="$missing $m"; done
# shellcheck disable=SC2086 # one module per line
printf '%s\n' $MODULES > /etc/modules-load.d/sekivm-zone.conf
[ -z "$missing" ] || log "modules not loaded:$missing"

# one subordinate range for root: Incus gives each isolated container its own slice of it
for f in /etc/subuid /etc/subgid; do grep -q '^root:' "$f" 2>/dev/null || echo 'root:1000000:1000000000' >> "$f"; done
systemctl enable incus.service incus.socket >/dev/null 2>&1
systemctl restart incus.service >/dev/null 2>&1
ok=
for _ in $(seq 60); do incus admin waitready --timeout 5 >/dev/null 2>&1 && { ok=1; break; }; sleep 1; done
[ -n "$ok" ] || fail "incusd did not answer: $(journalctl -u incus -n 3 --no-pager | tr '\n' ' ' | cut -c1-200)"
# a btrfs pool in a sparse loop file: its quotas bound each container's root
if ! incus storage show default >/dev/null 2>&1; then
  incus storage create default btrfs size="$POOL_SIZE" >/dev/null 2>/tmp/sekivm-pool.err \
    || fail "incus storage create default btrfs: $(tail -n 1 /tmp/sekivm-pool.err | cut -c1-160)"
fi
incus profile device get default root pool >/dev/null 2>&1 || incus profile device add default root disk path=/ pool=default >/dev/null \
  || fail "adding the root disk to the default profile"
t_incus=$(date +%s)

# the containers' image: Debian with systemd, docker, git, python3 and busybox-static (the rows'
# probes and nested container), built here from deb.debian.org for this VM's architecture
img=/var/lib/sekivm-image
rm -rf "$img" && mkdir -p "$img/meta"
incus image delete "$IMG" >/dev/null 2>&1
# shellcheck disable=SC2016 # "$1" in a hook is mmdebstrap's, the root of the new tree
mmdebstrap --variant=minbase \
  --include=systemd,systemd-sysv,dbus,iproute2,iputils-ping,netcat-openbsd,curl,ca-certificates,procps,git,docker.io,docker-cli,apparmor,python3,busybox-static \
  --customize-hook='chroot "$1" useradd -m -u 1000 -U -s /bin/bash -G docker dev' \
  --customize-hook='mkdir -p "$1/etc/docker" && echo "{\"default-address-pools\": [{\"base\": \"172.29.0.0/16\", \"size\": 24}], \"bip\": \"172.30.0.1/24\"}" > "$1/etc/docker/daemon.json"' \
  --customize-hook='rm -f "$1/etc/resolv.conf" "$1/etc/hostname"' \
  trixie "$img/rootfs.tar" http://deb.debian.org/debian > /var/log/sekivm-mmdebstrap.log 2>&1 \
  || fail "mmdebstrap: $(tail -n 1 /var/log/sekivm-mmdebstrap.log | cut -c1-200)"
printf 'architecture: %s\ncreation_date: %s\nproperties:\n  os: debian\n  release: trixie\n  description: sekimore-vm zone container\n' \
  "$(uname -m)" "$(date +%s)" > "$img/meta/metadata.yaml"
tar -C "$img/meta" -czf "$img/meta.tar.gz" metadata.yaml
size=$(du -m "$img/rootfs.tar" | cut -f1)
incus image import "$img/meta.tar.gz" "$img/rootfs.tar" --alias "$IMG" >/dev/null || fail "incus image import"
rm -rf "$img"
t_image=$(date +%s)

# /work: a folder of the VM disk, a mount of its own with nosuid,nodev
mkdir -p /srv/work /var/lib/sekivm-vm-canary
chown 1000:1000 /srv/work
cat > /etc/systemd/system/srv-work.mount <<'EOF'
[Unit]
Description=sekimore-vm: /srv/work without setuid or device files (the containers' /work)
Before=incus.service

[Mount]
What=/srv/work
Where=/srv/work
Type=none
Options=bind,nosuid,nodev

[Install]
WantedBy=local-fs.target
EOF
systemctl daemon-reload
systemctl enable --now srv-work.mount >/dev/null 2>&1 || fail "srv-work.mount: $(systemctl status srv-work.mount --no-pager 2>&1 | tail -n 2 | tr '\n' ' ')"
case ,$(findmnt -no OPTIONS /srv/work), in *,nosuid,*nodev,*|*,nodev,*nosuid,*) ;; *) fail "/srv/work is not nosuid,nodev: $(findmnt -no OPTIONS /srv/work)" ;; esac

# start_log <c>: why it did not start, into the log
start_log() {
  { echo "== incus start $1"; cat /tmp/sekivm-start.err; echo "== incus info --show-log $1"
    incus info --show-log "$1" 2>&1 | tail -n 30
    echo "== /run/incus/$1/lxc.conf"; grep -E '^lxc\.(net|seccomp|idmap|mount\.entry)' "/run/incus/$1/lxc.conf" 2>&1
  } >> /var/log/sekivm-zone-image.log
}
started() { [ "$(incus list "$1" -c s -f csv 2>/dev/null)" = RUNNING ]; }

for c in $CONTAINERS; do
  IFS=: read -r name w n <<EOF
$c
EOF
  incus delete -f "$name" >/dev/null 2>&1
  # nesting: docker inside; the mknod / setxattr interception: what docker's overlay2 and image
  # unpacking need
  incus init "$IMG" "$name" -c security.nesting=true \
    -c security.syscalls.intercept.mknod=true -c security.syscalls.intercept.setxattr=true \
    -c security.idmap.isolated=true -c security.guestapi=false -c boot.autostart=false \
    -c raw.apparmor="$VSOCK_AA" -c limits.memory="$CT_MEM" -c limits.cpu="$CT_CPUS" -c limits.processes="$CT_PROCS" \
    >/tmp/sekivm-init.err 2>&1 || fail "incus init $name: $(tail -n 1 /tmp/sekivm-init.err | cut -c1-160)"
  incus config device override "$name" root size="$CT_DISK" >/dev/null 2>/tmp/sekivm-quota.err \
    || fail "root size $CT_DISK for $name: $(tail -n 1 /tmp/sekivm-quota.err | cut -c1-160)"
  incus config device add "$name" work disk source=/srv/work path=/work shift=true >/dev/null || fail "adding /work to $name"
  # its DNS, before anything in it starts: the gateway on its wire
  printf 'nameserver 10.100.%s.1\n' "$n" > /tmp/sekivm-resolv
  incus file push --mode 0644 /tmp/sekivm-resolv "$name/etc/resolv.conf" >/dev/null || fail "resolv.conf into $name"
  echo "$name" > /tmp/sekivm-name
  incus file push --mode 0644 /tmp/sekivm-name "$name/etc/sekivm-container" >/dev/null || fail "/etc/sekivm-container into $name"
  incus file push --mode 0644 /tmp/sekivm-name "$name/etc/hostname" >/dev/null || fail "/etc/hostname into $name"
done

# Incus's seccomp policy for these containers, from a first start of one without its NIC (no TAP
# yet in this boot) and without raw.seccomp; then the vsock rule on both
first=sandbox
incus start "$first" </dev/null 2>/tmp/sekivm-start.err || { start_log "$first"; fail "first start of $first: $(tail -n 1 /tmp/sekivm-start.err | cut -c1-160)"; }
head -n 1 "/var/lib/incus/security/seccomp/$first" 2>/dev/null | grep -qx 2 || fail "no generated seccomp policy of $first (/var/lib/incus/security/seccomp/$first)"
{ cat "/var/lib/incus/security/seccomp/$first"; echo "$VSOCK_DENY"; } > /var/lib/sekivm/zone-seccomp
incus stop -f "$first" </dev/null
for c in $CONTAINERS; do incus config set "${c%%:*}" raw.seccomp="$(cat /var/lib/sekivm/zone-seccomp)" </dev/null || fail "raw.seccomp on ${c%%:*}"; done

# the wires' TAPs: persistent, down, without an address, before the containers start
# udev must not give the TAPs a MAC of its own (MACAddressPolicy=persistent) after ours
{ echo '# sekimore-vm: the wires keep the MAC wire-tap.sh gives them'; echo '[Match]'; echo 'OriginalName=wire-*'; echo; echo '[Link]'; echo 'MACAddressPolicy=none'; } \
  > /etc/systemd/network/10-sekivm-wire.link
install -d /usr/local/lib/sekivm
cat > /usr/local/lib/sekivm/wire-tap.sh <<'EOF'
#!/bin/sh
# wire-tap.sh <wire>: creates the wire's TAP in the VM's namespace unless it is there
set -eu
MAC=$(sed -n 's/^MAC=//p' "/etc/sekivm/wire-$1.env"); MTU=$(sed -n 's/^MTU=//p' "/etc/sekivm/wire-$1.env")
[ ! -e "/sys/class/net/wire-$1" ] || exit 0
ip tuntap add dev "wire-$1" mode tap
ip link set dev "wire-$1" address "$MAC" mtu "$MTU"
EOF
cat > /usr/local/lib/sekivm/wire-fwd.sh <<'EOF'
#!/bin/sh
# wire-fwd.sh <wire>: the wire's forwarder, on eth0 in the wire's container. The container is the
# one Incus names, never one found by a MAC: a container's root can set any MAC. When the TAP is
# gone (the container's root can delete eth0), makes a new one for the container's next start.
set -u
w=$1
. "/etc/sekivm/wire-$w.env"
gone=0 i=0
while [ $i -lt 60 ]; do
  pid=$(incus list "^$CT\$" -c p -f csv 2>/dev/null)
  case $pid in ''|0|*[!0-9]*) pid= ;; esac
  if [ -n "$pid" ] && [ -n "$(nsenter -t "$pid" -n ip -o link show dev eth0 type tun 2>/dev/null)" ]; then
    exec nsenter -t "$pid" -n /usr/local/bin/sekivm-cable fwd -connect "vsock:2:$PORT" -dev eth0 -mac "$MAC" -mtu "$MTU" -state "/run/sekivm/fwd-$w.state"
  fi
  if [ -e "/sys/class/net/wire-$w" ]; then gone=0; else gone=$((gone + 1)); fi
  # not at once: while a container starts, the TAP is in neither place that can be seen here
  if [ $gone -ge 10 ]; then
    echo "wire-$w is neither in the VM nor eth0 in $CT: a new one; restart $CT to take it" >&2
    /usr/local/lib/sekivm/wire-tap.sh "$w"
    gone=0
  fi
  echo disconnected > "/run/sekivm/fwd-$w.state"
  sleep 1; i=$((i + 1))
done
echo "$CT does not run with its wire as eth0" >&2
exit 1
EOF
chmod 0755 /usr/local/lib/sekivm/wire-tap.sh /usr/local/lib/sekivm/wire-fwd.sh
cat > /etc/systemd/system/sekivm-wire-taps.service <<'EOF'
[Unit]
Description=sekimore-vm: the wires' TAP devices for the containers (down, no address)
After=systemd-modules-load.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/local/lib/sekivm/wire-tap.sh a
ExecStart=/usr/local/lib/sekivm/wire-tap.sh b

[Install]
WantedBy=multi-user.target
EOF
install -d /etc/systemd/system/sekivm-fwd@.service.d
cat > /etc/systemd/system/sekivm-fwd@.service.d/sekivm-zone.conf <<'EOF'
# sekimore-vm zone VM: wire %i's TAP is eth0 in its container
[Unit]
After=incus.service sekivm-zones.service
# retried until the container runs, without giving up
StartLimitIntervalSec=0

[Service]
ExecStart=
ExecStart=/usr/local/lib/sekivm/wire-fwd.sh %i
EOF

# each container once with everything but the cable (no forwarder in this boot): the image proves
# here that the container starts with the vsock rules and the idmapped /work, takes its NIC, gets
# its address and route from its config, and runs dockerd
checks=
for c in $CONTAINERS; do
  IFS=: read -r name w n <<EOF
$c
EOF
  mac=$(sed -n 's/^MAC=//p' "/etc/sekivm/wire-$w.env"); mtu=$(sed -n 's/^MTU=//p' "/etc/sekivm/wire-$w.env")
  /usr/local/lib/sekivm/wire-tap.sh "$w" || fail "creating the TAP wire-$w"
  incus config device add "$name" eth0 nic nictype=physical parent="wire-$w" name=eth0 >/tmp/sekivm-nic.err 2>&1 \
    || fail "passing wire-$w ($mac) to $name: $(tail -n 1 /tmp/sekivm-nic.err | cut -c1-160)"
  # eth0's address and default route: LXC's own config of the NIC (its only one, index 0), applied
  # before the container's init runs
  incus config set "$name" raw.lxc="$(printf 'lxc.net.0.ipv4.address = 10.100.%s.2/24\nlxc.net.0.ipv4.gateway = 10.100.%s.1\n' "$n" "$n")" \
    >/tmp/sekivm-nic.err 2>&1 || fail "raw.lxc (eth0's address) on $name: $(tail -n 1 /tmp/sekivm-nic.err | cut -c1-160)"
  incus start "$name" </dev/null 2>/tmp/sekivm-start.err || { start_log "$name"; fail "$name did not start with the vsock rules: $(tail -n 1 /tmp/sekivm-start.err | cut -c1-160)"; }
  ok=
  for _ in $(seq 60); do incus exec "$name" -- true >/dev/null 2>&1 && { ok=1; break; }; sleep 1; done
  [ -n "$ok" ] || { start_log "$name"; fail "incus exec $name does not answer"; }
  a=$(incus exec "$name" -- ip -4 -o addr show dev eth0 2>&1 | awk '{ print $4 }' | tr '\n' ' ')
  r=$(incus exec "$name" -- ip -4 route show default 2>&1 | tr '\n' ' ')
  m=$(incus exec "$name" -- cat /sys/class/net/eth0/address /sys/class/net/eth0/mtu 2>&1 | tr '\n' ' ')
  wk=$(incus exec "$name" -- findmnt -no OPTIONS /work 2>&1)
  # shellcheck disable=SC2016 # perl's variables
  v=$(incus exec "$name" -- perl -e 'use Socket; socket(my $s, 40, SOCK_STREAM, 0) or die "$!\n"; print "open\n"' 2>&1)
  aa=$(cat "/proc/$(incus list "^$name\$" -c p -f csv)/attr/current" 2>&1 | tr -d '\0')
  ok=
  for _ in $(seq 120); do incus exec "$name" -- docker info >/dev/null 2>&1 && { ok=1; break; }; sleep 1; done
  if [ "$a" != "10.100.$n.2/24 " ] || ! echo "$r" | grep -q "default via 10.100.$n.1 dev eth0" || [ "$m" != "$mac $mtu " ]; then
    start_log "$name"; fail "$name's eth0 from its config: address '$a', route '$r', MAC and MTU '$m' (want 10.100.$n.2/24, default via 10.100.$n.1, $mac $mtu)"
  fi
  case ,$wk, in *,nosuid,*nodev,*|*,nodev,*nosuid,*) ;; *) fail "/work in $name: $wk (want nosuid,nodev)" ;; esac
  case $v in *'Address family not supported'*) ;; *) fail "socket(AF_VSOCK) in $name: '$v' (want EAFNOSUPPORT)" ;; esac
  case $aa in *'(enforce)'*) ;; *) fail "no enforced AppArmor profile on $name: '$aa'" ;; esac
  [ -n "$ok" ] || fail "dockerd in $name did not answer: $(incus exec "$name" -- docker info 2>&1 | tail -n 1 | cut -c1-120); $(incus exec "$name" -- journalctl -u docker -n 3 --no-pager 2>&1 | tr '\n' ' ' | cut -c1-200)"
  incus stop "$name" --timeout 30 </dev/null >/dev/null 2>&1 || incus stop -f "$name" </dev/null
  # stopped: the TAP is back in the VM, down
  ip -o link show dev "wire-$w" 2>/dev/null | grep -q 'state DOWN' || fail "wire-$w after $name stopped: '$(ip -o link show dev "wire-$w" 2>&1)'"
  checks="$checks $name: eth0 $a$m, /work nosuid,nodev, vsock refused, dockerd up;"
done

# at boot: the TAPs, the containers, then the forwarders
cat > /etc/systemd/system/sekivm-zones.service <<'EOF'
[Unit]
Description=sekimore-vm: the zone's containers, each on its wire's TAP
Wants=incus.service
Requires=srv-work.mount sekivm-wire-taps.service
After=incus.service srv-work.mount sekivm-wire-taps.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/bin/incus admin waitready --timeout 60
ExecStart=-/usr/bin/incus start sandbox
ExecStart=-/usr/bin/incus start trusted
# fails when one does not run
ExecStart=/bin/sh -c '[ "$(incus list -c s -f csv | grep -cx RUNNING)" = 2 ]'

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable sekivm-wire-taps.service sekivm-zones.service >/dev/null 2>&1 || fail "systemctl enable"
v=$(systemd-analyze verify sekivm-zones.service sekivm-fwd@a.service 2>&1 | grep -v '^$' | head -n 3)
[ -z "$v" ] || log "systemd-analyze verify: $v"

apt-get -q clean
sync
echo "ok incus $(incus version 2>/dev/null | awk '/Server version/ { print $3 }'), btrfs pool $POOL_SIZE; image $IMG ${size} MB ($(uname -m)); apt $((t_apt - t0))s, incus $((t_incus - t_apt))s, image $((t_image - t_incus))s, total $(($(date +%s) - t0))s;$checks" > "$out"
log "$(cat "$out")"
