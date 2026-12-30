# Runs in the container as its root, by a busybox of ours, with our public key as $1. The first line it
# prints is the host key, made once; the rest is the SSH connection. What sshd allows: sessions, sftp,
# and connections from the client's side to the container. A sandbox can change all of this for itself;
# what protects the host is the client's configuration.
# The client always says "dev". In our own image that is the user. In a container from somebody's
# Dockerfile the app layer brings sshd, and it runs as the image's user, not as root: that needs no PAM,
# no shadow and no user for sshd there. sekimore-login.so tells it who that is.
set -eu
P=/opt/sekimore
bb=$P/libexec/busybox
for c in awk chgrp chmod cut mkdir mv rm test; do eval "$c() { $bb $c \"\$@\"; }"; done
say() { echo "sekimore-vm: ssh: $*" >&2; }
umask 022
if [ -x $P/libexec/sshd ]; then
  bin=$P/libexec d=/run/sekimore/ssh sshd=$P/libexec/sshd own='^$'
  u=${SEKIVM_USER:-1000} g=''
  case $u in *:*) g=${u#*:} u=${u%%:*} ;; esac
  case $u$g in ''|*[!0-9]*) say "no such user: SEKIVM_USER"; exit 1 ;; esac
  # by uid, as the image has it now: name, group, home, shell
  l=$(awk -F: -v u="$u" '$3 == u { print $1 ":" $4 ":" $6 ":" $7; exit }' /etc/passwd 2>/dev/null) || l=
  IFS=: read -r name pg home shell <<E
$l
E
  name=${name:-$u} g=${g:-${pg:-0}} home=${home:-/}
  case $pg$g in *[!0-9]*) say "the entry of uid $u in /etc/passwd is odd: its group is no number"; exit 1 ;; esac
  [ ${#l} -lt 2000 ] || { say "the entry of uid $u in /etc/passwd is too long"; exit 1; }
  # exec needs none of this; sshd starts everything by a shell
  case $shell in ''|*/nologin|*/false) shell=/bin/sh ;; esac
  [ -x "$shell" ] || shell=/bin/sh
  [ -x "$shell" ] || shell=$P/libexec/shell/sh
  groups=$(awk -F: -v n="$name" -v g="$g" '{ m = split($4, a, ","); for (i = 1; i <= m; i++) if (a[i] == n && $3 ~ /^[0-9]+$/ && $3 < 65536) g = g "," $3 } END { print g }' /etc/group 2>/dev/null) || groups=$g
  as() { "$bin/setpriv" --reuid "$u" --regid "$g" --groups "$groups" -- "$@"; }
  export SEKIVM_LOGIN="$name:$u:$g:$home:$shell" LD_PRELOAD=$P/lib/sekimore-login.so
  [ -e /lib64/ld-linux-x86-64.so.2 ] || [ -e /lib/ld-linux-aarch64.so.1 ] \
    || say "this image has no glibc: ssh works, VS Code's server does not"
  as $bb test -w "$home" || say "$name cannot write to its home $home: VS Code's server does not install there"
else
  bin=/usr/bin d=/var/lib/sekivm-ssh sshd=/usr/sbin/sshd own='^PATH$' u=0 g=0
  [ -x $sshd ] || { say "no sshd in this container: build the zone VM's image again"; exit 1; }
fi
mkdir -p "$d"
# where sshd as root puts the part that talks before the login
[ "$u" != 0 ] || mkdir -p /run/sshd
# nobody but root can open it, and so hold it
(umask 077; : >> "$d/lock"); chmod 0600 "$d/lock"
exec 9> "$d/lock"
$bin/flock -w 10 9 || { say "another connection holds $d/lock in the container"; exit 1; }
[ -s "$d/host.pub" ] || { rm -f "$d/host"; $bin/ssh-keygen -q -t ed25519 -N '' -C '' -f "$d/host" < /dev/null >&2; }
printf '%s\n' "$1" > "$d/client.new"
mv "$d/client.new" "$d/client.pub"
# sshd starts programs without its own variables: this gives them those that exec has
(umask 077; awk -v own="$own" 'BEGIN {
  s = "SetEnv \"LANG=C.UTF-8\""
  for (k in ENVIRON) {
    v = ENVIRON[k]
    if (k ~ /^(HOME|LANG|LD_PRELOAD|LOGNAME|OLDPWD|PWD|SEKIVM_LOGIN|SHELL|SHLVL|TERM|USER|_)$/ || k ~ own) continue
    if (k !~ /^[A-Za-z_][A-Za-z0-9_]*$/ || v ~ /[[:cntrl:]]/) continue
    gsub(/[\\"]/, "\\\\&", v)
    s = s " \"" k "=" v "\""
  }
  print s
}' > "$d/sshd.new")
if [ "$u" != 0 ]; then
  chgrp "$g" "$d/host" "$d/sshd.new"
  chmod 0640 "$d/host" "$d/sshd.new"
fi
mv "$d/sshd.new" "$d/sshd.conf"
exec 9>&-
cut -d' ' -f1,2 "$d/host.pub"
set -- -i -f "$d/sshd.conf" -o HostKey="$d/host" -o AuthorizedKeysFile="$d/client.pub" \
  -o AuthenticationMethods=publickey -o PrintMotd=no \
  -o AllowTcpForwarding=local -o AllowStreamLocalForwarding=local -o PermitListen=none \
  -o AllowAgentForwarding=no -o X11Forwarding=no -o PermitTunnel=no \
  -o Subsystem="sftp internal-sftp"
[ $bin != /usr/bin ] || exec $sshd "$@" -o AllowUsers=dev -o UsePAM=yes
exec $bin/setpriv --reuid "$u" --regid "$g" --groups "$groups" -- $sshd "$@" -o UsePAM=no \
  -o SshdSessionPath=$bin/sshd-session -o SshdAuthPath=$bin/sshd-auth
