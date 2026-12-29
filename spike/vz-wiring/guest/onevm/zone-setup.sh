#!/bin/bash
# ONEVM=1 (Issue #29): runs once on the zone VM and on the solo VM (cloud-init runcmd).
# The zone VM: two unprivileged Incus system containers, sandbox and trusted, each with its own
# dockerd (security.nesting), a uid range each, /srv/work shared into both at /work (idmapped), and
# each wire's NIC passed into one container (nictype=physical), so the gw VM tells them apart
# by wire. The solo VM: the same with one container on one wire (the baseline for speed and
# memory). Ends with "SPIKE <vm>.done ..." whatever happened.
# The VM bootstraps (apt, the container image) over its first wire, then gives that NIC away:
# afterwards it has no network of its own.
# Env (/etc/spike/env): SPIKE_VM ZONE_CONTAINERS ("name,mac,n ..."; the first is the bootstrap
#   wire) GW (the first wire's gateway) DEV_VSOCK CT_MEM CT_CPUS CT_PROCS CT_DISK (each container's
#   limits) ZONE_IDMAP (isolated, the default, or shared) ZONE_CHECKS (0: not zone-check.sh's checks,
#   DISK=1) ZONE_EXTRA_PKGS (more packages, while the VM still has the network), ZONE_CT_EXTRA (more
#   packages in the containers' image, comma-separated; WIRE=1: python3), and zone-check.sh's
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
# shellcheck source=SCRIPTDIR/zone-lib.sh
. /opt/spike/onevm/zone-lib.sh

state=failed
finish() { say "$SPIKE_VM.done uptime=$(up) status=$state"; }
trap finish EXIT
fail() { res "$1" FAIL "$2"; exit 1; }
say "$SPIKE_VM.boot uptime=$(up)"

modprobe vmw_vsock_virtio_transport 2>/dev/null
systemd-run --unit=spike-vsock-22 -p Restart=always -p RestartSec=1 -p StartLimitIntervalSec=0 socat VSOCK-LISTEN:22,fork,reuseaddr TCP:127.0.0.1:22 >/dev/null 2>&1
if [ "$DEV_VSOCK" = 1 ]; then
  # Remote-SSH: vsock 2222 -> 127.0.0.1:2222 here -> Incus proxy device -> sshd in sandbox
  systemd-run --unit=spike-vsock-2222 -p Restart=always -p RestartSec=1 -p StartLimitIntervalSec=0 socat VSOCK-LISTEN:2222,fork,reuseaddr TCP:127.0.0.1:2222 >/dev/null 2>&1
fi
# (socat exits while the vsock transport is not up yet; with the default start limit systemd gave
# up for good in a Mac run: retried every second, without a limit. Judged once the containers are up)
vsock_row() {
  _u=spike-vsock-22; [ "$DEV_VSOCK" = 1 ] && _u="$_u spike-vsock-2222"
  # shellcheck disable=SC2086 # two unit names
  if wait_for 30 systemctl is-active -q $_u; then res vsock.listen PASS "socat on vsock 22$([ "$DEV_VSOCK" = 1 ] && echo ' and 2222')"
  else res vsock.listen FAIL "socat VSOCK-LISTEN: $(for _x in $_u; do echo "$_x $(systemctl is-active "$_x")"; done | tr '\n' ' ')$(journalctl -u spike-vsock-22 -n 1 --no-pager -o cat 2>/dev/null | cut -c1-100)"; fi
}

first=${ZONE_CONTAINERS%% *}
boot_mac=$(echo "$first" | cut -d, -f2)
boot_if=$(if_by_mac "$boot_mac") || fail cable "no NIC with MAC $boot_mac"
if wait_for 30 ping -c 1 -W 1 "$GW"; then res cable PASS "$boot_if reaches the gateway $GW (bootstrap)"
else fail cable "$boot_if: no ping reply from $GW"; fi

# The kernel: what Incus and docker in the containers need (the containers cannot load modules)
cfg=/boot/config-$(uname -r)
miss=
for k in USER_NS PID_NS NET_NS CGROUPS MEMCG CGROUP_PIDS CGROUP_DEVICE CPUSETS SECCOMP_FILTER FUSE_FS \
         OVERLAY_FS VETH BRIDGE BRIDGE_NETFILTER NF_TABLES NFT_COMPAT IP_NF_NAT NETFILTER_XT_MATCH_ADDRTYPE; do
  grep -Eq "^CONFIG_$k=(y|m)" "$cfg" 2>/dev/null || miss="$miss $k"
done
if [ -z "$miss" ]; then res kernel PASS "$(uname -r): every option Incus and nested docker need is y or m"
else res kernel FAIL "$(uname -r): not set:$miss"; fi
MODULES="overlay br_netfilter bridge veth nf_tables nft_compat nft_chain_nat nft_ct nft_masq nf_nat
nf_conntrack x_tables ip_tables iptable_filter iptable_nat ip6_tables ip6table_filter ip6table_nat
xt_conntrack xt_MASQUERADE xt_addrtype xt_nat xt_tcpudp xt_mark xt_comment ip_set"
missing=
for m in $MODULES; do modprobe "$m" 2>/dev/null || missing="$missing $m"; done
# shellcheck disable=SC2086 # one module per line
printf '%s\n' $MODULES > /etc/modules-load.d/spike-onevm.conf
if [ -z "$missing" ]; then res modules PASS "loaded for the containers' dockerd"; else res modules FAIL "not loaded:$missing"; fi

# One subordinate range for root: Incus maps every non-isolated container into it, the same way
# (that is the "one map" for /work)
for f in /etc/subuid /etc/subgid; do grep -q '^root:' "$f" 2>/dev/null || echo 'root:1000000:1000000000' >> "$f"; done
t=$(up)
# shellcheck disable=SC2086 # a list of packages
if apt_install incus-base mmdebstrap apparmor jq btrfs-progs ${ZONE_EXTRA_PKGS:-}; then
  res apt PASS "incus-base $(dpkg-query -W -f '${Version}' incus-base), mmdebstrap via the gateway in $(since "$t")s"
else
  fail apt "apt-get install incus-base mmdebstrap failed"
fi
systemctl start incus.socket incus.service >/dev/null 2>&1
wait_for 60 incus admin waitready --timeout 5 || fail incus "incusd did not answer: $(journalctl -u incus -n 3 --no-pager | tr '\n' ' ' | cut -c1-200)"
# A btrfs pool in a loop file on the VM disk: its quotas enforce each container's root size. The
# dir pool would need project quotas on the VM's ext4, which the cloud image does not mount with
# (in the first Mac run df showed the whole disk). The loop file is sparse.
if modprobe btrfs 2>/dev/null && incus storage create default btrfs size="${POOL_SIZE:-16GiB}" >/dev/null 2>/tmp/spike-pool.err; then
  pool="btrfs (a ${POOL_SIZE:-16GiB} loop file)"
else
  res pool FAIL "no btrfs pool ($(tail -n 1 /tmp/spike-pool.err 2>/dev/null | cut -c1-120)): dir instead, no root size quota"
  incus storage delete default >/dev/null 2>&1
  incus storage create default dir >/dev/null || fail incus "incus storage create failed"
  pool=dir
fi
incus profile device add default root disk path=/ pool=default >/dev/null || fail incus "adding the root disk to the default profile failed"
res incus PASS "incus $(incus version 2>/dev/null | awk '/Server version/ { print $3 }'), $pool storage, no managed network"

# The containers' image: Debian with systemd, docker, git, node and sshd, built here from
# deb.debian.org (the gateway allows it; images.linuxcontainers.org is not needed)
t=$(up)
img=/var/lib/spike-image
rm -rf "$img" && mkdir -p "$img/meta"
pub=$(cat /opt/spike/onevm/authorized_keys)
# shellcheck disable=SC2016 # "$1" in a hook is mmdebstrap's, the root of the new tree
if mmdebstrap --variant=minbase \
     --include=systemd,systemd-sysv,dbus,iproute2,iputils-ping,netcat-openbsd,curl,ca-certificates,bind9-dnsutils,procps,psmisc,socat,inotify-tools,git,docker.io,docker-cli,openssh-server,openssh-client,sudo,nodejs,npm,apparmor,less${ZONE_CT_EXTRA:+,$ZONE_CT_EXTRA} \
     --customize-hook='chroot "$1" useradd -m -u 1000 -U -s /bin/bash -G docker dev' \
     --customize-hook='mkdir -p "$1/etc/docker" && echo "{\"default-address-pools\": [{\"base\": \"172.29.0.0/16\", \"size\": 24}], \"bip\": \"172.30.0.1/24\"}" > "$1/etc/docker/daemon.json"' \
     --customize-hook="for h in root home/dev; do mkdir -p \"\$1/\$h/.ssh\" && echo '$pub' > \"\$1/\$h/.ssh/authorized_keys\"; done; chroot \"\$1\" chown -R dev:dev /home/dev/.ssh" \
     trixie "$img/rootfs.tar" http://deb.debian.org/debian > /var/log/spike-mmdebstrap.log 2>&1; then
  res image.build PASS "mmdebstrap trixie (systemd, docker.io, git, nodejs, npm, sshd) in $(since "$t")s, $(du -m "$img/rootfs.tar" | cut -f1) MB"
else
  tail -n 5 /var/log/spike-mmdebstrap.log | sed 's/^/SPIKE log.mmdebstrap /' > /dev/hvc0
  fail image.build "mmdebstrap failed: $(tail -n 1 /var/log/spike-mmdebstrap.log | cut -c1-200)"
fi
printf 'architecture: %s\ncreation_date: %s\nproperties:\n  os: debian\n  release: trixie\n  description: sekimore-vm spike zone container\n' "$(uname -m)" \
  "$(date +%s)" > "$img/meta/metadata.yaml"
tar -C "$img/meta" -czf "$img/meta.tar.gz" metadata.yaml
incus image import "$img/meta.tar.gz" "$img/rootfs.tar" --alias spike-zone >/dev/null || fail image.import "incus image import failed"
rm -f "$img/rootfs.tar"

# /work: a folder of the VM disk, the same path in every container. Each container has its own
# uid range (security.idmap.isolated): a process that got out of one is nobody to the other's
# files. /work is an idmapped mount (shift=true), so dev (1000) in either container writes uid
# 1000 here, and both see 1000. ZONE_IDMAP=shared (also the fallback when the kernel refuses the
# idmapped mount): one range for both, /work owned by that range's 1000.
mkdir -p /srv/work /var/lib/spike-vm-canary
chown "$DEV_UID:$DEV_UID" /srv/work
idmap=${ZONE_IDMAP:-isolated}
onoff() { [ "$idmap" = isolated ] && echo true || echo false; }
# No vsock in any container: vsock has no namespaces, so a listener in a container would be on
# the zone VM's ports, where the Mac connects (ssh). socket(AF_VSOCK = 40) fails with
# EAFNOSUPPORT (97), as on a kernel without vsock; nested containers inherit the filter. LXC's
# syntax; raw.seccomp replaces Incus's whole policy (a bare rule fails: "Invalid version"), so it
# is the policy Incus generates for these containers plus this line (tried on Incus 6.0.4)
VSOCK_DENY='socket errno 97 [0,40,SCMP_CMP_EQ]'

for spec in $ZONE_CONTAINERS; do
  IFS=, read -r c mac n <<EOF
$spec
EOF
  ifn=$(if_by_mac "$mac") || fail "$c.nic" "no NIC with MAC $mac"
  # nesting: docker inside; the mknod / setxattr interception: what docker's overlay2 and image
  # unpacking need. No /dev/incus (guestapi). Limits: neither container can take the VM from the other.
  incus init spike-zone "$c" -c security.nesting=true \
    -c security.syscalls.intercept.mknod=true -c security.syscalls.intercept.setxattr=true \
    -c security.idmap.isolated="$(onoff)" -c security.guestapi=false \
    -c limits.memory="$CT_MEM" -c limits.cpu="$CT_CPUS" -c limits.processes="$CT_PROCS" >/dev/null \
    || fail "$c.init" "incus init $c failed"
  incus config device override "$c" root size="$CT_DISK" >/dev/null 2>/tmp/spike-quota.err \
    || res "$c.disk-quota" INFO "root size $CT_DISK not set: $(tail -n 1 /tmp/spike-quota.err | cut -c1-160)"
  incus config device add "$c" work disk source=/srv/work path=/work shift="$(onoff)" >/dev/null \
    || fail "$c.work" "adding /work to $c failed"
  if [ "$ifn" = "$boot_if" ]; then
    # the bootstrap NIC: no address left behind in the VM
    ip addr flush dev "$ifn"; ip link set "$ifn" down
  fi
  incus config device add "$c" eth0 nic nictype=physical parent="$ifn" name=eth0 >/dev/null \
    || fail "$c.nic" "passing $ifn ($mac) to $c failed"
  if [ "$c" = sandbox ] && [ "$DEV_VSOCK" = 1 ]; then
    incus config device add "$c" ssh proxy listen=tcp:127.0.0.1:2222 connect=tcp:127.0.0.1:22 >/dev/null \
      || res "$c.ssh-proxy" FAIL "adding the proxy device for Remote-SSH failed"
  fi
done
first_c=${first%%,*}
t=$(up)
# start_log <container>: why it did not start: Incus's log of it and the seccomp profile Incus
# generated, into /var/log/spike-start-<c>.log (run.sh copies it) and onto the serial console
start_log() {
  { echo "== incus start $1"; cat /tmp/spike-start.err; echo "== incus info --show-log $1"
    incus info --show-log "$1" 2>&1 | tail -n 40
    echo "== /var/lib/incus/security/seccomp/$1"; cat "/var/lib/incus/security/seccomp/$1" 2>&1
  } > "/var/log/spike-start-$1.log"
  grep -iE 'error|fail|seccomp' "/var/log/spike-start-$1.log" | head -n 12 | sed "s/^/SPIKE log.start.$1 /" > /dev/hvc0
}
# Incus's policy for these containers: from a first start of one without raw.seccomp
if incus start "$first_c" </dev/null 2>/tmp/spike-start.err \
   && head -n 1 "/var/lib/incus/security/seccomp/$first_c" 2>/dev/null | grep -qx 2; then
  { cat "/var/lib/incus/security/seccomp/$first_c"; echo "$VSOCK_DENY"; } > /var/lib/spike-seccomp
  incus stop -f "$first_c" </dev/null
  for spec in $ZONE_CONTAINERS; do incus config set "${spec%%,*}" raw.seccomp="$(cat /var/lib/spike-seccomp)" </dev/null; done
else
  start_log "$first_c"
  incus stop -f "$first_c" </dev/null >/dev/null 2>&1
  res vsock.seccomp FAIL "no generated seccomp policy of $first_c to add the vsock rule to (log: spike-start-$first_c.log)"
fi
# The first start, and what to give up when it fails: the vsock seccomp rule (then a FAIL row
# for it and the run goes on without), or the isolated maps (the shared-map fallback)
while ! incus start "$first_c" 2>/tmp/spike-start.err; do
  start_log "$first_c"
  if [ -n "$(incus config get "$first_c" raw.seccomp)" ]; then
    res vsock.seccomp FAIL "$first_c did not start with Incus's policy plus '$VSOCK_DENY': $(tail -n 1 /tmp/spike-start.err | cut -c1-120); removed, the run goes on without it (log: spike-start-$first_c.log)"
    for spec in $ZONE_CONTAINERS; do incus config unset "${spec%%,*}" raw.seccomp; done
  elif [ "$idmap" = isolated ] && grep -qi 'idmap\|shift' "/var/log/spike-start-$first_c.log"; then
    # the kernel (or the filesystem) refuses the idmapped mount: one shared range, no shift
    res work.shift FAIL "isolated maps with an idmapped /work did not start: $(tail -n 1 /tmp/spike-start.err | cut -c1-160); falling back to one shared map"
    idmap=shared
    for spec in $ZONE_CONTAINERS; do
      incus config set "${spec%%,*}" security.idmap.isolated=false
      incus config device set "${spec%%,*}" work shift=false
    done
  else
    break
  fi
done
for spec in $ZONE_CONTAINERS; do
  IFS=, read -r c mac n <<EOF
$spec
EOF
  [ "$c" = "$first_c" ] || incus start "$c" 2>/tmp/spike-start.err || start_log "$c"
  if [ "$(incus list "$c" -c s -f csv 2>/dev/null)" = RUNNING ]; then
    res "$c.start" PASS "unprivileged ($idmap uid map), nesting on, no /dev/incus, limits: memory $CT_MEM, cpu $CT_CPUS, processes $CT_PROCS; $mac as eth0, /srv/work at /work; up $(since "$t")s after the first start"
  else
    fail "$c.start" "incus start $c: $(tail -n 1 /tmp/spike-start.err | cut -c1-160) (log: spike-start-$c.log)"
  fi
  wait_for 60 cx "$c" true || fail "$c.start" "incus exec $c does not answer"
  wire_up "$c" "$n" || res "$c.wire.up" FAIL "configuring eth0 10.100.$n.2 in $c failed"
  work_nosuid "$c" || res "$c.work.nosuid" FAIL "remounting /work nosuid,nodev in $c failed"
  mark "$c"
done
if [ "$idmap" = isolated ]; then
  res work.shift PASS "/srv/work is an idmapped mount (shift=true) in every container: dev is uid 1000 in the VM and in each"
else
  # one map: dev (1000) in a container is base + 1000 in the VM; /work belongs to that uid
  base=$(root_map "$(cpid "$first_c")" | awk '{ print $2 }')
  chown "$((base + DEV_UID)):$((base + DEV_UID))" /srv/work
  res work INFO "one shared map: /srv/work is uid $((base + DEV_UID)) in the VM, dev (1000) in the containers"
fi
# what zone-check.sh expects (it sources /etc/spike/env, which has the requested mode)
echo "$idmap" > /var/lib/spike-idmap
for spec in $ZONE_CONTAINERS; do
  c=${spec%%,*}
  if wait_for 120 cx "$c" docker info; then res "$c.dockerd" PASS "dockerd answers in $c"
  else res "$c.dockerd" FAIL "dockerd in $c did not answer: $(cx "$c" journalctl -u docker -n 3 --no-pager 2>&1 | tr '\n' ' ' | cut -c1-200)"; fi
done
vsock_row

if [ "$SPIKE_VM" = zone ] && [ "${ZONE_CHECKS:-1}" = 0 ]; then
  res checks INFO "zone-check.sh's checks not run (ZONE_CHECKS=0)"
elif [ "$SPIKE_VM" = zone ]; then
  bash /opt/spike/onevm/zone-check.sh checks
else
  c=${first%%,*}
  if o=$(cx "$c" timeout 300 docker run --rm "${NESTED_IMAGE:-alpine:3.20}" true 2>&1); then res "$c.dind.run" PASS "docker run ${NESTED_IMAGE:-alpine:3.20} in $c"
  else res "$c.dind.run" FAIL "docker run in $c: $(echo "$o" | tail -n 1 | cut -c1-200)"; fi
  bash /opt/spike/onevm/zone-check.sh git-solo "$c"
fi

res mem.vm INFO "$(free -m | awk '/^Mem:/ { print "used " $3 " MiB, buff/cache " $6 " MiB, available " $7 " MiB of " $2 }')"
state=ok
