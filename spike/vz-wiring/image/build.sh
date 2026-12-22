#!/bin/bash
# The build of the tuned image (Issue #24), offline: in the builder VM (image/init runs it), or
# in a container (test/image-in-docker.sh). Every input is under $IN and was checked by sha256 on
# the host: repo/ the zone VM's debs, kernel.deb, gateway.tar (docker-archive), components/, and
# build.env. Writes two ext4 root filesystems: $OUT_APP (app VM) and $OUT_GW (gw VM: the same
# plus the gateway image in docker's store). $WORK must be a tmpfs (docker's overlay2 needs it).
# Lines for the host: "SEKIMORE ROW <step> <PASS|FAIL|INFO> <detail>".
set -euo pipefail
IN=${IN:-/in}
WORK=${WORK:-/work}
# shellcheck source=/dev/null
. "$IN/build.env"
export SOURCE_DATE_EPOCH LC_ALL=C.UTF-8 DEBIAN_FRONTEND=noninteractive
R=$WORK/root
up() { cut -d' ' -f1 /proc/uptime; }
row() { echo "SEKIMORE ROW build.$1 $2 $3"; }
T0=$(up)
since() { awk -v a="$1" -v b="$(up)" 'BEGIN { printf "%.0f", b - a }'; }
fail() { row "$1" FAIL "$2"; exit 1; }

# ---- a repository of exactly the locked debs (dists/ and pool/, as mmdebstrap expects) ----
mkdir -p "$WORK/repo/dists/$SUITE/main/binary-${ARCH:-arm64}"
ln -s "$IN/repo" "$WORK/repo/pool"
(cd "$WORK/repo" && apt-ftparchive packages pool > "dists/$SUITE/main/binary-${ARCH:-arm64}/Packages") 2>/dev/null \
  || fail repo "apt-ftparchive packages failed"
apt-ftparchive -o APT::FTPArchive::Release::Suite="$SUITE" -o APT::FTPArchive::Release::Codename="$SUITE" \
  -o APT::FTPArchive::Release::Architectures="${ARCH:-arm64}" -o APT::FTPArchive::Release::Components=main \
  release "$WORK/repo/dists/$SUITE" > "$WORK/Release" || fail repo "apt-ftparchive release failed"
mv "$WORK/Release" "$WORK/repo/dists/$SUITE/Release"
row repo INFO "$(grep -c '^Package:' "$WORK/repo/dists/$SUITE/main/binary-${ARCH:-arm64}/Packages") debs"

# ---- the root filesystem ----
t=$(up)
mkdir -p "$R"
# mode root: this is root in a VM of its own (or a privileged container); variant essential:
# Essential: yes plus ZONE_INCLUDE, nothing else; no Recommends. The repo holds only the
# locked debs, so apt can pick nothing else.
mmdebstrap --mode=root --variant=essential --include="$ZONE_INCLUDE" \
  --aptopt='APT::Install-Recommends "false"' \
  --customize-hook="bash $IN/customize.sh \"\$1\" $IN" \
  "$SUITE" "$R" "deb [trusted=yes] copy://$WORK/repo $SUITE main" > "$WORK/mmdebstrap.log" 2>&1 \
  || { tail -n 20 "$WORK/mmdebstrap.log"; fail mmdebstrap "see the lines above"; }
n=$(chroot "$R" dpkg-query -W -f '.\n' | wc -l)
row rootfs PASS "$n packages installed in $(since "$t")s, $(du -sm "$R" | cut -f1) MB"

# mkfs <dir> <out> <MB> <uuid>: an ext4 filesystem with these files, the same bytes for the same
# files (fixed UUID and hash seed, timestamps from SOURCE_DATE_EPOCH). Made in a file on $WORK
# first, so that the output device's geometry (mke2fs reads a block device's I/O hints) cannot
# change it; then copied, skipping zeros.
mkfs() {
  rm -f "$WORK/fs.img"
  truncate -s "$3M" "$WORK/fs.img"
  E2FSPROGS_FAKE_TIME=$SOURCE_DATE_EPOCH mke2fs -q -F -t ext4 -L sekimore-root -U "$4" -i 16384 -J size=32 \
    -E root_owner=0:0,hash_seed="$4",lazy_itable_init=0,nodiscard -d "$1" "$WORK/fs.img" || return 1
  case $2 in
    /dev/*) [ -b "$2" ] || { echo "$2 is not a block device"; return 1; } ;;   # new and empty (image.py)
    *) rm -f "$2" && truncate -s "$3M" "$2" ;;   # a file (test/image-in-docker.sh)
  esac
  dd if="$WORK/fs.img" of="$2" bs=1M conv=sparse,notrunc status=none || return 1
  rm -f "$WORK/fs.img"
}

# ---- app: dockerd's store on the data disk ----
mkdir -p "$R/etc/docker"
echo '{ "data-root": "/var/lib/sekimore/data/docker" }' > "$R/etc/docker/daemon.json"
t=$(up)
mkfs "$R" "$OUT_APP" "$APP_ROOT_MB" 5e0c0000-0000-4000-8000-00000000a001 || fail mkfs.app "mke2fs failed"
row mkfs.app PASS "in $(since "$t")s"
rm "$R/etc/docker/daemon.json"

# ---- gw: the gateway image loaded into docker's store ----
t=$(up)
mounted=
cleanup() {
  [ -n "${dpid:-}" ] && kill "$dpid" 2>/dev/null && wait "$dpid" 2>/dev/null
  for m in $mounted; do umount -l "$R${m%/}" 2>/dev/null; done
  return 0
}
trap cleanup EXIT
# docker load extracts layers in a private mount namespace and remounts "/": the root must be a
# mount point
mount --bind "$R" "$R"
mounted=/
for m in /proc /sys /dev /run /tmp; do
  case $m in
    /proc) mount -t proc proc "$R/proc" ;;
    /sys) mount -t sysfs sysfs "$R/sys" ;;
    /dev) mount --rbind /dev "$R/dev" ;;
    *) mount -t tmpfs tmpfs "$R$m" ;;
  esac
  mounted="$m $mounted"
done
mount -t cgroup2 cgroup2 "$R/sys/fs/cgroup" 2>/dev/null && mounted="/sys/fs/cgroup $mounted"
cp "$IN/gateway.tar" "$R/tmp/gateway.tar"
# no network, no iptables: only the image store is wanted
chroot "$R" dockerd --bridge=none --iptables=false --ip6tables=false --storage-driver=overlay2 \
  -H unix:///run/docker.sock > "$WORK/dockerd.log" 2>&1 &
dpid=$!
i=0
until chroot "$R" docker -H unix:///run/docker.sock info >/dev/null 2>&1; do
  i=$((i + 1))
  if [ $i -gt 120 ] || ! kill -0 "$dpid" 2>/dev/null; then tail -n 20 "$WORK/dockerd.log"; fail gateway "dockerd did not start"; fi
  sleep 0.5
done
chroot "$R" docker -H unix:///run/docker.sock load -i /tmp/gateway.tar > "$WORK/load.log" 2>&1 \
  || { cat "$WORK/load.log"; fail gateway "docker load failed"; }
id=$(chroot "$R" docker -H unix:///run/docker.sock image inspect -f '{{.Id}}' "$GW_REF") \
  || fail gateway "$GW_REF not in the store after docker load"
kill "$dpid"
wait "$dpid" 2>/dev/null || true
dpid=
cleanup
trap - EXIT
rm -f "$R/tmp/gateway.tar" "$R/var/lib/docker/engine-id"
rm -rf "$R/var/lib/docker/network" "$R/var/lib/docker/runtimes"
row gateway PASS "$GW_REF loaded as $id in $(since "$t")s, docker store $(du -sm "$R/var/lib/docker" | cut -f1) MB"
t=$(up)
mkfs "$R" "$OUT_GW" "$GW_ROOT_MB" 5e0c0000-0000-4000-8000-00000000a002 || fail mkfs.gw "mke2fs failed"
row mkfs.gw PASS "in $(since "$t")s"

for o in app:"$OUT_APP" gw:"$OUT_GW"; do
  row "sha256.${o%%:*}" INFO "$(sha256sum "${o#*:}" | cut -c1-16)... (compare across machines: same lock, same bytes?)"
done
row total INFO "$(since "$T0")s in the builder"
