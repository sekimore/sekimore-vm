#!/bin/bash
# The app layer (Issue #102): /opt/sekimore, mounted read-only into a container that was made from
# somebody's own Dockerfile, whatever Linux that is. An init of ours and docker with all it needs, from
# Debian's packages of this VM's architecture. Run once as root by provision.sh:
#   layer.sh <what is next to this in layer/> [<tree to make, /opt/sekimore>]
# Every program has this layer's own loader and libraries written into it (patchelf), so it takes
# nothing from the image, not even a libc: an image with another one (Alpine) or none works. Not
# wrappers that call the loader: dockerd and runc start themselves again by /proc/self/exe.
# The programs name /opt/sekimore, so there the tree has to be, in the containers.
#   init          the container's PID 1                 bin/      what its user calls
#   libexec/      dockerd and its helpers              lib/      the loader and the libraries
#   etc/ca/       certificates for the container to trust (*.crt), put there from the VM at any time
#   VERSIONS      the packages it came from             doc/      their licences
set -euo pipefail
src=${1:?usage: layer.sh <layer/> [<tree>]} dest=${2:-/opt/sekimore}
P=/opt/sekimore
fail() { echo "layer.sh: $*" >&2; exit 1; }
work=$(mktemp -d /var/tmp/sekivm-layer.XXXXXX); trap 'rm -rf "${work:?}"' EXIT
root=$work/root new=$work/new

pkgs=docker.io,docker-cli,docker-buildx,docker-compose,iptables,tini,busybox-static,xz-utils,apparmor,ca-certificates,procps,base-files
# extract: the packages and what they depend on, unpacked and not set up; the .debs stay, to ask them
mmdebstrap --mode=root --variant=extract --skip=cleanup/apt --include=$pkgs trixie "$root" \
  'deb http://deb.debian.org/debian trixie main' \
  'deb http://deb.debian.org/debian trixie-updates main' \
  'deb http://security.debian.org/debian-security trixie-security main' > "$work/log" 2>&1 \
  || { cat "$work/log"; fail "mmdebstrap: $(grep -m 1 '^E:' "$work/log")"; }
: > "$work/files"
for d in "$root"/var/cache/apt/archives/*.deb; do
  [ -f "$d" ] || fail "mmdebstrap kept no packages"
  p=$(dpkg-deb -f "$d" Package)
  dpkg-deb --fsys-tarfile "$d" | tar -t | sed -n "s,^\./\(.*[^/]\)\$,$p \1,p" >> "$work/files"
  dpkg-deb -W --showformat='${Package} ${Version} ${Architecture}\n' "$d" >> "$work/versions"
done

mkdir -p "$new"/{bin,libexec/cli-plugins,lib/xtables,etc/ca,doc}
used=
# take <file in the packages> <file in the layer>
take() {
  local f p
  f=$(realpath "$root/$1") || fail "no $1 in the packages"; f=${f#"$root"/}
  [ -e "$new/$2" ] || cp "$root/$f" "$new/$2"
  # a file under /lib of a package is under /usr/lib in the tree
  p=$(awk -v f="$f" '$2 == f || "usr/" $2 == f { print $1; exit }' "$work/files")
  [ -n "$p" ] || fail "$f is in no package"
  used="$used $p"
}
for f in sbin/dockerd sbin/docker-proxy sbin/runc bin/containerd bin/containerd-shim-runc-v2 bin/tini-static bin/busybox bin/xz bin/ps sbin/apparmor_parser sbin/xtables-nft-multi; do
  take "usr/$f" "libexec/${f#*/}"
done
take usr/bin/docker bin/docker
for f in docker-buildx docker-compose; do take usr/libexec/docker/cli-plugins/$f libexec/cli-plugins/$f; done
ln -s tini-static "$new/libexec/docker-init"
ln -s xz "$new/libexec/unxz"
for f in iptables iptables-save iptables-restore ip6tables ip6tables-save ip6tables-restore; do ln -s xtables-nft-multi "$new/libexec/$f"; done
for f in "$root"/usr/lib/*/xtables/*.so; do take "${f#"$root"/}" "lib/xtables/${f##*/}"; done

# the libraries: what the programs name, then what those name
elf() { [ "$(head -c 4 "$1" | tail -c 3)" = ELF ]; }
dynamic() { [ -f "$1" ] && [ ! -L "$1" ] && elf "$1" && patchelf --print-needed "$1" 2>/dev/null | grep -q .; }
libdir=$(cd "$root" && echo usr/lib/*-linux-gnu)
interp=$(patchelf --print-interpreter "$new/bin/docker"); ld=${interp##*/}
while :; do
  n=
  while read -r l; do
    [ -e "$new/lib/$l" ] || { take "$libdir/$l" "lib/$l"; n=1; }
  done < <(find "$new" -type f | while read -r f; do ! dynamic "$f" || patchelf --print-needed "$f"; done | sort -u)
  [ -n "$n" ] || break
done
[ -e "$new/lib/$ld" ] || take "$libdir/$ld" "lib/$ld"
# rpath and not runpath: LD_LIBRARY_PATH in an image's ENV does not come before it
while read -r f; do
  dynamic "$f" && [ "${f##*/}" != "$ld" ] || continue
  if patchelf --print-interpreter "$f" >/dev/null 2>&1; then patchelf --set-interpreter "$P/lib/$ld" "$f"; fi
  patchelf --force-rpath --set-rpath "$P/lib" "$f"
done < <(find "$new" -type f)

# the authorities of Debian's ca-certificates, for a dockerd in an image that has none
cat "$root"/usr/share/ca-certificates/mozilla/*.crt > "$new/etc/ca-certificates.crt"; used="$used ca-certificates"
install -m 0755 "$src/init" "$src/ca.sh" "$new/"
install -m 0644 "$src/daemon.json" "$new/etc/"
for p in $(tr ' ' '\n' <<<"$used" | sort -u); do
  mkdir "$new/doc/$p"; cp -L "$root/usr/share/doc/$p/copyright" "$new/doc/$p/" || fail "no copyright file of $p"
  grep "^$p " "$work/versions"
done > "$new/VERSIONS"
cp -rL "$root/usr/share/common-licenses" "$new/doc/" 2>/dev/null || fail "no common-licenses"
chown -R 0:0 "$new"; chmod -R u=rwX,go=rX "$new"

mkdir -p "${dest%/*}"; [ ! -e "$dest" ] || mv "$dest" "$work/old"
mv "$new" "$dest"
echo "$dest: $(du -sm "$dest" | cut -f1) MB from $(wc -l < "$dest/VERSIONS") packages; docker $(awk '$1 == "docker.io" { print $2 }' "$dest/VERSIONS")"
