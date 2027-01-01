#!/usr/bin/env bash
# inventory.sh gw|zone: in a VM whose image stage is done (image/build/qemu.sh). Prints one line per
# package, tab-separated: place, package, version, source package, source version, licences, and
# the sources it was built with (Built-Using: a signed kernel names linux, signed GRUB names grub2).
# The places: the VM (gw or zone), the containers' image (container), the app layer (layer).
# Licences are the `License:` fields of the package's copyright file (DEP-5), as written there;
# NOASSERTION when it has none. Fails when a place it should read is not there.
set -euo pipefail
vm=${1:?usage: inventory.sh gw|zone}
fail() { echo "inventory.sh: $*" >&2; exit 1; }
# shellcheck disable=SC2016 # dpkg-query expands it
FMT='${Package}\t${Version}\t${source:Package}\t${source:Version}\t${Built-Using}\n'

# licences <copyright file>
licences() {
  [ -f "$1" ] || { echo NOASSERTION; return; }
  l=$(sed -n 's/^License: *\([^ ].*\)$/\1/p' "$1" | sed 's/[[:space:]]*$//' | sort -u | paste -sd ';' -)
  echo "${l:-NOASSERTION}"
}

# rows <place> <root>: the packages dpkg has installed under <root>
rows() {
  dpkg-query --admindir="$2/var/lib/dpkg" -W -f="$FMT" | while IFS=$'\t' read -r p v sp sv bu; do
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$1" "$p" "$v" "$sp" "$sv" "$(licences "$2/usr/share/doc/$p/copyright")" "$bu"
  done
}

rows "$vm" /
[ "$vm" = zone ] || exit 0

for c in sandbox trusted; do
  root=/var/lib/incus/storage-pools/$c/containers/$c/rootfs
  [ -d "$root/var/lib/dpkg" ] || fail "no root of the container $c at $root"
  rows container "$root"
done

L=/opt/sekimore
[ -f "$L/VERSIONS" ] || fail "no $L/VERSIONS"
while read -r p v _; do
  lic=$(licences "$L/doc/$p/copyright")
  case $p in
    docker-compose) printf 'layer\t%s\t%s\tgithub.com/docker/compose\tv%s\tApache-2.0\t\n' "$p" "$v" "$v"; continue ;;
    docker-buildx) printf 'layer\t%s\t%s\tgithub.com/docker/buildx\tv%s\tApache-2.0\t\n' "$p" "$v" "$v"; continue ;;
  esac
  src=$(apt-cache show "$p=$v" 2>/dev/null | sed -n 's/^Source: *//p' | head -n 1)
  sp=${src%% *} sv=$v
  case $src in *'('*')'*) sv=${src#*(}; sv=${sv%)*} ;; esac
  [ -n "$sp" ] || sp=$p
  bu=$(apt-cache show "$p=$v" 2>/dev/null | sed -n 's/^Built-Using: *//p' | head -n 1)
  printf 'layer\t%s\t%s\t%s\t%s\t%s\t%s\n' "$p" "$v" "$sp" "$sv" "$lic" "$bu"
done < "$L/VERSIONS"
