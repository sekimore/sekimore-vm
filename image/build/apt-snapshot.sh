#!/usr/bin/env bash
# apt-snapshot.sh <disk.raw> <mount point> <snapshot id>: as root, before the VM's first boot (Issue
# #240). Points apt of Debian's genericcloud image at snapshot.debian.org as it was at <snapshot id>
# (20270101T000000Z), so that a build takes the packages of one day, whenever it runs. Keeps the
# image's own sources aside. generic.sh puts them back. The containers' image: snapshot-zone.py.
set -euo pipefail
disk=${1:?usage: apt-snapshot.sh <disk.raw> <mount point> <snapshot id>}
r=${2:?usage: apt-snapshot.sh <disk.raw> <mount point> <snapshot id>}
id=${3:?usage: apt-snapshot.sh <disk.raw> <mount point> <snapshot id>}
[[ $id =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || { echo "apt-snapshot.sh: $id: not a snapshot id (20270101T000000Z)" >&2; exit 2; }
mkdir -p "$r"
loop=$(losetup -P --show -f "$disk")
done_() { umount "$r" 2>/dev/null || true; losetup -d "$loop" || true; }
trap done_ EXIT
udevadm settle || true
[ "$(blkid -o value -s TYPE "${loop}p1")" = ext4 ] || { echo "apt-snapshot.sh: $disk: partition 1 is not ext4" >&2; exit 1; }
mount "${loop}p1" "$r"
src=$r/etc/apt/sources.list.d/debian.sources
[ -f "$src" ] || { echo "apt-snapshot.sh: no $src" >&2; exit 1; }
# In place of the image's sources (URIs of deb.debian.org, or mirror+file lists in cloud images)
mv "$src" "$src.sekivm-own"
cat > "$src" <<SOURCES
Types: deb
URIs: http://snapshot.debian.org/archive/debian/$id/
Suites: trixie trixie-updates
Components: main
Check-Valid-Until: no
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg

Types: deb
URIs: http://snapshot.debian.org/archive/debian-security/$id/
Suites: trixie-security
Components: main
Check-Valid-Until: no
Signed-By: /usr/share/keyrings/debian-archive-keyring.gpg
SOURCES
# no other source: every package of the build from the snapshot
others=$(find "$r/etc/apt/sources.list.d" -type f \( -name '*.list' -o -name '*.sources' \) -not -name debian.sources | sed "s|^$r||")
# The genericcloud image ships a sources.list too: kept aside like debian.sources when it names a source
# (generic.sh puts it back), left as it is when it holds only comments
list=$r/etc/apt/sources.list
if grep -Eqs '^[[:space:]]*deb(-src)?[[:space:]]' "$list"; then
  grep -E '^[[:space:]]*deb(-src)?[[:space:]]' "$list" | sed 's/^/apt-snapshot.sh: kept aside from sources.list: /'
  mv "$list" "$list.sekivm-own"
fi
[ -z "${others// /}" ] || { echo "apt-snapshot.sh: other package sources in the image:$others" >&2; exit 1; }
# snapshot.debian.org is slow at times: apt waits longer and tries again
printf 'Acquire::Retries "5";\nAcquire::http::Timeout "60";\n' > "$r/etc/apt/apt.conf.d/90sekivm-snapshot"
sed 's/^/apt-snapshot.sh: /' "$src"
