#!/bin/bash
# The zone VM image, on top of the guest provisioning (spike/win-cable/guest/provision.sh: the
# forwarders and the control channel). Runs once as root in the provisioning boot, while the VM
# still has its NAT NIC (the zone VM has no NIC afterwards; its only links are the wires).
#
# Incus with two unprivileged system containers, sandbox (wire a) and trusted (wire b):
#   - each with its own uid range (security.idmap.isolated), nesting for its own dockerd (DinD),
#     no guest API, limits on memory, CPU and processes
#   - each in a btrfs pool of its own: a root quota alone does not hold, a container can make
#     subvolumes, and those are outside its root's quota
#   - /srv/work at /work in both, idmapped (shift): a filesystem of its own, mounted nosuid,nodev in
#     the VM; the flags come with the bind mount
#   - AF_VSOCK denied: by AppArmor (raw.apparmor), whichever call asks for the socket, and by one
#     more rule in Incus's generated seccomp policy (raw.seccomp); nested containers inherit both
#   - everything a container needs at start is its config, not set at run time: the hooks that make
#     its wire's eth0 with address and default route (raw.lxc), and /etc/resolv.conf in its root
#     before its first start, so its dockerd starts with the gateway as DNS
#   - /home and /var/lib/docker are volumes of their own: a new container in its place (ct-make.sh, from
#     any image; used from the next start, ct-start.sh) has them again
#   - a container made from another Linux gets an init and docker of ours from the app layer
#     (layer.sh next to this, with its files in layer/), mounted at /opt/sekimore: ro,nosuid,nodev
#   - the files of its gateway (certificate, git settings, the program sekimore), the same way at
#     /opt/sekimore/gateway: a folder of the VM's memory, one for each container, which the guest agent
#     fills when the host hands them over; gateway-in.sh has the container use them
#   - no device of this VM: a container's cgroup may open the standard ones only (raw.lxc), whatever node
#     gets into its root or a mount; without that limit it does not start (wire-ct.sh)
# And the guest agent (agent.sh next to this, with its source in agent/): it takes over the control
# port and runs what the host asks for in the containers. It starts the guest's half of the folder
# sync (sync.sh, its source in sync/).
# Disk: the pools and /work are loop files whose sizes, with a reserve for the VM, fit on the disk
# (disk-room.sh). So none of them can take the space of another, or the VM's. A container that filled
# its pool may not start again (Incus writes there at each start): pool-spare.sh lends it the rest.
# eth0 is a persistent TAP made inside the container's network namespace at each start,
# before its init runs, and it ends with that namespace. It is never in the VM's: nothing the
# container's root did to it (a name, a qdisc, an address) comes back to the VM or to the next
# start. Not nictype=physical: that hands the same device back and forth. A wire's forwarder attaches
# to the TAP in there, so one that ends leaves eth0, its address and its routes in place, and the
# next one attaches again. A gw VM restart does not reach this side: the relay on the host keeps the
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
# shellcheck source=/dev/null
. /usr/local/lib/sekivm/again.sh
export AGAIN_LOG=/var/log/sekivm-zone-image.log
fail() { set -- "$*$(no_network)"; log "FAIL $*"; echo "FAIL $*" > "$out"; exit 1; }
t0=$(date +%s)

# the containers: name, wire, n (10.100.n.0/24); memory, CPUs, processes, root size
CONTAINERS="sandbox:a:1 trusted:b:2"
CT_MEM=768MiB CT_CPUS=2 CT_PROCS=2000 CT_DISK=3GiB
# a pool: the root, the image it starts from and btrfs's own; what of it the container does not get
# (pool-spare.sh); /work; what stays free for the VM
POOL_MIB=4096 SPARE_MIB=256 WORK_MIB=4096 RESERVE_MIB=2048
# AF_VSOCK, by which a container could reach the other wire's relay on the host. AppArmor judges
# where the kernel makes the socket. seccomp alone is not enough: it does not see io_uring's
# IORING_OP_SOCKET, and LXC drops the rule for x86's 32-bit calls without a word (libseccomp has
# only a pseudo number for "socket" there, and LXC takes that as "not on this architecture")
VSOCK_AA='deny network vsock,'
# and seccomp, so that socket() fails as on a kernel without vsock: AF_VSOCK (40), EAFNOSUPPORT
# (97). LXC's syntax; raw.seccomp replaces Incus's whole policy, so it is the generated one plus this
VSOCK_DENY='socket errno 97 [0,40,SCMP_CMP_EQ]'
IMG=sekivm-zone

install -d /usr/local/lib/sekivm
for c in $CONTAINERS; do
  w=$(echo "$c" | cut -d: -f2)
  [ -f "/etc/sekivm/wire-$w.env" ] || fail "no /etc/sekivm/wire-$w.env: the guest provisioning did not run with wire $w"
  # the wire's container, for its forwarder; no address in the VM
  sed -i '/^CT=/d; s/^ADDR=.*/ADDR=/' "/etc/sekivm/wire-$w.env"
  echo "CT=${c%%:*}" >> "/etc/sekivm/wire-$w.env"
done

pkgs="incus-base mmdebstrap patchelf btrfs-progs apparmor jq curl ca-certificates rustc"
# shellcheck disable=SC2086 # a list of packages
packages() { apt-get -q update && DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends $pkgs; }
again 5 packages || fail "apt-get install $pkgs"
t_apt=$(date +%s)
# what of that was the downloads: "<lists>, <packages>", as apt says it
fetched=$(sed -n 's/^Fetched \(.*\) (.*/\1/p' /var/log/sekivm-zone-image.log | paste -sd, - | sed 's/,/, /g')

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
# a btrfs pool per container, each in a loop file
for c in $CONTAINERS; do
  name=${c%%:*}
  incus storage show "$name" >/dev/null 2>&1 || incus storage create "$name" btrfs size="${POOL_MIB}MiB" >/dev/null 2>/tmp/sekivm-pool.err \
    || fail "incus storage create $name btrfs: $(tail -n 1 /tmp/sekivm-pool.err | cut -c1-160)"
  btrfs filesystem resize "$(((POOL_MIB - SPARE_MIB) * 1048576))" "/var/lib/incus/storage-pools/$name" >/dev/null 2>/tmp/sekivm-pool.err \
    || fail "keeping $SPARE_MIB MiB of the pool $name back: $(tail -n 1 /tmp/sekivm-pool.err | cut -c1-160)"
done
t_incus=$(date +%s)

# Compose and buildx for the containers' image and for the app layer
plugins=/var/tmp/sekivm-plugins
rm -rf "${plugins:?}"
o=$(again 2 bash "$(dirname "$0")/layer/plugins.sh" "$plugins" 2>&1) || fail "Compose and buildx: $(echo "$o" | tail -n 1 | cut -c1-250)"

# the containers' image: Debian with systemd, docker with those two (in the last folder it looks in, where
# Debian's packages of them would go too), git, openssh-client (git signs with its
# ssh-keygen), python3 and busybox-static (the rows' probes and nested container), sshd (never
# listening: sekimore-vm ssh-proxy starts one per connection, with a host key of its own; no ban on
# logins while the container starts, so that an editor is back at once), built here from Debian's
# archive for this VM's architecture. With
# trixie-security and trixie-updates, for the build and in the container: mmdebstrap adds neither
# when it is given a mirror
# A build of the published images takes the packages of one snapshot (image/build/apt-snapshot.sh):
# the containers' image too, and it keeps deb.debian.org for later
DEB=http://deb.debian.org/debian SEC=http://security.debian.org/debian-security OPT=''
if [ -s /etc/sekivm-apt-snapshot ]; then
  snap=$(cat /etc/sekivm-apt-snapshot)
  DEB=http://snapshot.debian.org/archive/debian/$snap SEC=http://snapshot.debian.org/archive/debian-security/$snap OPT='[check-valid-until=no] '
fi
img=/var/lib/sekivm-image
rm -rf "$img" && mkdir -p "$img/meta"
incus image delete "$IMG" >/dev/null 2>&1
# the gateway's variables for the container's services: systemd asks this at its start and at each
# daemon-reload. NAME=value on each line, never run; systemd takes quotes and $ apart, so each value
# is quoted. No file, as after each boot of the VM until the host hands it over: no variables
cat > "$img/gateway-env" <<'EOF'
#!/bin/sh
# As the guest agent does it for exec, shell and ssh (crates/guest-agent/src/env.rs): these names and
# no others, and one wrong line leaves out all
names="GIT_CONFIG_PARAMETERS"
f=/opt/sekimore/gateway/env
[ -r "$f" ] || exit 0
no() { echo "sekimore: without the gateway's variables: $1" >&2; exit 0; }
[ "$(wc -c < "$f")" -le 16384 ] || no "too large"
[ "$(tr -d '\000' < "$f" | wc -c)" = "$(wc -c < "$f")" ] || no "a NUL"
LC_ALL=C awk -v names="$names" 'BEGIN { split(names, a, " "); for (i in a) ok[a[i]] = 1 }
{
  i = index($0, "="); name = substr($0, 1, i - 1); value = substr($0, i + 1)
  if (!(name in ok) || (name in seen) || length(value) > 4096 || value ~ /[[:cntrl:]]/) exit bad = 1
  seen[name] = 1
  gsub(/[\\"`$]/, "\\\\&", value)
  out = out name "=\"" value "\"\n"
}
END { if (bad) exit 1; printf "%s", out }' "$f" || no "a line that is not for it to set"
EOF
# in /var/tmp: /tmp is in memory, half of what the VM has, and the tree does not fit there on amd64.
# Each try has a log of its own; why one failed goes into this script's log
# shellcheck disable=SC2016 # "$1" in a hook is mmdebstrap's, the root of the new tree
rootfs() {
  TMPDIR=/var/tmp mmdebstrap --variant=minbase \
  --include=systemd,systemd-sysv,dbus,iproute2,iputils-ping,netcat-openbsd,curl,ca-certificates,procps,git,openssh-client,docker.io,docker-cli,apparmor,python3,busybox-static,openssh-server \
  --customize-hook='du -cm "$1"/var/cache/apt/archives/*.deb | tail -n 1 | cut -f1 > /tmp/sekivm-debs; date +%s >> /tmp/sekivm-debs' \
  --customize-hook='chroot "$1" useradd -m -u 1000 -U -s /bin/bash -G docker dev' \
  --customize-hook='mkdir -p "$1/etc/docker" && echo "{\"default-address-pools\": [{\"base\": \"172.29.0.0/16\", \"size\": 24}], \"bip\": \"172.30.0.1/24\"}" > "$1/etc/docker/daemon.json"' \
  --customize-hook='mkdir -p "$1/usr/libexec/docker/cli-plugins" && cp '"$plugins"'/docker-buildx '"$plugins"'/docker-compose "$1/usr/libexec/docker/cli-plugins/" && cp -r '"$plugins"'/doc/. "$1/usr/share/doc/"' \
  --customize-hook='rm -f "$1/etc/resolv.conf" "$1/etc/hostname"' \
  --customize-hook='mkdir -p "$1/opt/sekimore/libexec" && ln -s /usr/bin/busybox "$1/opt/sekimore/libexec/busybox"' \
  --customize-hook="install -D -m 0755 '$img/gateway-env' \"\$1/etc/systemd/system-environment-generators/50-sekimore-gateway\"" \
  --customize-hook='chroot "$1" systemctl mask -q ssh.service ssh.socket; mkdir -p "$1/etc/systemd/system-generators"; ln -s /dev/null "$1/etc/systemd/system-generators/systemd-ssh-generator"; ln -s /dev/null "$1/etc/tmpfiles.d/systemd-nologin.conf"; rm -f "$1"/etc/ssh/ssh_host_*' \
  --customize-hook='for n in trixie trixie-security trixie-updates; do chroot "$1" apt-cache policy | grep -q ",n=$n," || { echo "no $n among the package sources"; exit 1; }; done' \
  --customize-hook='printf "deb http://deb.debian.org/debian trixie main\ndeb http://deb.debian.org/debian trixie-updates main\ndeb http://security.debian.org/debian-security trixie-security main\n" > "$1/etc/apt/sources.list"' \
  trixie "$img/rootfs.tar" \
  "deb ${OPT}$DEB trixie main" \
  "deb ${OPT}$DEB trixie-updates main" \
  "deb ${OPT}$SEC trixie-security main" > /var/log/sekivm-mmdebstrap.log 2>&1 \
    || { grep -E '^(E:|no trixie)' /var/log/sekivm-mmdebstrap.log | head -n 6; return 1; }
}
again 2 rootfs || fail "mmdebstrap: $(grep -E '^(E:|no trixie)' /var/log/sekivm-mmdebstrap.log | head -n 2 | tr '\n' ' ' | cut -c1-200)"
printf 'architecture: %s\ncreation_date: %s\nproperties:\n  os: debian\n  release: trixie\n  description: sekimore-vm zone container\n' \
  "$(uname -m)" "$(date +%s)" > "$img/meta/metadata.yaml"
tar -C "$img/meta" -czf "$img/meta.tar.gz" metadata.yaml
size=$(du -m "$img/rootfs.tar" | cut -f1)
incus image import "$img/meta.tar.gz" "$img/rootfs.tar" --alias "$IMG" >/dev/null || fail "incus image import"
rm -rf "$img"
t_image=$(date +%s)

layer=$(again 2 bash "$(dirname "$0")/layer.sh" "$(dirname "$0")/layer" /opt/sekimore "$plugins" 2>/tmp/sekivm-layer.err) || { cat /tmp/sekivm-layer.err; fail "the app layer: $(tail -n 1 /tmp/sekivm-layer.err | cut -c1-200)"; }
log "$layer"
rm -rf "${plugins:?}"
# the containers get it from /srv/layer, whose options they keep: Incus takes no nodev for a folder, and a
# device file on the VM's disk would open in them. Not mounted, it is empty and such a container does not start
mkdir -p /srv/layer
cat > /etc/systemd/system/srv-layer.mount <<'EOF'
[Unit]
Description=sekimore-vm: the app layer without setuid or device files (the containers' /opt/sekimore)
Before=incus.service

[Mount]
What=/opt/sekimore
Where=/srv/layer
Type=none
Options=bind,ro,nosuid,nodev

[Install]
WantedBy=local-fs.target
EOF
systemctl daemon-reload
systemctl enable --now srv-layer.mount >/dev/null 2>&1 || fail "srv-layer.mount: $(systemctl status srv-layer.mount --no-pager 2>&1 | tail -n 2 | tr '\n' ' ')"
case ,$(findmnt -no OPTIONS /srv/layer), in *,ro,*nosuid,*nodev,*) ;; *) fail "/srv/layer is not ro,nosuid,nodev: $(findmnt -no OPTIONS /srv/layer)" ;; esac
t_layer=$(date +%s)

# the VM's console is a file on the host, and a container can make the kernel print as much as it likes
# (failed mounts, out of memory). Only what is worse than an error goes there; the journal has it all
echo 'kernel.printk = 3 4 1 7' > /etc/sysctl.d/99-sekivm-console.conf
sysctl -q -p /etc/sysctl.d/99-sekivm-console.conf || fail "kernel.printk"

# /work: an ext4 in a loop file. -m 0: no blocks set aside for uid 0
mkdir -p /srv/work /var/lib/sekivm-vm-canary
work=/var/lib/sekivm/work.img
[ -s "$work" ] || { truncate -s "${WORK_MIB}M" "$work" && mkfs.ext4 -q -m 0 "$work"; } || fail "making $work"
cat > /etc/systemd/system/srv-work.mount <<EOF
[Unit]
Description=sekimore-vm: /srv/work without setuid or device files (the containers' /work)
Before=incus.service

[Mount]
What=$work
Where=/srv/work
Type=ext4
Options=loop,nosuid,nodev

[Install]
WantedBy=local-fs.target
EOF
systemctl daemon-reload
systemctl enable --now srv-work.mount >/dev/null 2>&1 || fail "srv-work.mount: $(systemctl status srv-work.mount --no-pager 2>&1 | tail -n 2 | tr '\n' ' ')"
case ,$(findmnt -no OPTIONS /srv/work), in *,nosuid,*nodev,*|*,nodev,*nosuid,*) ;; *) fail "/srv/work is not nosuid,nodev: $(findmnt -no OPTIONS /srv/work)" ;; esac
rmdir /srv/work/lost+found 2>/dev/null
chown 1000:1000 /srv/work

# the gateway's files. In memory, so that a boot begins without old ones; a filesystem of its own, as
# /run is noexec and one of the files is a program. Room for two sets of 16 MiB for each container
cat > /etc/systemd/system/run-sekivm-gateway.mount <<'EOF'
[Unit]
Description=sekimore-vm: the gateway's files for the containers (their /opt/sekimore/gateway)
Before=incus.service sekivm-agent.service

[Mount]
What=tmpfs
Where=/run/sekivm/gateway
Type=tmpfs
Options=nosuid,nodev,mode=0755,size=72m

[Install]
WantedBy=local-fs.target
EOF
# and the same again, read-only: what the containers get. Not by readonly=true: Incus then mounts it
# without nosuid and nodev
cat > /etc/systemd/system/run-sekivm-given.mount <<'EOF'
[Unit]
Description=sekimore-vm: the gateway's files as the containers get them, read-only
RequiresMountsFor=/run/sekivm/gateway
Before=incus.service sekivm-agent.service

[Mount]
What=/run/sekivm/gateway
Where=/run/sekivm/given
Type=none
Options=bind,ro,nosuid,nodev

[Install]
WantedBy=local-fs.target
EOF
systemctl daemon-reload
for m in gateway given; do
  systemctl enable --now "run-sekivm-$m.mount" >/dev/null 2>&1 || fail "run-sekivm-$m.mount: $(systemctl status "run-sekivm-$m.mount" --no-pager 2>&1 | tail -n 2 | tr '\n' ' ')"
done
o=,$(findmnt -no OPTIONS /run/sekivm/given),
for m in ro nosuid nodev; do case $o in *",$m,"*) ;; *) fail "/run/sekivm/given is not $m: $o" ;; esac; done
cat > /usr/local/lib/sekivm/gateway-in.sh <<'EOF'
#!/bin/bash
# gateway-in.sh <container>: has the container use what is in its /opt/sekimore/gateway now: the
# certificate is trusted (ca.sh of the app layer, which also takes the one before out), git reads
# its settings, and sekimore is a command. The guest agent runs it after each new set, ct-start.sh for
# a container that was made since. Nothing to do for one that is stopped.
# It runs programs of the container, as the container's root: whoever calls it sets it a time, and
# keeps little of what it says.
c=$1
is=$(timeout 20 incus list "^$c\$" -c s -f csv </dev/null 2>/dev/null) || { echo "Incus does not say whether it runs"; exit 1; }
case $is in RUNNING) ;; STOPPED) exit 0 ;; *) echo "it is ${is:-not there}"; exit 1 ;; esac
# our own image has a busybox at the layer's place too (for ssh): this alone tells the two apart
if incus config device get "$c" app source </dev/null >/dev/null 2>&1; then layer=1 sh='/opt/sekimore/libexec/busybox sh'; else layer='' sh=sh; fi
# shellcheck disable=SC2016 # expanded in the container
in='
g=/opt/sekimore/gateway to=/usr/local/bin/sekimore
bb=/opt/sekimore/libexec/busybox; [ -x $bb ] || bb=busybox
# its start makes /run new, and in one with the app layer trusts the certificate too
if [ -z "$2" ]; then systemctl is-system-running --wait >/dev/null 2>&1
else n=0; until [ -e /run/sekimore/ca.crt ] || [ $n -ge 30 ]; do n=$((n + 1)); $bb sleep 1; done; fi
r=0
$bb sh -c "$1" ca.sh || { echo "the certificates it trusts are not as they should be"; r=1; }
# git passes over a file that is not there, so the line can stay
if command -v git >/dev/null; then
  git config --system --get-all include.path 2>/dev/null | $bb grep -qxF $g/gitconfig || git config --system --add include.path $g/gitconfig
else
  $bb grep -qsF $g/gitconfig /etc/gitconfig || printf "[include]\n\tpath = %s\n" $g/gitconfig >> /etc/gitconfig
fi || { echo "git does not have its settings"; r=1; }
# what somebody had there is kept beside it, and comes back
is=$($bb readlink $to)
there() { [ -e $1 ] || [ -L $1 ]; }
if [ -e $g/sekimore ]; then
  [ "$is" = $g/sekimore ] || { $bb mkdir -p ${to%/*} && { ! there $to || { ! there $to.own && $bb mv $to $to.own; }; } && $bb ln -s $g/sekimore $to; }
else
  # in one step, so that it is not lost on the way. The second for a folder, which cannot take the place of a link
  if [ "$is" = $g/sekimore ] || ! there $to; then
    if there $to.own; then $bb mv $to.own $to 2>/dev/null || { $bb rm -f $to && $bb mv $to.own $to; }; else $bb rm -f $to; fi
  fi
fi || { echo "$to is not the program of the gateway"; r=1; }
# services that start from now on get the variables of today (env, by a generator of the image)
[ -n "$2" ] || systemctl daemon-reload || { echo "systemd does not read its variables again"; r=1; }
exit $r'
# shellcheck disable=SC2086 # $sh is one word or two
exec incus exec "$c" --cwd / -- $sh -c "$in" gateway-in "$(cat /opt/sekimore/ca.sh)" "$layer" </dev/null 2>&1
EOF
chmod 0755 /usr/local/lib/sekivm/gateway-in.sh

printf 'RESERVE_MIB=%s\nSPARE_MIB=%s\nWORK_MIB=%s\n' "$RESERVE_MIB" "$SPARE_MIB" "$WORK_MIB" > /etc/sekivm/disk.env
cat > /usr/local/lib/sekivm/disk-room.sh <<'EOF'
#!/bin/bash
# disk-room.sh [<MiB>]: what stays free on the VM's disk when each pool and /work is full to its
# size (and one of them <MiB> larger). Fails when that is less than the VM's reserve. The files are
# sparse and a discard makes holes again, so it is the sizes that count, not what is allocated.
set -u
. /etc/sekivm/disk.env
left=$(($(df -BM --output=avail / | tail -n 1 | tr -dc 0-9) - ${1:-0})) sizes=
for f in /var/lib/incus/disks/*.img /var/lib/sekivm/work.img; do
  size=$(($(stat -c %s "$f") / 1048576)); used=$(($(stat -c %b "$f") / 2048))
  left=$((left - size + used)); n=${f##*/}; sizes="$sizes ${n%.img} $size MiB,"
done
echo "$sizes $left MiB left for the VM when all are full (at least $RESERVE_MIB)"
[ "$left" -ge "$RESERVE_MIB" ]
EOF
cat > /usr/local/lib/sekivm/work-grow.sh <<'EOF'
#!/bin/bash
# work-grow.sh <MiB>: /work larger by that much, while the containers use it. It does not shrink.
# Counted from the filesystem, not from its file: a run that was stopped half way leaves the file
# larger than the filesystem, and this one then takes that part back into what it was asked for.
set -eu
case ${1:-} in ''|*[!0-9]*) echo "usage: work-grow.sh <MiB to add>" >&2; exit 2 ;; esac
f=/var/lib/sekivm/work.img
exec 9< "$f"; flock 9
dev=$(findmnt -no SOURCE /srv/work)
fs=$(dumpe2fs -h "$dev" 2>/dev/null | awk '/^Block count:/ { n = $3 } /^Block size:/ { b = $3 } END { printf "%.0f", n * b }')
[ "$fs" -gt 0 ] || { echo "cannot read the size of the filesystem on $dev" >&2; exit 1; }
size=$((fs + $1 * 1048576))
room=$(/usr/local/lib/sekivm/disk-room.sh $(((size - $(stat -c %s "$f")) / 1048576))) || { echo "not enough disk to add $1 MiB:$room" >&2; exit 1; }
truncate -s "$size" "$f"
losetup -c "$dev"
resize2fs "$dev" >/dev/null 2>&1 || { echo "resize2fs $dev failed; /work keeps its size" >&2; exit 1; }
echo "/work: $(df -BM --output=size /srv/work | tail -n 1 | tr -d ' '); $room"
EOF
cat > /usr/local/lib/sekivm/pool-spare.sh <<'EOF'
#!/bin/bash
# pool-spare.sh <container> open|close: the part of its pool that the container does not get.
# open: lends it, and lets its root grow by as much, so that a container whose pool or root is full
# starts again and files can be deleted in it. close: takes both back; fails while they are needed,
# or when less than 64 MiB would be free without them: Incus could not write at the next start.
# The root's size stays as it is in Incus's config; only btrfs's limit moves, which Incus sets
# when the config changes and not at a start.
set -eu
c=${1:-} img=/var/lib/incus/disks/${1:-}.img pool=/var/lib/incus/storage-pools/${1:-}
case $c:${2:-} in *[!a-z:]*|:*) false ;; *:open|*:close) [ -f "$img" ] ;; *) false ;; esac || { echo "usage: pool-spare.sh sandbox|trusted open|close" >&2; exit 2; }
. /etc/sekivm/disk.env
exec 9< "$img"; flock 9
size=$(stat -c %s "$img") root=$pool/containers/$c
limit=$(incus config device get "$c" root size </dev/null); limit=$(numfmt --from=iec-i "${limit%B}")
if [ "$2" = open ]; then
  o=$(btrfs filesystem resize max "$pool" 2>&1) || { echo "$c's pool not opened: $o" >&2; exit 1; }
  o=$(btrfs qgroup limit "$((limit + SPARE_MIB * 1048576))" "$root" 2>&1) || { echo "$c's root not opened: $o" >&2; exit 1; }
  echo "$c's pool: all of its $((size / 1048576)) MiB, its root up to $((limit / 1048576 + SPARE_MIB)) MiB; close it when files are deleted"
  exit
fi
room=$((64 * 1048576)) mroom=$((8 * 1048576))
# the pool in bytes: its size, what is free for data, what is free for metadata, what neither has yet.
# Small files live in the metadata, which can be full while much is free for data. It is kept twice
# (DUP), and btrfs holds a reserve back in it
pool_use() {
  btrfs filesystem usage -b "$pool" | tr ',' ' ' | awk '/Device size:/ { s = $3 } /Device unallocated:/ { u = $3 } /Free \(estimated\):/ { f = $3 }
    /Global reserve:/ { g = $3 } /^Metadata/ { sub("Size:", "", $3); sub("Used:", "", $4); m += $3 - $4 } END { printf "%d %d %d %d\n", s, f, m - g, u }'
}
short_data() { echo "ERROR: delete $(((room - $1 + 1048575) / 1048576)) MiB more of larger files: its pool would have $(($1 > 0 ? $1 / 1048576 : 0)) MiB free, and needs $((room / 1048576))"; }
short_meta() { echo "ERROR: delete more small files: its pool would have $((meta / 1048576)) MiB free for them, and needs $((mroom / 1048576))"; }
# deleted files give their space back a little later
for _ in 1 2 3 4 5 6; do
  if findmnt -rno OPTIONS "$pool" | grep -qE '^ro,|,ro,'; then
    echo "ERROR: $c's pool is read-only: btrfs stopped writing to it after an error (dmesg has it), so nothing can be deleted or taken back. Start the VM again first" >&2; exit 1
  fi
  btrfs filesystem sync "$pool" >/dev/null
  # btrfs would take a limit below what is used, and the container could write nothing at all
  used=$(btrfs qgroup show --sync -f --raw "$root" | awk '$1 ~ /^[0-9]+\// { print $2; exit }')
  # how much of the pool would be free at its size without the spare. gives: the room of deleted small
  # files, which btrfs keeps for new ones for a while and gives back when it has to shrink
  read -r now free meta rest <<<"$(pool_use)"
  if [ "$now" -le $((size - SPARE_MIB * 1048576)) ] && [ "$(btrfs qgroup show -r -f --raw "$root" | awk '$1 ~ /^[0-9]+\// { print $4; exit }')" = "$limit" ]; then
    echo "$c's pool: $((now / 1048576)) MiB, nothing is lent; its root up to $((limit / 1048576)) MiB"; exit
  fi
  less=$((now - size + SPARE_MIB * 1048576)); free=$((free - less)); [ "$rest" -le "$less" ] || meta=$((meta + (rest - less) / 2))
  gives=$(((meta - mroom) * 2)); [ "$gives" -gt 0 ] || gives=0
  if [ $((${used:-$limit} + room)) -gt "$limit" ]; then
    o="ERROR: delete $(((${used:-$limit} + room - limit + 1048575) / 1048576)) MiB more: its root holds $((${used:-$limit} / 1048576)) MiB, and may hold $(((limit - room) / 1048576))"
  elif [ $((free + gives)) -lt $room ]; then
    o=$(short_data $((free + gives)))
  elif [ "$meta" -lt $mroom ]; then
    # not even tried: btrfs would shrink it and leave no room for a new file, nor for what Incus writes at a start
    o=$(short_meta)
  elif o=$(btrfs filesystem resize "$((size - SPARE_MIB * 1048576))" "$pool" 2>&1); then
    # what it really is now; not enough: as it was
    read -r _ free meta rest <<<"$(pool_use)"; meta=$((meta + rest / 2)) o=
    if [ "$free" -lt $room ]; then o=$(short_data "$free"); elif [ "$meta" -lt $mroom ]; then o=$(short_meta); fi
    if [ -n "$o" ]; then btrfs filesystem resize "$now" "$pool" >/dev/null 2>&1 || true; sleep 5; continue; fi
    btrfs qgroup limit "$limit" "$root"
    echo "$c's pool: $((size / 1048576 - SPARE_MIB)) MiB, $SPARE_MIB MiB kept back; its root up to $((limit / 1048576)) MiB"
    exit
  else
    o="ERROR: btrfs finds no room to make the pool smaller, and does not say how much is missing; delete more files, large and small: $(echo "$o" | grep -m 1 ERROR | sed 's/^ERROR: //')"
  fi
  sleep 5
done
echo "$c still needs the $SPARE_MIB MiB, delete files in it: $(echo "$o" | grep -m 1 ERROR)" >&2
exit 1
EOF
chmod 0755 /usr/local/lib/sekivm/disk-room.sh /usr/local/lib/sekivm/work-grow.sh /usr/local/lib/sekivm/pool-spare.sh

# start_log <c>: why it did not start, into the log
start_log() {
  { echo "== incus start $1"; cat /tmp/sekivm-start.err; echo "== incus info --show-log $1"
    incus info --show-log "$1" 2>&1 | tail -n 30
    echo "== the hook"; journalctl -t sekivm-wire -n 5 --no-pager -o cat
    echo "== /run/incus/$1/lxc.conf"; grep -E '^lxc\.(net|hook|apparmor|seccomp|idmap|mount\.entry)' "/run/incus/$1/lxc.conf" 2>&1
  } >> /var/log/sekivm-zone-image.log
}
started() { [ "$(incus list "$1" -c s -f csv 2>/dev/null)" = RUNNING ]; }

# what any process in a container, nested ones too, may open. LXC sets it on the container's cgroup, above
# what the container can write, before its first process; the hook (wire-ct.sh) refuses the start when it
# does not hold. A node on a mount without nodev is a real one otherwise. null zero full random urandom;
# what is the opener's own whatever node names it: tty (its terminal), ptmx and pts (its devpts), net/tun
# (its network), fuse. Not 5:1: that is this VM's console, and a container's root can make the node (a
# container's /dev/console is a pts)
{ echo 'lxc.cgroup2.devices.deny = a'
  for d in 1:3 1:5 1:7 1:8 1:9 5:0 5:2 '136:*' 10:200 10:229; do echo "lxc.cgroup2.devices.allow = c $d rwm"; done; } > /etc/sekivm/devices.lxc
cat > /usr/local/lib/sekivm/no-device.sh <<'EOF'
#!/bin/sh
# no-device.sh <pid>: succeeds when a process of <pid>'s container may open neither this VM's disk nor the
# containers' disks nor its memory, although it is root here, which opens them from its own. Otherwise
# prints why not: exit 1, or 2 when the try did not end. The limit is on the container's top cgroup, and
# the try gets a new one below that: what the container's root does to its own, freezing it for one, does
# not touch it. The time, and KILL, for what is not foreseen
opens() { timeout -s KILL 5 sh -c 'exec 3<"$1"' sh "$1" >/dev/null 2>&1; }
disk=$(findmnt -no SOURCE /); all=$disk
for f in /var/lib/incus/disks/*.img; do all="$all $(losetup -nO NAME -j "$f" | head -n 1)"; done
for d in $all; do opens "$d" || { echo "its device limit is not checked: this VM's root does not open $d"; exit 1; }; done
# a kernel may keep its memory from everybody
! opens /dev/mem || all="$all /dev/mem"
cg=$(sed -n 's/^0:://p' "/proc/$1/cgroup" 2>/dev/null)
[ "${cg:-/}" != / ] || { echo "it has no cgroup of its own"; exit 1; }
top=/sys/fs/cgroup/$(echo "$cg" | cut -d/ -f2)
new=$(mktemp -d "$top/sekivm-try.XXXXXXXX" 2>&1) || { echo "its device limit is not checked: $new"; exit 1; }
trap 'rmdir "$new"' EXIT
for d in $all; do
  # shellcheck disable=SC2016 # expanded inside
  e=$(timeout -s KILL 5 sh -c 'echo 0 > "$1/cgroup.procs" || exit 9; exec 3<"$2"' sh "$new" "$d" 2>&1)
  case $?,$e in
    0,*) echo "its cgroup may open this VM's $d: no device limit"; exit 1 ;;
    137,*) echo "its device limit is not checked: a process below its top cgroup does not go on"; exit 2 ;;
    9,*) echo "its device limit is not checked: $e"; exit 1 ;;
    *"Operation not permitted"*) ;;
    *) echo "its device limit is not checked: $e"; exit 1 ;;
  esac
done
EOF
cat > /usr/local/lib/sekivm/confined.sh <<'EOF'
#!/bin/sh
# confined.sh <container> [<pid of its init>]: the second check, after the hook's (wire-ct.sh), of
# what really runs: stops the container unless its init runs under Incus's
# AppArmor profile, enforced, a seccomp filter and the device limit. Without AppArmor Incus only warns,
# and AppArmor is all that keeps 32-bit calls and io_uring from AF_VSOCK. Waits for LXC to become the
# init (10 s).
i=0 dev=unknown
while [ $i -lt 50 ]; do
  pid=${2:-$(incus list "^$1\$" -c p -f csv </dev/null)}
  aa=$(tr -d '\0' 2>/dev/null < "/proc/$pid/attr/current"); sc=$(sed -n 's/^Seccomp:[^0-9]*//p' "/proc/$pid/status" 2>/dev/null)
  case $aa in "incus-$1_<"*"(enforce)") [ "$sc" = 2 ] && { dev=$(/usr/local/lib/sekivm/no-device.sh "$pid"); d=$?; [ $d != 0 ] || exit 0; [ $d != 2 ] || break; } ;; esac
  sleep 0.2; i=$((i + 1))
done
# the names of its profile and its cgroup can be the container's
echo "$1 is not confined, stopping it: AppArmor '${aa:-none}', seccomp mode '${sc:-none}', devices '${dev:-limited}'" | LC_ALL=C tr -c '\n -~' ' ' >&2
incus stop -f "$1" </dev/null
exit 1
EOF
cat > /usr/local/lib/sekivm/wire-ct.sh <<'EOF'
#!/bin/sh
# wire-ct.sh up <wire> <address/prefix> <gateway>   LXC's start-host hook of the wire's container
# wire-ct.sh down <wire>                            its stop hook
# up: a new TAP as eth0 in the container's network namespace (of LXC_PID), configured, before its
# init runs; a failure here fails the start. Both let go of the forwarder's old namespace.
# Why a start is refused is in the journal (-t sekivm-wire): LXC drops what a hook prints.
set -eu
w=$2
refuse() { logger -s -t sekivm-wire "$CT not started: $1"; exit 1; }
. "/etc/sekivm/wire-$w.env"
# the address and gateway of this boot (wire-id.sh writes them), else those raw.lxc was made with
# (by the wire: a new container, <name>-next, has no file of its own)
e=$(grep -lx "WIRE=$w" /etc/sekivm/ct-*.env 2>/dev/null | head -n 1)
addr=$(sed -n 's/^ADDR=//p' "${e:-/nonexistent}" 2>/dev/null); gw=$(sed -n 's/^GW=//p' "${e:-/nonexistent}" 2>/dev/null)
[ -n "$addr" ] && [ -n "$gw" ] || { addr=${3:-}; gw=${4:-}; }
mkdir -p /run/sekivm
rm -f "/run/sekivm/ct-$w"
if [ "$1" = up ]; then
  # no start unless its init will be confined. The AppArmor profile: LXC switches to it with the exec
  # of the init, and what is set for that cannot be read from here, so the last word of the config LXC
  # was started with (raw.lxc comes after Incus's own line; a file included after it could say
  # anything), and that profile loaded and enforced. seccomp: LXC has loaded the filter by now
  aa=$(awk '{ k = $0; sub(/^[ \t]*/, "", k); sub(/[ \t]*=.*/, "", k) }
    k == "lxc.apparmor.profile" { v = $0; sub(/^[^=]*=[ \t]*/, "", v); sub(/[ \t]*$/, "", v) }
    k == "lxc.include" && v != "" { v = "from an included file" }
    END { print v }' "/run/incus/$CT/lxc.conf")
  sc=$(sed -n 's/^Seccomp:[^0-9]*//p' "/proc/$LXC_PID/status")
  own=${aa%%//&*}
  case $own in "incus-${CT}_<"*">") ;; *) refuse "its AppArmor profile is '${aa:-none}', not its own (seccomp mode ${sc:-none})" ;; esac
  grep -qxF "$own (enforce)" /sys/kernel/security/apparmor/profiles || refuse "its AppArmor profile $own is not loaded and enforced"
  [ "$sc" = 2 ] || refuse "no seccomp filter (mode ${sc:-none}; AppArmor '$aa')"
  # LXC has set the limit by now
  why=$(/usr/local/lib/sekivm/no-device.sh "$LXC_PID") || refuse "$why"
  [ "$(readlink "/proc/$LXC_PID/ns/net")" != "$(readlink /proc/self/ns/net)" ] || refuse "it has no network namespace of its own"
  # shellcheck disable=SC2016 # expanded inside
  nsenter -t "$LXC_PID" -n sh -ec 'ip tuntap add dev eth0 mode tap
    ip link set dev eth0 address "$1" mtu "$2" up
    ip addr add "$3" dev eth0
    ip route add default via "$4"' sh "$MAC" "$MTU" "$addr" "$gw"
  # the pid and its start time (field 22, counted after the name, which may hold spaces): a pid
  # alone may be another process by the time it is read
  echo "$LXC_PID $(sed 's/.*) //' "/proc/$LXC_PID/stat" | cut -d' ' -f20)" > "/run/sekivm/ct-$w.new"
  mv "/run/sekivm/ct-$w.new" "/run/sekivm/ct-$w"
fi
systemctl try-restart --no-block "sekivm-fwd@$w.service"
EOF
cat > /usr/local/lib/sekivm/wire-fwd.sh <<'EOF'
#!/bin/sh
# wire-fwd.sh <wire>: the wire's forwarder, on eth0 in the wire's container: the one whose hook
# (wire-ct.sh) left its init's pid, never one found by a MAC (a container's root can set any). Waits
# while the container is down or has no eth0 (its root can delete it; the next start makes one).
set -u
w=$1
. "/etc/sekivm/wire-$w.env"
while :; do
  if read -r pid start 2>/dev/null < "/run/sekivm/ct-$w" && [ "$(sed 's/.*) //' "/proc/$pid/stat" 2>/dev/null | cut -d' ' -f20)" = "$start" ]; then
    /usr/local/lib/sekivm/confined.sh "$CT" "$pid" || exit 1
    if [ -n "$(nsenter -t "$pid" -n ip -o link show dev eth0 type tun 2>/dev/null)" ]; then
      # again: wire-id.sh may have given the wire another MAC since this began
      . "/etc/sekivm/wire-$w.env"
      exec nsenter -t "$pid" -n /usr/local/bin/sekivm-cable fwd -connect "vsock:2:$PORT" -dev eth0 -mac "$MAC" -mtu "$MTU" -state "/run/sekivm/fwd-$w.state"
    fi
  fi
  echo disconnected > "/run/sekivm/fwd-$w.state"
  sleep 1
done
EOF
chmod 0755 /usr/local/lib/sekivm/no-device.sh /usr/local/lib/sekivm/confined.sh /usr/local/lib/sekivm/wire-ct.sh /usr/local/lib/sekivm/wire-fwd.sh
install -d /etc/systemd/system/sekivm-fwd@.service.d
cat > /etc/systemd/system/sekivm-fwd@.service.d/sekivm-zone.conf <<'EOF'
# sekimore-vm zone VM: wire %i's TAP is eth0 in its container
[Unit]
# retried until the container runs, without giving up
StartLimitIntervalSec=0
# with the MAC of this boot's wires
After=sekivm-wire-id.service

[Service]
ExecStart=
ExecStart=/usr/local/lib/sekivm/wire-fwd.sh %i
EOF

cat > /usr/local/lib/sekivm/ct-make.sh <<'EOF'
#!/bin/bash
# ct-make.sh <container> <image>: makes the container from an Incus image of this VM, as
# <container>-next. The one in use runs on: ct-start.sh takes the new one at the container's next start.
# ct-make.sh --layer <container> <image>: for an image that is not ours: with the app layer
# (/opt/sekimore, layer.sh), whose init runs instead of the image's.
# ct-make.sh --built <settings> <container>: the same from a root tree, a tar on stdin, as a build leaves
# it (ct-build.sh), with the settings in that file: "<Incus key>=<value>" each, ended by a NUL.
# ct-make.sh --policy <container> <image>: prints the seccomp policy Incus makes for such a container.
# What confines a container is its config, set here and never taken from the image: whatever the
# image holds, the restrictions are the same.
# /home and /var/lib/docker are volumes of their own in the container's pool, so they are there again
# in the next container; what was put elsewhere in its root is not. On disk they hold the ids as the
# container sees them (security.shifted), as /work does: each container has its own uid range.
set -eu
policy='' layer='' built=''
case $1 in --policy) policy=1; shift ;; --layer) layer=1; shift ;; --built) layer=1 built=$2; shift 2 ;; esac
c=$1 img=${2:-} new=$1-next
if [ -n "$built" ]; then img=--empty; fi
. "/etc/sekivm/ct-$c.env"
fail() { echo "ERROR: $*" >&2; exit 1; }
# what programs say can hold names and words of an image or a container, without end: cut while it is
# read, the rest is let go by, and no control characters
said() { { head -c 2048; cat > /dev/null; } | LC_ALL=C tr -c '\n -~' ' '; }
# the reason: Incus's "Error: ..." line, which may come after its progress ("Creating ...")
quiet() { local o; o=$("$@" </dev/null 2>&1 | said; exit "${PIPESTATUS[0]}") || fail "$({ grep -m 1 '^Error' <<<"$o" || grep -m 1 '[^ ]' <<<"$o"; } | cut -c1-300)"; }
mkdir -p /run/sekivm
exec 9> "/run/sekivm/ct-$c.lock"; flock -n 9 || fail "$c is being made or started already"
[ -z "$policy" ] || new=$c-policy
all=$(incus list -c n -f csv </dev/null) || fail "Incus does not answer"
! grep -qx "$new" <<<"$all" || quiet incus delete -f "$new"
trap 'incus delete -f "$new" </dev/null >/dev/null 2>&1' EXIT
# nesting: docker inside; the mknod / setxattr interception: what docker's overlay2 and image
# unpacking need
quiet incus init "$img" "$new" -s "$c" -c security.nesting=true \
  -c security.syscalls.intercept.mknod=true -c security.syscalls.intercept.setxattr=true \
  -c security.idmap.isolated=true -c security.guestapi=false -c boot.autostart=false -c boot.host_shutdown_timeout=25 \
  -c raw.apparmor="$APPARMOR" -c limits.memory="$MEM" -c limits.cpu="$CPUS" -c limits.processes="$PROCS"
if [ -n "$policy" ]; then
  quiet incus start "$new"
  f=/var/lib/incus/security/seccomp/$new
  [ "$(head -n 1 "$f" 2>/dev/null)" = 2 ] || fail "no generated seccomp policy ($f)"
  cat "$f"; exit
fi
[ -s /var/lib/sekivm/zone-seccomp ] || fail "no /var/lib/sekivm/zone-seccomp"
quiet incus config device set "$new" root size="$DISK"
root=/var/lib/incus/storage-pools/$c/containers/$new/rootfs
[ -d "$root" ] && [ ! -L "$root" ] || fail "no root for $new"
if [ -n "$built" ]; then
  # the tar comes from the container, so what unpacks it can write nowhere but in the new root, and
  # has no network and opens no device: a link in the tar leads nowhere else. It may make device nodes,
  # or an image with one could not be used; they are deleted below, before anything starts.
  # Only /dev itself is left out, hence --anchored: not each folder of that name
  systemd-run --quiet --collect --pipe --wait -p ProtectSystem=strict -p "ReadWritePaths=$root" -p ProtectHome=tmpfs -p PrivateTmp=yes \
    -p PrivateNetwork=yes -p DevicePolicy=closed -p 'DeviceAllow=block-* m' -p 'DeviceAllow=char-* m' -p ProtectKernelTunables=yes -p ProtectControlGroups=yes -p NoNewPrivileges=yes \
    tar -C "$root" --numeric-owner --xattrs --xattrs-include='*' --anchored --exclude='dev/*' --exclude='./dev/*' -xpf - 2>&1 | tail -c 4096 > "/run/sekivm/ct-$c.tar"
  [ "${PIPESTATUS[0]}" = 0 ] || fail "unpacking the built root (at most $DISK): $(tail -n 5 "/run/sekivm/ct-$c.tar" | grep -m 1 . | cut -c1-200)"
fi
# a device node of the image would be a real one in the container: Incus unpacks as this VM's root. None
# is kept (a container's /dev is made when it starts); devices.lxc is the second guard, for one that gets
# in all the same
# (nor a FIFO: the part of Incus that reads a file for us would wait at it for ever, and the root could
# not be deleted any more)
quiet find "$root" '(' -type b -o -type c -o -type p ')' -delete
if [ -n "$built" ]; then
  while IFS= read -r -d '' kv; do quiet incus config set "$new" "$kv"; done < "$built"
  # who works in it: the image's USER, looked up in the image's own files (incus reads them inside the
  # root). exec and shell take user.sekivm.login, the layer's init SEKIVM_USER
  user=$(incus config get "$new" user.sekivm.user </dev/null)
  login=$({ timeout -k 5 20 incus file pull "$new/etc/passwd" - </dev/null 2>/dev/null | head -c 1048576; echo; echo ::::; timeout -k 5 20 incus file pull "$new/etc/group" - </dev/null 2>/dev/null | head -c 1048576; } | LC_ALL=C tr -d '\000-\011\013-\037\177' \
    | awk -F: -v who="${user:-0}" 'BEGIN { n = split(who, w, ":"); u = w[1]; g = w[2]; num = u ~ /^[0-9]+$/; if (num) { uid = u; gid = 0; name = u } }
      $0 == "::::" { groups = 1; next }
      !groups && !hit && ((num && $3 == u) || (!num && $1 == u)) && $3 ~ /^[0-9]+$/ && $4 ~ /^[0-9]+$/ { hit = 1; name = $1; uid = $3; gid = $4; home = $6; sh = $7 }
      groups && n > 1 && $1 == g && $3 ~ /^[0-9]+$/ { gg = $3 }
      END { if (n > 1) gid = g ~ /^[0-9]+$/ ? g : gg
        if (uid == "" || gid == "" || length(uid) > 9 || length(gid) > 9) exit 1
        print uid ":" gid ":" name ":" (home ~ /^\// ? home : "/") ":" (sh ~ /^\// && sh !~ /\/(nologin|false)$/ ? sh : "/bin/sh") }') || fail "the image's USER $(echo "$user" | cut -c1-60) is not in its /etc/passwd or /etc/group"
  # a shell that the image names and does not have
  sh=${login##*:}; [ "$(timeout -k 5 20 incus file pull "$new$sh" - </dev/null 2>/dev/null | head -c 1 | wc -c)" = 1 ] || login=${login%:*}:/bin/sh
  quiet incus config set "$new" user.sekivm.login="$login"
  quiet incus config set "$new" environment.SEKIVM_USER="$(cut -d: -f1,2 <<<"$login")"
fi
quiet incus config device add "$new" work disk source=/srv/work path=/work shift=true
init=
if [ -n "$layer" ]; then
  # no readonly=true: Incus would mount it again with that alone, without nosuid,nodev
  quiet incus config device add "$new" app disk source=/srv/layer path=/opt/sekimore
  init='lxc.init.cmd = /opt/sekimore/init'
fi
mkdir -p "/run/sekivm/gateway/$c"
quiet incus config device add "$new" gateway disk source="/run/sekivm/given/$c" path=/opt/sekimore/gateway
vols=$(incus storage volume list "$c" type=custom -c n -f csv </dev/null) || fail "Incus does not list the volumes of $c"
for v in home:/home docker:/var/lib/docker; do
  if ! grep -qx "${v%%:*}" <<<"$vols"; then
    quiet incus storage volume create "$c" "${v%%:*}" security.shifted=true
    chmod 0755 "/var/lib/incus/storage-pools/$c/custom/default_${v%%:*}"
  fi
  quiet incus config device add "$new" "${v%%:*}" disk pool="$c" source="${v%%:*}" path="${v#*:}"
done
# its DNS, before anything in it starts: the gateway on its wire
t=$(mktemp -d); trap 'rm -r "${t:?}"; incus delete -f "$new" </dev/null >/dev/null 2>&1' EXIT
echo "nameserver $GW" > "$t/resolv.conf"; echo "$c" > "$t/hostname"
for f in resolv.conf:/etc/resolv.conf hostname:/etc/hostname hostname:/etc/sekivm-container; do
  # a link in the image would lead elsewhere (/run, often): the file itself has to be there
  incus file delete "$new${f#*:}" </dev/null >/dev/null 2>&1 || :
  quiet incus file push -p --mode 0644 "$t/${f%%:*}" "$new${f#*:}"
done
quiet incus config set "$new" raw.seccomp="$(cat /var/lib/sekivm/zone-seccomp)"
quiet incus config set "$new" raw.lxc="$(printf 'lxc.hook.start-host = /usr/local/lib/sekivm/wire-ct.sh up %s %s %s\nlxc.hook.stop = /usr/local/lib/sekivm/wire-ct.sh down %s\n%s\n%s\n' "$WIRE" "$ADDR" "$GW" "$WIRE" "$(cat /etc/sekivm/devices.lxc)" "$init")"
# a build's tar that was cut between two files is a good one all the same, of half the image: so what
# made it has to have ended well (ct-build.sh writes its exit code there), and nobody has cancelled
if [ -n "${EXPORTED:-}" ]; then
  for _ in $(seq 60); do [ ! -s "$EXPORTED" ] || break; sleep 0.5; done
  [ "$(cat "$EXPORTED" 2>/dev/null)" = 0 ] || fail "docker export did not end well"
  [ ! -e "${CANCELLED:-/nonexistent}" ] || fail "cancelled"
fi
# last: one that was only half made is never taken
quiet incus config set "$new" user.sekivm.made=true
trap 'rm -r "${t:?}"' EXIT
echo "$new is made from $([ -n "$built" ] && echo "a build" || echo "$img"); $c uses it from its next start on (ct-start.sh $c, or a boot of the VM)"
EOF
cat > /usr/local/lib/sekivm/ct-start.sh <<'EOF'
#!/bin/bash
# ct-start.sh <container>: starts it when it does not run; with a new one made by ct-make.sh waiting,
# that one. The one before is kept as <container>-old until the new one has started, confined, and its
# init has lived for 5 s; then the new one is marked good. Otherwise the new one is deleted and the one
# before starts again: exit 3.
# The names and the mark tell how far a run got, so one that was cut off anywhere is finished first by
# the next: with an unmarked <container>, <container>-old is the last good one; with a marked one, a
# leftover. So the one that is kept when a new one takes over has always passed.
set -u
# --boot: one built from a Dockerfile waits for the host (ct-build.sh --start), which knows what is approved
boot=; [ "$1" != --boot ] || { boot=1; shift; }
c=$1 say=
fail() { echo "ERROR: $*" >&2; exit 1; }
# what programs say can be the container's words, without end: cut while it is read, the rest is let
# go by, and no control characters
said() { { head -c 2048; cat > /dev/null; } | LC_ALL=C tr -c '\n -~' ' '; }
run() { local o r; o=$("$@" </dev/null 2>&1 | said; exit "${PIPESTATUS[0]}") || { r=$?; say=$(grep -m 1 '[^ ]' <<<"$o" | cut -c1-300); return $r; }; }
has() { grep -qx "$1" <<<"$all"; }
look() { all=$(incus list -c n -f csv </dev/null) || fail "Incus does not answer"; }
running() { [ "$(incus list "^$c\$" -c s -f csv </dev/null)" = RUNNING ]; }
good() { [ "$(incus config get "$c" user.sekivm.good </dev/null 2>/dev/null)" = true ]; }
# on_trial: there is a last good one to go back to
on_trial() { has "$c-old" && ! good; }
drop_old() { run incus delete -f "$c-old" || echo "$c-old is not deleted: $say" >&2; look; }
mkdir -p /run/sekivm
exec 9> "/run/sekivm/ct-$c.lock"; flock 9
mkdir -p "/run/sekivm/gateway/$c"
look
# already running (the host's word came first): nothing to hold
if [ -n "$boot" ] && ! running; then
  built() { [ -n "$(incus config get "$1" user.sekivm.dockerfile </dev/null 2>/dev/null)" ]; }
  for x in "$c-next" "$c" "$c-old"; do
    has "$x" || continue
    [ "$x" != "$c-next" ] || [ "$(incus config get "$x" user.sekivm.made </dev/null)" = true ] || continue
    if built "$x"; then touch "/run/sekivm/held-$c"; echo "$c is built from a Dockerfile: it starts when the host says which is approved"; exit 0; fi
  done
fi
# homes: what the image has in /home and the volume has not. Only here, where no container uses the
# volume: a link put there meanwhile would lead this copy out of it. What does not work leaves that home
# out, until the next start: the volume is the container's, which could stop its replacement otherwise
homes() {
  local from=/var/lib/incus/storage-pools/$c/containers/$c/rootfs/home to=/var/lib/incus/storage-pools/$c/custom/default_home f n t r=0
  [ "$(incus config get "$c" user.sekivm.homes </dev/null)" != true ] || return 0
  if [ -d "$from" ] && [ ! -L "$from" ]; then
    rm -rf "${to:?}"/.sekivm-new.* 2>/dev/null
    while IFS= read -r -d '' f; do
      n=${f##*/}; { [ ! -e "$to/$n" ] && [ ! -L "$to/$n" ]; } || continue
      { t=$(mktemp -d "$to/.sekivm-new.XXXXXXXX" 2>&1) || { say=$t t=; false; }; } && run cp -a --reflink=auto "$f" "$t/new" && run find "$t/new" '(' -type b -o -type c ')' -delete && run mv -T "$t/new" "$to/$n" \
        || { r=1; echo "/home/$n of the new $c is left out: $say" | said >&2; }
      [ -z "$t" ] || rm -rf "${t:?}"
    done < <(find "$from" -mindepth 1 -maxdepth 1 -print0)
  fi
  [ $r != 0 ] || run incus config set "$c" user.sekivm.homes=true || echo "$say" >&2
}
pid() { incus list "^$c\$" -c p -f csv </dev/null; }
up() {
  local p
  running || { homes; run incus start "$c" || return 1; }
  run /usr/local/lib/sekivm/confined.sh "$c" || return 1
  if on_trial; then
    p=$(pid); sleep 5
    [ "${p:-0}" -gt 0 ] && [ "$(pid)" = "$p" ] || { say="its init ended within 5 s"; return 1; }
  fi
  good || run incus config set "$c" user.sekivm.good=true || { say="it is not marked good: $say"; return 1; }
}
# a container made since the gateway's files came does not use them yet. After a boot there are none
# until the host hands them over
files_in() {
  [ -L "/run/sekivm/gateway/$c/.now" ] || return 0
  run timeout -k 5 90 /usr/local/lib/sekivm/gateway-in.sh "$c" 9>&- || {
    case $? in 124 | 137) say="not done after 90 s" ;; esac
    echo "$c runs, but not with its gateway's files: ${say:-no reason given}" >&2
  }
}
next() { has "$c-next" && [ "$(incus config get "$c-next" user.sekivm.made </dev/null)" = true ]; }
# settle: starts <container> and checks it; one on trial that fails gives way to the one before
settle() {
  local trial='' why
  ! on_trial || trial=1
  if up; then
    files_in
    if [ -n "$trial" ]; then drop_old; echo "$c is the new one"; else echo "$c runs"; fi
    return 0
  fi
  [ -n "$trial" ] || fail "$c: $say"
  # not the new one's fault: both stay, and the next start tries it again
  [ "$(systemctl is-system-running 2>/dev/null)" != stopping ] || fail "this VM shuts down, the new $c is not tried to the end"
  why=$say
  { run incus delete -f "$c" && run incus rename "$c-old" "$c"; } || fail "the new $c does not start ($why), and the one before is not back: $say"
  look
  up || fail "the new $c does not start ($why), nor does the one before: $say"
  files_in
  echo "ERROR: the new $c does not start, the one before runs again: $why" >&2
  return 3
}

if has "$c" && has "$c-old" && good; then drop_old; fi
was=; ! running || was=1
if [ -n "$was" ] && ! on_trial; then echo "$c runs already; a new one waits until it is stopped"; exit 0; fi
if has "$c" && on_trial; then
  settle; r=$?
  { [ -z "$was" ] && next; } || exit $r
  run incus stop "$c" --timeout 30 || run incus stop -f "$c" || fail "$say"
fi
if next; then
  # a leftover that cannot be deleted: no name for the good one to wait under
  if has "$c" && has "$c-old"; then echo "the new $c is not taken: $c-old is in the way" >&2
  elif has "$c"; then run incus rename "$c" "$c-old" || echo "the new $c is not taken: $say" >&2; fi
  look
  has "$c" || run incus rename "$c-next" "$c" || echo "the new $c is not taken: $say" >&2
  look
fi
if ! has "$c" && has "$c-old"; then run incus rename "$c-old" "$c" || fail "$say"; look; fi
settle
EOF
cat > /usr/local/lib/sekivm/ct-build.sh <<'EOF'
#!/bin/bash
# ct-build.sh <container> [<name>=<value> ...] < Dockerfile     (the pairs: its build arguments)
# ct-build.sh --live <container> ...                            the same, with docker's output on stdout too
# ct-build.sh --log <container>                                 what the last build, or this one, printed
# ct-build.sh --cancel <container> [<pid>]                      stops the build that runs; only if <pid> is its
# ct-build.sh --image <container>                               the image's own container from the next start on:
#                                                               what was built is not taken any more
# ct-build.sh --start <container> [<sha256>]                     starts it unless it runs; one built from another
#                                                               Dockerfile than <sha256> (none: than any) is not
#                                                               started nor kept: the image's own in its place
# Builds from exactly the bytes on stdin, in the container's own dockerd: so what the Dockerfile runs
# has this container's wire, rules, limits and confinement, and nothing of it runs in the VM. There is
# no build context: COPY and ADD of local files fail. The result becomes <container>-next (ct-make.sh),
# used from the next start on. Until then, and when a build fails, the container in use stays as it is.
# In /var/lib/sekivm/build/<container>: Dockerfile, state (one line: "building", "ok" or "FAIL", with the
# sha256 of the file), log and log.old (the last LOG_KIB to twice that, readable while it runs).
# All that comes back from the container is what its root wants it to be: checked here before it is used.
set -eu
LOG_KIB=2048 FILE_KIB=1024 SECS=${BUILD_SECS:-3600} FREE_MIB=1024 KEEP_MIB=512
lib=/usr/local/lib/sekivm tag=sekivm-build:latest
cancel='' live='' log='' image='' start=''
case ${1:-} in --cancel) cancel=1; shift ;; --live) live=1; shift ;; --log) log=1; shift ;; --image) image=1; shift ;; --start) start=1; shift ;; esac
# trusted too: the host sends only the Dockerfile the person approved, and nothing in a zone reaches this
c=${1:-}; [ -f "/etc/sekivm/ct-$c.env" ] || { echo "usage: ct-build.sh [--live|--log|--cancel|--image] sandbox|trusted [<name>=<value> ...] < Dockerfile" >&2; exit 2; }
shift
d=/var/lib/sekivm/build/$c; mkdir -p "$d" /run/sekivm
if [ -n "$image" ]; then
  exec 8> "/run/sekivm/build-$c.lock"; flock -n 8 || { echo "ERROR: a build of $c runs" >&2; exit 1; }
  made() { [ "$(incus config get "$1" user.sekivm.made </dev/null 2>/dev/null)" = true ]; }
  built() { [ -n "$(incus config get "$1" user.sekivm.dockerfile </dev/null 2>/dev/null)" ]; }
  if made "$c-next"; then
    built "$c-next" || { echo "the image's own $c waits for its next start already"; exit 0; }
  elif ! built "$c"; then
    echo "$c is the image's own container"; exit 0
  fi
  o=$("$lib/ct-make.sh" "$c" sekivm-zone 2>&1) || { echo "ERROR: $(echo "$o" | tail -n 1 | sed 's/^ERROR: //' | tr -d '\000-\037\177' | cut -c1-300)" >&2; exit 1; }
  echo "the image's own $c is ready: $c uses it from its next start on"
  exit 0
fi
if [ -n "$start" ]; then
  # the host's word on what is approved, at each up: a container held at boot (ct-start.sh --boot)
  # starts only after it. Nothing built from another Dockerfile starts or stays to go back to
  want=
  if [ -n "${1:-}" ]; then [[ $1 =~ ^[0-9a-f]{64}$ ]] || { echo "usage: ct-build.sh --start $c [<sha256>]" >&2; exit 2; }; want=sha256:$1; fi
  exec 8> "/run/sekivm/build-$c.lock"; flock -n 8 || { echo "ERROR: a build of $c runs" >&2; exit 1; }
  has() { incus list -c n -f csv </dev/null | grep -qx "$1"; }
  made() { [ "$(incus config get "$1" user.sekivm.made </dev/null 2>/dev/null)" = true ]; }
  other() { has "$1" && { f=$(incus config get "$1" user.sekivm.dockerfile </dev/null 2>/dev/null) || return 0; [ -n "$f" ] && [ "$f" != "$want" ]; }; }
  running() { [ "$(incus list "^$c\$" -c s -f csv </dev/null)" = RUNNING ]; }
  said=
  if { made "$c-next" && other "$c-next"; } || { ! made "$c-next" && other "$c"; }; then
    o=$("$lib/ct-make.sh" "$c" sekivm-zone 2>&1) || { echo "ERROR: the image's own $c: $(echo "$o" | tail -n 1 | sed 's/^ERROR: //' | tr -d '\000-\037\177' | cut -c1-300)" >&2; exit 1; }
    said="the image's own $c: no Dockerfile of it is approved, or another one"
  fi
  if running; then
    rm -f "/run/sekivm/held-$c"
    [ -z "$said" ] || echo "$said, from its next start on"
    exit 0
  fi
  # nor one to go back to when the image's own does not start
  for x in "$c" "$c-old"; do
    ! other "$x" || incus delete -f "$x" </dev/null >/dev/null 2>&1 || { echo "ERROR: $x is built from another Dockerfile and is not deleted" >&2; exit 1; }
  done
  rm -f "/run/sekivm/held-$c"
  o=$("$lib/ct-start.sh" "$c" 2>&1); r=$?
  [ $r = 0 ] || { echo "$o" | tail -n 3 | tr -d '\000-\011\013-\037\177' >&2; exit $r; }
  [ -z "$said" ] || echo "$said, now"
  exit 0
fi
if [ -n "$log" ]; then
  [ -e "$d/state" ] || { echo "$c was not built from a Dockerfile yet" >&2; exit 1; }
  cat "$d/log.old" "$d/log" 2>/dev/null || :; cat "$d/state"; exit 0
fi
exec 8> "/run/sekivm/build-$c.lock"
if [ -n "$cancel" ]; then
  if flock -n 8; then echo "no build of $c runs"; exit 1; fi
  [ -z "${1:-}" ] || [ "$1" = "$(cat "$d/owner" 2>/dev/null)" ] || { echo "another build of $c runs"; exit 1; }
  touch "$d/cancel"; kill -TERM "$(cat "$d/pid" 2>/dev/null)" 2>/dev/null || :
  flock -w 60 8 || { echo "ERROR: the build of $c does not end" >&2; exit 1; }
  cat "$d/state"; exit 0
fi
flock -n 8 || { echo "ERROR: a build of $c runs already" >&2; exit 1; }
# whoever reads the output may go: the build ends by --cancel, not by that
trap '' PIPE
exec 3>&1
rm -f "$d/cancel" "$d/full" "$d/pid" "$d/log.old"; : > "$d/log"
echo $$ > "$d/owner"
id='' t0=$(date +%s)
state() { echo "$*" > "$d/state.new"; mv "$d/state.new" "$d/state"; }
fail() { [ ! -e "$d/cancel" ] || set -- "cancelled after $(($(date +%s) - t0)) s"; state "FAIL $id $*"; echo "ERROR: $*" >&2 || :; trap - EXIT; exit 1; }
trap 'state "FAIL $id ended early"' EXIT
# what runs in the container, docker too, is what its root made of it: it may never end, and say no end of
# things. So each has its time, and what it says is cut off before anything here waits for a line's end
# (--cancel ends the one that runs: its pid; and it ends when nothing reads it any more, hence PIPE)
inside() { local r=0; { trap - PIPE; exec timeout -k 5 "${T:-120}" incus exec "$c" -T --cwd / -- "$@" </dev/null; } & echo $! > "$d/pid"; wait $! || r=$?; rm -f "$d/pid"; return $r; }
one() { head -c 4096 | tr -d '\000-\037\177' | cut -c1-300; }
# errs <file> <command>...: the command, the first of its stderr in <file>
errs() { local f=$1; shift; { "$@" 2>&1 >&3 3>&- | head -c 65536 > "$f"; return "${PIPESTATUS[0]}"; } 3>&1; }
# MiB free in the container's pool
free() { echo $(($(btrfs filesystem usage -b "/var/lib/incus/storage-pools/$c" | awk '/Free \(estimated\):/ { print $3 }') / 1048576)); }
# text for a person's screen, a line at a time, its end kept when it is long
keep() {
  stdbuf -oL tr -d '\000-\010\013-\037\177' | while :; do
    stdbuf -o0 head -c $((LOG_KIB * 1024)) >> "$d/log"
    [ "$(stat -c %s "$d/log")" -ge $((LOG_KIB * 1024)) ] || break
    mv "$d/log" "$d/log.old"; : > "$d/log"
  done
}

head -c $((FILE_KIB * 1024 + 1)) > "$d/Dockerfile"
size=$(stat -c %s "$d/Dockerfile")
[ "$size" -gt 0 ] || fail "the Dockerfile is empty"
[ "$size" -le $((FILE_KIB * 1024)) ] || fail "the Dockerfile is larger than $FILE_KIB KiB"
id=sha256:$(sha256sum < "$d/Dockerfile" | cut -d' ' -f1)
args=()
for a in "$@"; do
  [[ $a =~ ^[A-Za-z_][A-Za-z0-9_]*=[^[:cntrl:]]*$ ]] || fail "not a build argument: $(echo "$a" | one)"
  args+=(--build-arg "$a")
done
[ "$(incus list "^$c\$" -c s -f csv </dev/null)" = RUNNING ] || fail "$c does not run, and the build runs in it"
free=$(free)
[ "$free" -ge $FREE_MIB ] || fail "$free MiB free in $c's pool, a build needs $FREE_MIB at least"
state "building $id"
echo "building $id in $c, $free MiB free in its pool" || :

old=$(inside docker image inspect -f '{{.Id}}' "$tag" </dev/null 2>/dev/null | one) || old=
set +e
# a container whose pool is full may not start again: a build is stopped before that
while sleep 3; do [ "$(free)" -ge $KEEP_MIB ] || { touch "$d/full"; kill -TERM "$(cat "$d/pid")"; break; }; done >/dev/null 2>&1 3>&- 8>&- & guard=$!
# its own process group ends with it: incus exec passes the signal on, docker then stops the build
{ timeout -k 30 "$SECS" incus exec "$c" -T --cwd / --env DOCKER_BUILDKIT=1 -- docker buildx build --builder default --progress plain --tag "$tag" "${args[@]}" - < "$d/Dockerfile" 2>&1 & echo $! > "$d/pid"; [ ! -e "$d/cancel" ] || kill -TERM $!; wait $!; echo $? > "$d/rc"; } | { if [ -n "$live" ]; then tee -p -a /dev/fd/3; else cat; fi; } | keep
rc=$(cat "$d/rc"); rm -f "$d/pid"; kill $guard 2>/dev/null; wait $guard 2>/dev/null
set -e
uncancelled() { [ ! -e "$d/cancel" ] || fail; }
uncancelled
if [ -e "$d/full" ] && [ "$rc" != 0 ]; then
  inside docker builder prune -f </dev/null >/dev/null 2>&1 || :
  fail "stopped: less than $KEEP_MIB MiB were free in $c's pool; $(free) MiB are after deleting what the build left"
fi
[ "$rc" != 124 ] && [ "$rc" != 137 ] || fail "stopped after $SECS s, the time a build has"
if [ "$rc" != 0 ]; then
  step=$(cat "$d/log.old" "$d/log" 2>/dev/null | sed -n 's/^ > \(\[.*\)/\1/p' | tail -n 1 | sed 's/:$//' | one)
  why=$(cat "$d/log.old" "$d/log" 2>/dev/null | grep -E '^(ERROR|Error|error)' | tail -n 1 | sed 's/^ERROR: //' | one)
  fail "${step:+step $step: }${why:-exit $rc, see the log}"
fi

# what the image says of itself. A value with a control character could write further lines into the
# container's config: refused, not repaired
s=$(mktemp -d); trap 'rm -rf "${s:?}"; state "FAIL $id ended early"' EXIT
inside docker image inspect "$tag" </dev/null 2>/dev/null | head -c 1048576 > "$s/image" || :
jq -e 'length == 1 and (.[0].Config | type == "object") and (.[0].Id | type == "string" and length == 71 and test("^sha256:[0-9a-f]{64}$"))' "$s/image" >/dev/null 2>&1 || fail "docker does not describe what it built"
jq -e '[.[0].Config | (.Env // [])[], (.User // ""), (.WorkingDir // "") | select(type != "string" or test("[\\x00-\\x1f\\x7f]"))] | length == 0' "$s/image" >/dev/null 2>&1 \
  || fail "a control character in the image's ENV, USER or WORKDIR"
jq -e '(.[0].Config.Env // []) | length <= 100 and all(length <= 8192 and test("^[A-Za-z_][A-Za-z0-9_]*="))' "$s/image" >/dev/null 2>&1 \
  || fail "the image's ENV: at most 100, of 8 KiB, with names of letters, digits and _"
{ jq -j '(.[0].Config.Env // [])[] | "environment." + . + "\u0000"' "$s/image"
  jq -j '.[0] | "user.sekivm.user=" + (.Config.User // ""), "\u0000", "user.sekivm.workdir=" + (.Config.WorkingDir // ""), "\u0000", "user.sekivm.image=" + .Id, "\u0000"' "$s/image"
  printf 'user.sekivm.dockerfile=%s\0' "$id"; } > "$s/settings"
runs=$(jq -r '.[0].Config | [(select((.Entrypoint // []) != []) | "ENTRYPOINT"), (select((.Cmd // []) != []) | "CMD")] | join(" and ")' "$s/image")

# once more as the new container's root, next to the one in use
need=$(jq -r '.[0].Size | if type == "number" and . >= 0 and . < 1e15 then . / 1048576 | ceil else 0 end' "$s/image"); free=$(free)
. "/etc/sekivm/ct-$c.env"; most=$(($(numfmt --from=iec-i "${DISK%B}") / 1048576))
[ "$need" -le "$most" ] || fail "the image has $need MiB, and the root of $c may hold $most"
[ $((free - need)) -ge $KEEP_MIB ] || fail "the image has $need MiB and $free are free in $c's pool, of which $KEEP_MIB have to stay"

uncancelled
ct=$(errs "$s/err" inside docker create "$tag" x </dev/null | one) && [[ $ct =~ ^[0-9a-f]{64}$ ]] || fail "docker create: $(one < "$s/err")"
# tar reads on through what is no tar, so the time ends that too
o=$({ r=0; T=$((SECS / 4)) errs "$s/err" inside docker export "$ct" </dev/null || r=$?; echo $r > "$s/exported"; } | EXPORTED=$s/exported CANCELLED=$d/cancel "$lib/ct-make.sh" --built "$s/settings" "$c" 2>&1) || { inside docker rm "$ct" </dev/null >/dev/null 2>&1 || :; o=$(echo "$o" | tail -n 1 | sed 's/^ERROR: //' | one); [[ $o != "docker export did"* ]] || o="$o: $(one < "$s/err")"; fail "$o"; }
inside docker rm "$ct" </dev/null >/dev/null 2>&1 || :
[ ! -e "$d/cancel" ] || incus delete -f "$c-next" </dev/null >/dev/null 2>&1 || :
uncancelled
# the image before this one has no name any more
[ -z "$old" ] || [ "$old" = "$(jq -r '.[0].Id' "$s/image")" ] || inside docker image rm "$old" </dev/null >/dev/null 2>&1 || :
trap - EXIT; rm -rf "${s:?}"
state "ok $id $(($(date +%s) - t0))s"
echo "$o"
[ -z "$runs" ] || echo "note: the image's $runs is not run: a container here has its own init"
EOF
chmod 0755 /usr/local/lib/sekivm/ct-make.sh /usr/local/lib/sekivm/ct-start.sh /usr/local/lib/sekivm/ct-build.sh

for c in $CONTAINERS; do
  IFS=: read -r name w n <<EOF
$c
EOF
  cat > "/etc/sekivm/ct-$name.env" <<EOF
WIRE=$w
ADDR=10.100.$n.2/24
GW=10.100.$n.1
MEM=$CT_MEM
CPUS=$CT_CPUS
PROCS=$CT_PROCS
DISK=$CT_DISK
APPARMOR='$VSOCK_AA'
EOF
done
# Incus's seccomp policy for these containers, from a start of one without raw.seccomp (and without its
# wire); then the vsock rule on it. Fixed from here on: a later Incus with another policy needs a new image
{ /usr/local/lib/sekivm/ct-make.sh --policy sandbox "$IMG" && echo "$VSOCK_DENY"; } > /var/lib/sekivm/zone-seccomp 2>/tmp/sekivm-ct.err \
  || { cat /tmp/sekivm-ct.err; fail "the seccomp policy: $(tail -n 1 /tmp/sekivm-ct.err)"; }
for c in $CONTAINERS; do
  name=${c%%:*}
  for x in "$name" "$name-old"; do incus delete -f "$x" >/dev/null 2>&1; done
  /usr/local/lib/sekivm/ct-make.sh "$name" "$IMG" 2>/tmp/sekivm-ct.err || fail "making $name: $(tail -n 1 /tmp/sekivm-ct.err)"
done

# each container once with everything but the cable (no forwarder in this boot): the image proves
# here that the container starts with the vsock rules and the idmapped /work, gets its
# wire with address and route from its config, and runs dockerd
checks=
for c in $CONTAINERS; do
  IFS=: read -r name w n <<EOF
$c
EOF
  mac=$(sed -n 's/^MAC=//p' "/etc/sekivm/wire-$w.env"); mtu=$(sed -n 's/^MTU=//p' "/etc/sekivm/wire-$w.env")
  /usr/local/lib/sekivm/ct-start.sh "$name" </dev/null 2>/tmp/sekivm-start.err || { start_log "$name"; fail "$name did not start with the vsock rules: $(tail -n 1 /tmp/sekivm-start.err | cut -c1-160)"; }
  ok=
  for _ in $(seq 60); do incus exec "$name" -- true >/dev/null 2>&1 && { ok=1; break; }; sleep 1; done
  [ -n "$ok" ] || { start_log "$name"; fail "incus exec $name does not answer"; }
  a=$(incus exec "$name" -- ip -4 -o addr show dev eth0 2>&1 | awk '{ print $4 }' | tr '\n' ' ')
  r=$(incus exec "$name" -- ip -4 route show default 2>&1 | tr '\n' ' ')
  m=$(incus exec "$name" -- cat /sys/class/net/eth0/address /sys/class/net/eth0/mtu 2>&1 | tr '\n' ' ')
  wk=$(incus exec "$name" -- findmnt -no OPTIONS /work 2>&1)
  # shellcheck disable=SC2016 # perl's variables
  v=$(incus exec "$name" -- perl -e 'use Socket; socket(my $s, 40, SOCK_STREAM, 0) or die "$!\n"; print "open\n"' 2>&1)
  pid=$(incus list "^$name\$" -c p -f csv)
  aa=$(/usr/local/lib/sekivm/confined.sh "$name" "$pid" 2>&1) && aa=
  # the AppArmor rule by itself: the same call under the container's profile without its seccomp
  # filter, and (the control) under neither
  # shellcheck disable=SC2016 # perl's variables
  sock='use Socket; socket(my $s, 40, SOCK_STREAM, 0) or die "$!\n"; print "open\n"'
  va=$(aa-exec -p "$(cut -d' ' -f1 "/proc/$pid/attr/current" | tr -d '\0' | sed 's,//&:.*,,')" -- perl -e "$sock" 2>&1); vc=$(perl -e "$sock" 2>&1)
  ok=
  for _ in $(seq 120); do incus exec "$name" -- docker info >/dev/null 2>&1 && { ok=1; break; }; sleep 1; done
  if [ "$a" != "10.100.$n.2/24 " ] || ! echo "$r" | grep -q "default via 10.100.$n.1 dev eth0" || [ "$m" != "$mac $mtu " ]; then
    start_log "$name"; fail "$name's eth0 from its config: address '$a', route '$r', MAC and MTU '$m' (want 10.100.$n.2/24, default via 10.100.$n.1, $mac $mtu)"
  fi
  case ,$wk, in *,nosuid,*nodev,*|*,nodev,*nosuid,*) ;; *) fail "/work in $name: $wk (want nosuid,nodev)" ;; esac
  case $v in *'Address family not supported'*) ;; *) fail "socket(AF_VSOCK) in $name: '$v' (want EAFNOSUPPORT)" ;; esac
  [ -z "$aa" ] || fail "$aa"
  [ "$va" = 'Permission denied' ] && [ "$vc" = open ] || fail "socket(AF_VSOCK) under $name's AppArmor profile: '$va' (want Permission denied), without: '$vc' (want open)"
  [ -n "$ok" ] || fail "dockerd in $name did not answer: $(incus exec "$name" -- docker info 2>&1 | tail -n 1 | cut -c1-120); $(incus exec "$name" -- journalctl -u docker -n 3 --no-pager 2>&1 | tr '\n' ' ' | cut -c1-200)"
  incus stop "$name" --timeout 30 </dev/null >/dev/null 2>&1 || incus stop -f "$name" </dev/null
  # stopped: its TAP ended with it
  [ -z "$(ip -o link show type tun)" ] || fail "a TAP in the VM after $name stopped: $(ip -o link show type tun | head -n 1)"
  checks="$checks $name: eth0 $a$m, /work nosuid,nodev, vsock refused, dockerd up;"
done

# the guest's half of the folder sync; it needs the compiler, which the guest agent's part removes
bash "$(dirname "$0")/sync.sh" || fail "building the folder sync"

# the guest agent, from the next boot on; the compiler was for it alone
agent=$(dirname "$0")/agent.sh
bash "$agent" build || fail "building the guest agent"
DEBIAN_FRONTEND=noninteractive apt-get -q purge -y --autoremove rustc >/dev/null || fail "purging rustc"
bash "$agent" install || fail "installing the guest agent"

room=$(/usr/local/lib/sekivm/disk-room.sh) || fail "the disk is too small:$room"

# the wires of this boot: the host tells each zone VM the numbers of its two wires (Issue #101), so
# that two zone VMs never share a MAC or an address at the gateway. Before the containers start
cat > /usr/local/lib/sekivm/wire-id.sh <<'EOF'
#!/bin/sh
# wire-id.sh: waits (60 s) for /run/sekivm/wires, which the host writes over the control channel:
# "A=<n>" and "B=<n+1>", n odd from 1 to 63 (wire n: MACs 02:5e:c0:00:<n>:01/02, 10.100.<n>.1/.2).
# Rewrites the wires' MACs, the containers' addresses, gateways and DNS for it. Anything else in
# the file: exit 1, and the containers do not start. No file in time (an older host): the values
# of the last boot stay.
set -u
f=/run/sekivm/wires
i=0
while [ ! -f "$f" ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i + 1)); done
[ -f "$f" ] || { logger -t sekivm-wire "no wires from the host: those of the last boot"; exit 0; }
refuse() { logger -s -t sekivm-wire "the host's wires refused: $1"; exit 1; }
[ "$(wc -l < "$f")" = 2 ] || refuse "not two lines"
a=$(sed -n '1s/^A=\([1-9][0-9]\{0,1\}\)$/\1/p' "$f"); b=$(sed -n '2s/^B=\([1-9][0-9]\{0,1\}\)$/\1/p' "$f")
[ -n "$a" ] && [ -n "$b" ] || refuse "not A=<n> and B=<n>"
[ $((a % 2)) = 1 ] && [ "$a" -le 63 ] && [ "$b" = $((a + 1)) ] || refuse "A=$a B=$b is not a pair the host gives"
[ "$(cat /var/lib/sekivm/wires-now 2>/dev/null)" = "$a $b" ] && exit 0
incus admin waitready --timeout 60 || refuse "Incus is not ready"
t=$(mktemp -d)
for x in "a:$a" "b:$b"; do
  w=${x%%:*}; n=${x#*:}
  e=$(grep -lx "WIRE=$w" /etc/sekivm/ct-*.env | head -n 1); c=${e##*/ct-}; c=${c%.env}
  [ -n "$c" ] || { rm -r "${t:?}"; refuse "no container on wire $w"; }
  mac=$(printf '02:5e:c0:00:%02x:02' "$n")
  sed -i "s/^MAC=.*/MAC=$mac/" "/etc/sekivm/wire-$w.env"
  sed -i "s|^ADDR=.*|ADDR=10.100.$n.2/24|; s|^GW=.*|GW=10.100.$n.1|" "$e"
  echo "nameserver 10.100.$n.1" > "$t/resolv.conf"
  for ct in "$c" "$c-next"; do
    incus info "$ct" >/dev/null 2>&1 </dev/null || continue
    # a link in the container would lead elsewhere: the file itself
    incus file delete "$ct/etc/resolv.conf" </dev/null >/dev/null 2>&1 || :
    incus file push -p --mode 0644 "$t/resolv.conf" "$ct/etc/resolv.conf" </dev/null >/dev/null || { rm -r "${t:?}"; refuse "the DNS of $ct"; }
  done
done
rm -r "${t:?}"
echo "$a $b" > /var/lib/sekivm/wires-now
logger -t sekivm-wire "wires $a and $b"
EOF
chmod 0755 /usr/local/lib/sekivm/wire-id.sh
echo "1 2" > /var/lib/sekivm/wires-now
cat > /etc/systemd/system/sekivm-wire-id.service <<'EOF'
[Unit]
Description=sekimore-vm: the wires of this boot, from the host
Wants=incus.service
After=incus.service
Before=sekivm-zones.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/local/lib/sekivm/wire-id.sh
EOF

# at boot
cat > /etc/systemd/system/sekivm-zones.service <<'EOF'
[Unit]
Description=sekimore-vm: the zone's containers
Wants=incus.service
Requires=srv-work.mount sekivm-wire-id.service
After=incus.service srv-work.mount srv-layer.mount sekivm-wire-id.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/bin/incus admin waitready --timeout 60
# with a new container that was made meanwhile, or the one before when that one does not start
ExecStart=-/usr/local/lib/sekivm/ct-start.sh sandbox
ExecStart=-/usr/local/lib/sekivm/ct-start.sh --boot trusted
# fails when one does not run, or not confined (that one is stopped); one held for the host is not there yet
ExecStart=/bin/sh -c 'r=0; for c in sandbox trusted; do [ -e /run/sekivm/held-$$c ] || /usr/local/lib/sekivm/confined.sh $$c || r=1; done; exit $$r'

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable sekivm-wire-id.service sekivm-zones.service >/dev/null 2>&1 || fail "systemctl enable"
v=$(systemd-analyze verify sekivm-wire-id.service sekivm-zones.service sekivm-fwd@a.service 2>&1 | grep -v '^$' | head -n 3)
[ -z "$v" ] || log "systemd-analyze verify: $v"

apt-get -q clean
sync
echo "ok incus $(incus version 2>/dev/null | awk '/Server version/ { print $3 }'), disk:$room; image $IMG ${size} MB ($(uname -m)); apt $((t_apt - t0))s ($fetched), incus $((t_incus - t_apt))s, layer $((t_layer - t_image))s, image $((t_image - t_incus))s ($(head -n 1 /tmp/sekivm-debs) MB of packages, installed after $(($(tail -n 1 /tmp/sekivm-debs) - t_incus))s), total $(($(date +%s) - t0))s;$checks" > "$out"
log "$(cat "$out")"
