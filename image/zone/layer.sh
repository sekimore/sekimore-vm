#!/bin/bash
# The app layer (Issue #102): /opt/sekimore, mounted read-only into a container that was made from
# somebody's own Dockerfile, whatever Linux that is. An init of ours and docker with all it needs, from
# Debian's packages of this VM's architecture; Compose and buildx from their releases (layer/plugins.sh).
# Run once as root by provision.sh:
#   layer.sh <what is next to this in layer/> [<tree to make, /opt/sekimore> [<what plugins.sh has made>]]
# Every program has this layer's own loader and libraries written into it, so it takes
# nothing from the image, not even a libc: an image with another one (Alpine) or none works. Not
# wrappers that call the loader: dockerd and runc start themselves again by /proc/self/exe.
# The programs name /opt/sekimore, so there the tree has to be, in the containers.
#   init          the container's PID 1                 bin/      what its user calls
#   libexec/      dockerd and its helpers              lib/      the loader and the libraries
#   gateway/      empty: where the files of the zone's gateway are mounted, as this tree is read-only;
#                 its ca.crt becomes trusted in the container (ca.sh)
#   VERSIONS      the packages it came from             doc/      their licences
set -euo pipefail
src=${1:?usage: layer.sh <layer/> [<tree> [<plugins>]]} dest=${2:-/opt/sekimore} plugins=${3:-}
P=/opt/sekimore
fail() { echo "layer.sh: $*" >&2; exit 1; }
work=$(mktemp -d /var/tmp/sekivm-layer.XXXXXX); trap 'rm -rf "${work:?}"' EXIT
root=$work/root new=$work/new

pkgs=docker.io,docker-cli,iptables,tini,busybox-static,xz-utils,apparmor,ca-certificates,openssh-client,openssh-server,util-linux,procps,base-files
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
  # shellcheck disable=SC2016 # dpkg's own fields
  dpkg-deb -W --showformat='${Package} ${Version} ${Architecture}\n' "$d" >> "$work/versions"
done

mkdir -p "$new"/{bin,libexec/{cli-plugins,plugins},lib/xtables,etc,gateway,doc}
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
for f in sbin/dockerd sbin/docker-proxy sbin/runc bin/containerd bin/containerd-shim-runc-v2 bin/tini-static bin/busybox bin/xz bin/ps bin/ssh-keygen bin/ssh-add bin/setpriv bin/flock sbin/sshd lib/openssh/sshd-session lib/openssh/sshd-auth sbin/apparmor_parser sbin/xtables-nft-multi; do
  take "usr/$f" "libexec/${f##*/}"
done
take usr/bin/docker bin/docker
[ -n "$plugins" ] || { plugins=$work/plugins; bash "$src/plugins.sh" "$plugins"; }
cp "$plugins"/docker-{buildx,compose} "$new/libexec/plugins/"
for f in buildx compose; do install -m 0755 "$src/plugin" "$new/libexec/cli-plugins/docker-$f"; done
ln -s xz "$new/libexec/unxz"
# by itself: dockerd has libexec/ in its PATH
mkdir "$new/libexec/shell"; ln -s ../busybox "$new/libexec/shell/sh"
cc -shared -fPIC -O2 -Wall -Werror -o "$new/lib/sekimore-login.so" "$src/login.c" || fail "login.c"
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
ln -s "$ld" "$new/lib/ld.so"
# the library path by patchelf. rpath and not runpath: LD_LIBRARY_PATH in an image's ENV does not come
# before it. The loader in place, by a name that is no longer than Debian's: patchelf writing both made
# segments of amd64's containerd overlap, and it crashed. So no file leaves here with such
cat > "$work/loader.pl" <<'PL'
my ($f, $loader) = @ARGV;
open(my $h, '+<:raw', $f) or die "$f: $!\n";
sub at { my ($o, $n) = @_; seek($h, $o, 0); read($h, my $b, $n) == $n or die "$f: too short\n"; $b }
my ($off, $size, $n) = (unpack('Q<', at(0x20, 8)), unpack('S<2', at(0x36, 4)));
my @load;
for my $i (0 .. $n - 1) {
  my ($type, undef, $o, $v, undef, $len, $mem) = unpack('L<2Q<5', at($off + $i * $size, 48));
  push @load, [$v, $v + $mem] if $type == 1 && $mem;
  next unless $type == 3;
  length($loader) < $len or die "$f: no room for $loader\n";
  seek($h, $o, 0); print $h $loader . "\0" x ($len - length($loader));
}
close($h) or die "$f: $!\n";
@load = sort { $a->[0] <=> $b->[0] } @load;
for (1 .. $#load) { ($load[$_ - 1][1] + 0xfff) >> 12 <= $load[$_][0] >> 12 or die "$f: segments overlap\n" }
PL
while read -r f; do
  dynamic "$f" && [ "${f##*/}" != "$ld" ] || continue
  patchelf --force-rpath --set-rpath "$P/lib" "$f"
  perl "$work/loader.pl" "$f" "$P/lib/ld.so" || fail "${f#"$new"/} is not usable"
done < <(find "$new" -type f)

# the authorities of Debian's ca-certificates, for a dockerd in an image that has none
cat "$root"/usr/share/ca-certificates/mozilla/*.crt > "$new/etc/ca-certificates.crt"; used="$used ca-certificates"
mkdir "$new/etc/apparmor.d"; cp -r "$root"/etc/apparmor.d/{abi,abstractions,tunables} "$new/etc/apparmor.d/"
mkdir "$new/etc/apparmor"; echo '# nothing: the features of the running kernel' > "$new/etc/apparmor/parser.conf"
install -m 0755 "$src/init" "$src/ca.sh" "$new/"
install -m 0644 "$src/daemon.json" "$new/etc/"
install -m 0644 "$src/profile.sh" "$new/"
for p in $(tr ' ' '\n' <<<"$used" | sort -u); do
  mkdir "$new/doc/$p"; cp -L "$root/usr/share/doc/$p/copyright" "$new/doc/$p/" || fail "no copyright file of $p"
  grep "^$p " "$work/versions"
done > "$new/VERSIONS"
cp -r "$plugins/doc/." "$new/doc/"; cat "$plugins/VERSIONS" >> "$new/VERSIONS"
cp -rL "$root/usr/share/common-licenses" "$new/doc/" 2>/dev/null || fail "no common-licenses"
chown -R 0:0 "$new"; chmod -R u=rwX,go=rX "$new"
odd=$(find "$new" \( ! -type f ! -type d ! -type l \) -o -perm /6000 | head -n 3)
[ -z "$odd" ] || fail "neither file, folder nor link, or setuid: $odd"

mkdir -p "${dest%/*}"; [ ! -e "$dest" ] || mv "$dest" "$work/old"
mv "$new" "$dest"
if [ "$dest" = "$P" ]; then
  # each once, with its own loader and libraries
  for f in "bin/docker --version" "libexec/dockerd --version" "libexec/containerd --version" "libexec/containerd-shim-runc-v2 -v" "libexec/runc --version" \
    "libexec/docker-proxy --help" "libexec/xz --version" "libexec/ps --version" "libexec/apparmor_parser --version" "libexec/iptables --version" \
    "libexec/cli-plugins/docker-buildx version" "libexec/cli-plugins/docker-compose version" "libexec/tini-static --version" "libexec/setpriv --version" "libexec/flock --version" "libexec/sshd -V" "libexec/ssh-keygen -q -t ed25519 -N x -f $work/key"; do
    # shellcheck disable=SC2086 # a program and its argument
    "$P"/$f >/dev/null 2>"$work/err" </dev/null || fail "$f: exit $? $(head -n 1 "$work/err")"
  done
  # 2: it runs, and there is no agent
  r=0; env -u SSH_AUTH_SOCK "$P/libexec/ssh-add" -L >/dev/null 2>&1 || r=$?
  [ $r = 2 ] || fail "ssh-add: exit $r"
fi
echo "$dest: $(du -sm "$dest" | cut -f1) MB from $(wc -l < "$dest/VERSIONS") packages; docker $(awk '$1 == "docker.io" { print $2 }' "$dest/VERSIONS"), compose $(awk '$1 == "docker-compose" { print $2 }' "$dest/VERSIONS")"
