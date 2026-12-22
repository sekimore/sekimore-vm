#!/bin/bash
# test/onevm-incus-qemu.sh, in its VM: Incus 6.0.4 and two containers with the zone containers'
# settings, one with the bare vsock rule as raw.seccomp ("bare"), one with Incus's generated
# policy plus that rule ("full", what zone-setup.sh does). Rows: "TEST ..." in /root/test.log.
exec > /root/test.log 2>&1 < /dev/null
say() { echo "TEST $*"; }
# shellcheck disable=SC2016 # perl's variables
probe='use Socket; socket(my $s, 40, SOCK_STREAM, 0) or die "socket: $!\n"; print "vsock socket ok\n"'
rule=$(cat /root/rule.txt)
modprobe vsock 2>/dev/null
for f in /etc/subuid /etc/subgid; do echo 'root:1000000:1000000000' >> "$f"; done
systemctl start incus.socket incus.service
incus admin waitready --timeout 120
incus storage create default dir >/dev/null
incus profile device add default root disk path=/ pool=default >/dev/null
incus image import /root/meta.tar.gz /root/rootfs.tar --alias t >/dev/null
say "incus $(incus version | tr '\n' ' ')"
perl -e "$probe" 2>&1 | sed 's/^vsock/control vm-root/; s/^/TEST /'
mk() {
  incus init t "$1" -c security.nesting=true -c security.syscalls.intercept.mknod=true \
    -c security.syscalls.intercept.setxattr=true -c security.idmap.isolated=true -c security.guestapi=false \
    -c limits.memory=1GiB -c limits.processes=4096 >/dev/null
}
# the policy Incus generates: from a first start without raw.seccomp (as zone-setup.sh)
mk full && incus start full && sleep 5
{ cat /var/lib/incus/security/seccomp/full; echo "$rule"; } > /root/full.seccomp
incus stop -f full
incus config set full raw.seccomp="$(cat /root/full.seccomp)"
mk bare && incus config set bare raw.seccomp="$rule"
incus config device add full ssh proxy listen=tcp:127.0.0.1:2222 connect=tcp:127.0.0.1:22 >/dev/null
for c in bare full; do
  if incus start "$c" 2>/tmp/err; then
    sleep 15
    v=$(incus exec "$c" -- perl -e "$probe" 2>&1)
    # shellcheck disable=SC2016 # perl's variables
    u=$(incus exec "$c" -- perl -e 'use Socket; socket(my $s, AF_INET, SOCK_STREAM, 0) or die "inet: $!\n"; socket(my $t, AF_UNIX, SOCK_STREAM, 0) or die "unix: $!\n"; print "inet+unix ok\n"' 2>&1)
    b=$(timeout 5 bash -c 'exec 3<>/dev/tcp/127.0.0.1/2222; head -c 7 <&3' 2>&1)
    incus exec "$c" -- systemctl is-active -q docker || sleep 30
    incus file push /root/alpine.tar "$c/root/alpine.tar" >/dev/null
    d=$(incus exec "$c" -- sh -c 'docker load -i /root/alpine.tar >/dev/null && docker run --rm --network none alpine:3.20 echo nested-ok' 2>&1 | tr '\n' ' ')
    n=$(incus exec "$c" -- docker run --rm --network none alpine:3.20 grep Seccomp_filters /proc/self/status 2>&1)
    say "$c START OK | vsock: $v | $u | proxy ssh banner: $b | docker: $d | nested $n"
    incus stop -f "$c"
  else
    say "$c START FAILED $(tail -n 1 /tmp/err)"
    incus info --show-log "$c" 2>&1 | grep ERROR | head -n 3 | sed "s/^/TEST $c log: /"
  fi
done
say DONE
sync
systemctl poweroff
