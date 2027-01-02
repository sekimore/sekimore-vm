#!/usr/bin/env bash
# gw-cross.sh <amd64 genericcloud disk.raw> <snapshot id> <out> [<work>]: as root, on an amd64
# Linux machine (Issue #257). Cross-builds sekimore-gw's arm64 package at native speed, for the arm64
# gw image, which is otherwise built under emulation where there is no KVM (GitHub's arm64 runners).
#
# The same program as image/gw/provision.sh builds in the gw VM, from pinned inputs only:
# - the build root is a copy of the pinned amd64 genericcloud image, its apt pointed at the same
#   snapshot.debian.org time as the image build (apt-snapshot.sh);
# - Debian's toolchain of that snapshot: rustc and cargo, libstd-rust-dev:arm64, the aarch64 gcc, libc
#   and binutils;
# - the pinned sekimore-gw tarball (sha256 checked), `cargo --locked`, in the folders provision.sh
#   uses, with packaging/deb/build.sh's own flags; the package made by build.sh itself (BIN=,
#   ZONE_BIN=, ARCH=arm64), its glibc floor read with the aarch64 objdump.
#
# <out>: sekimore-gw.deb; gw-cross.txt (the sekimore-gw commit, the toolchain and rustc's Debian
# version, the programs' and the package's sha256, the package's control); inventory-gw-build.tsv:
# inventory.sh's rows of the toolchain packages whose code is in the programs (Rust's library, the C
# library and GCC's runtime, static in the zone client) and the compilers, with their Built-Using,
# for licences.tsv and sources.py; SHA256SUMS of those three. Prints the sha256 of SHA256SUMS last:
# what qemu.sh --gw-sums-sha256 takes, over a channel apart from the files.
set -euo pipefail
usage="usage: gw-cross.sh <amd64 genericcloud disk.raw> <snapshot id> <out> [<work>]"
BASE=${1:?$usage} SNAPSHOT=${2:?$usage} OUT=${3:?$usage} WORK=${4:-}
[ "$(id -u)" = 0 ] || { echo "gw-cross.sh: run as root" >&2; exit 2; }
[ "$(uname -m)" = x86_64 ] || { echo "gw-cross.sh: an amd64 machine builds it" >&2; exit 2; }
[[ $SNAPSHOT =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || { echo "gw-cross.sh: $SNAPSHOT: not a snapshot id" >&2; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
WORK=${WORK:-$(mktemp -d)}
mkdir -p "$OUT" "$WORK"
OUT=$(cd "$OUT" && pwd) WORK=$(cd "$WORK" && pwd)
die() { echo "gw-cross.sh: $*" >&2; exit 1; }
pin() { python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))[sys.argv[2]])' "$REPO/third_party/sekimore-gw/pin.json" "$1"; }
COMMIT=$(pin commit) TARBALL_URL=$(pin tarball_url) TARBALL_SHA256=$(pin tarball_sha256)
[[ $COMMIT =~ ^[0-9a-f]{40}$ ]] && [[ $TARBALL_SHA256 =~ ^[0-9a-f]{64}$ ]] || die "third_party/sekimore-gw/pin.json: bad commit or sha256"
[ "$TARBALL_URL" = "https://github.com/sekimore/sekimore-gw/archive/$COMMIT.tar.gz" ] || die "the tarball URL is not the archive of $COMMIT"

# --- the build root: the pinned image, grown, apt at the snapshot ----------------------------------
disk=$WORK/root.raw m=$WORK/root
cp --sparse=always "$BASE" "$disk"
truncate -s 12G "$disk"
sfdisk -q --relocate gpt-bak-std "$disk"
echo ', +' | sfdisk -q -N 1 --no-reread "$disk" > /dev/null
bash "$HERE/apt-snapshot.sh" "$disk" "$m" "$SNAPSHOT" > "$WORK/apt-snapshot.log" 2>&1 || die "apt-snapshot.sh: $(tail -n 3 "$WORK/apt-snapshot.log")"
loop=$(losetup -P --show -f "$disk")
done_() {
  for p in dev/pts dev proc sys; do umount "$m/$p" 2>/dev/null || true; done
  umount "$m" 2>/dev/null || true
  losetup -d "$loop" 2>/dev/null || true
}
trap done_ EXIT
udevadm settle || true
e2fsck -fp "${loop}p1" > /dev/null || [ $? -le 1 ] || die "e2fsck"
resize2fs -p "${loop}p1" > /dev/null 2>&1 || die "resize2fs"
mkdir -p "$m"
mount "${loop}p1" "$m"
for p in dev dev/pts proc sys; do mount --bind "/$p" "$m/$p"; done
# the image's resolv.conf is systemd-resolved's stub, which does not run in a chroot
[ ! -e "$m/etc/resolv.conf" ] && [ ! -L "$m/etc/resolv.conf" ] || mv "$m/etc/resolv.conf" "$m/etc/resolv.conf.sekivm-own"
cp /etc/resolv.conf "$m/etc/resolv.conf"

# --- the source, where provision.sh has it -----------------------------------------------------------
b=/var/tmp/sekimore-gw-build src=/var/tmp/sekimore-gw-build/sekimore-gw-$COMMIT
mkdir -p "$m$b"
curl -fsSL --proto '=https' --retry 3 --retry-max-time 300 -o "$m$b/src.tar.gz" "$TARBALL_URL" || die "download $TARBALL_URL"
echo "$TARBALL_SHA256  $m$b/src.tar.gz" | sha256sum -c --quiet || die "the source archive is not the pinned one"
tar -xzf "$m$b/src.tar.gz" -C "$m$b"
[ -f "$m$src/packaging/deb/build.sh" ] || die "no packaging/deb/build.sh in the source"

# --- in the build root ---------------------------------------------------------------------------------
cat > "$m/root/gw-cross-in.sh" <<'IN'
set -euo pipefail
b=$1 src=$2 commit=$3
T=aarch64-unknown-linux-gnu
export DEBIAN_FRONTEND=noninteractive
dpkg --add-architecture arm64
apt-get -q update
apt-get -q install -y --no-install-recommends cargo rustc gcc libc6-dev binutils \
  gcc-aarch64-linux-gnu libc6-dev-arm64-cross binutils-aarch64-linux-gnu libstd-rust-dev:arm64
[ -d "/usr/lib/rustlib/$T/lib" ] || { echo "gw-cross: no Rust library for $T"; exit 1; }
export CARGO_HOME=$b/cargo
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
cd "$src"
cargo fetch -q --locked --target "$T"
# packaging/deb/build.sh's flags: the builder's folders are not in the programs
flags=$(printf '%s\037' "--remap-path-prefix=$src=/sekimore-gw" "--remap-path-prefix=$CARGO_HOME=/cargo")
CARGO_ENCODED_RUSTFLAGS=${flags%$'\037'} cargo build --release --locked -p sekimore-gw --target "$T"
# the zones' program: static, stripped, as build.sh makes it
CARGO_ENCODED_RUSTFLAGS="${flags}-Ctarget-feature=+crt-static" CARGO_PROFILE_RELEASE_STRIP=symbols \
  cargo build --release --locked -p sekimore-gw-zone-client --target "$T" --target-dir target/zone
BIN=target/$T/release/sekimore-gw ZONE_BIN=target/zone/$T/release/sekimore
# build.sh reads the glibc floor with `objdump`: the aarch64 one
mkdir -p /root/cross-bin
ln -sf /usr/bin/aarch64-linux-gnu-objdump /root/cross-bin/objdump
deb=$(PATH=/root/cross-bin:$PATH BIN=$BIN ZONE_BIN=$ZONE_BIN ARCH=arm64 bash packaging/deb/build.sh | tail -n 1)
glibc=$(aarch64-linux-gnu-objdump -T "$BIN" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -n 1)
[ -n "$glibc" ] || { echo "gw-cross: no glibc version in $BIN"; exit 1; }
dpkg-deb -f "$deb" Depends | grep -q "libc6 (>= $glibc)" || { echo "gw-cross: the package's Depends does not have libc6 (>= $glibc)"; exit 1; }
[ "$(dpkg-deb -f "$deb" Architecture)" = arm64 ] || { echo "gw-cross: $deb is not arm64"; exit 1; }
cp "$deb" /root/sekimore-gw.deb
{
  echo "sekimore-gw $(dpkg-deb -f "$deb" Version) arm64, cross-built on amd64"
  echo "commit: $commit"
  echo "rustc package: $(dpkg-query -W -f '${Version}' rustc)"
  rustc -vV | sed 's/^/rustc: /'
  echo "cargo: $(cargo -V)"
  echo "gcc: $(aarch64-linux-gnu-gcc --version | head -n 1)"
  echo "glibc floor: $glibc"
  sha256sum "$BIN" "$ZONE_BIN" /root/sekimore-gw.deb | sed "s|$src/||; s|/root/||"
  dpkg-deb -I "$deb" | sed 's/^/deb: /'
} > /root/gw-cross.txt
# inventory.sh's rows of the toolchain packages whose code is in the programs, and the compilers
# shellcheck disable=SC2016 # dpkg-query expands it
FMT='${binary:Package}\t${Version}\t${source:Package}\t${source:Version}\t${Built-Using}\n'
lic() { l=$(sed -n 's/^License: *\([^ ].*\)$/\1/p' "$1" 2>/dev/null | sed 's/[[:space:]]*$//' | sort -u | paste -sd ';' -); echo "${l:-NOASSERTION}"; }
dpkg-query -W -f="$FMT" | while IFS=$'\t' read -r p v sp sv bu; do
  case $p in
    rustc|cargo|libstd-rust-*:arm64|*-arm64-cross|*-aarch64-linux-gnu) ;;
    *) continue ;;
  esac
  printf 'gw-build\t%s\t%s\t%s\t%s\t%s\t%s\n' "$p" "$v" "$sp" "$sv" "$(lic "/usr/share/doc/${p%%:*}/copyright")" "$bu"
done > /root/inventory-gw-build.tsv
for p in libc6-dev-arm64-cross libstd-rust-dev:arm64; do
  grep -q $'\t'"$p"$'\t' /root/inventory-gw-build.tsv || { echo "gw-cross: no row of $p"; exit 1; }
done
IN
chroot "$m" /bin/bash /root/gw-cross-in.sh "$b" "$src" "$COMMIT" > "$WORK/build.log" 2>&1 || die "the build: $(tail -n 5 "$WORK/build.log")"
cp "$m/root/sekimore-gw.deb" "$m/root/gw-cross.txt" "$m/root/inventory-gw-build.tsv" "$OUT/"
(cd "$OUT" && sha256sum sekimore-gw.deb gw-cross.txt inventory-gw-build.tsv > SHA256SUMS)
sha256sum "$OUT/SHA256SUMS" | cut -d' ' -f1
