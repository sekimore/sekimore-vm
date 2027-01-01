#!/bin/bash
# The zones.* rows of accept-gw.ps1: what holds between the two containers of the zone VM, from
# spike/vz-wiring's zone-check.sh (Issue #29) for image/zone/provision.sh. Runs as root in the
# zone VM as a unit (minutes: longer than a command on the control channel may take), after
# "zone.sh push". Uses the spike's zone-lib.sh, copied next to it.
#   zones-check.sh checks <allowed> <trusted-only> <denied>    the rows across both containers
#   zones-check.sh restarts <allowed> <trusted-only> <denied>  /work back to its size; starts that are
#                                                              refused, a full pool, restarts and reboot
# The names are the gateway's: allowed on both wires, on wire b only, on neither.
# Prints "ROW <step> PASS|FAIL|INFO <detail>" per row and "DONE" at the end; accept-gw.ps1 knows
# which rows to expect, and one that is missing is a FAIL there.
# shellcheck disable=SC2016,SC2319 # scripts for the containers' shells, in single quotes; row takes
# the exit code of the whole condition before it
set -u
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=SCRIPTDIR/../../../spike/vz-wiring/guest/onevm/zone-lib.sh
. "$here/zone-lib.sh"
IN=/opt/sekivm/accept
S=sandbox T=trusted
NESTED=sekivm-nested
MODE=$1 ALLOWED=$2 TRUSTED_ONLY=${3:-} DENIED=${4:-}

one() { tr '\t\n' '  ' | sed 's/  */ /g; s/ $//'; }
res() { echo "ROW $1 $2 $(echo "$3" | tr '\t\n' '  ' | sed 's/  */ /g' | cut -c1-600)"; }
# row <step> <condition's exit code> <detail when it holds> [<detail when not>]
row() { if [ "$2" = 0 ]; then res "$1" PASS "$3"; else res "$1" FAIL "${4:-$3}"; fi; }
wait_for() { _t=$1; shift; for _ in $(seq "$_t"); do "$@" >/dev/null 2>&1 </dev/null && return 0; sleep 1; done; return 1; }
nosuid() { case ",$1," in *,nosuid,*nodev,*|*,nodev,*nosuid,*) return 0 ;; esac; return 1; }
work_opts() { cx "$1" awk '$5 == "/work" { print $6 }' /proc/self/mountinfo </dev/null 2>&1 | tail -n 1; }
# https <c> <name>: as a user there would: by name, the certificate checked; the status or curl's exit code
https() { cx "$1" curl -sS -o /dev/null -m 15 -w '%{http_code}' "https://$2/" </dev/null 2>/dev/null || echo " curl exit $?"; }
good() { case $1 in 2??|3??) return 0 ;; esac; return 1; }
nested() { _c=$1; shift; cx "$_c" timeout 90 docker run --rm "$@" </dev/null 2>&1; }

# ---- unprivileged, a uid range each --------------------------------------------------------------
check_unpriv() {
  for c in $S $T; do
    m=$(root_map "$(cpid "$c")"); host=$(echo "$m" | awk '{ print $2 }')
    [ "$(cprivileged "$c")" = false ] && [ -n "$host" ] && [ "$host" != 0 ]
    row "$c.unprivileged" $? "not privileged; its root is uid $host in the zone VM (uid_map $m)" "privileged=$(cprivileged "$c"), uid_map '${m:-none}'"
  done
  mS=$(root_map "$(cpid $S)"); mT=$(root_map "$(cpid $T)")
  [ -n "$mS" ] && [ -n "$mT" ] && awk -v a="$mS" -v b="$mT" 'BEGIN { split(a, x, " "); split(b, y, " ");
    exit !(x[2] != 0 && y[2] != 0 && (x[2] + x[3] <= y[2] || y[2] + y[3] <= x[2])) }'
  row idmap $? "a uid range each: $S ($mS), $T ($mT), no overlap" "the ranges overlap or are missing: $S ($mS), $T ($mT)"
  # what an escape would be worth: a process with sandbox's root uid, in the VM's user namespace,
  # that sees trusted's root filesystem as trusted does (its mount namespace: on the disk the files
  # are uid 0's, an idmapped mount makes them trusted's). Control: trusted's own root uid
  tryw() { nsenter -t "$(cpid $T)" -m setpriv --reuid="$1" --regid="$1" --clear-groups sh -c 'touch /etc/sekivm-escape && rm -f /etc/sekivm-escape' 2>/dev/null; }
  uS=$(echo "$mS" | awk '{ print $2 }'); uT=$(echo "$mT" | awk '{ print $2 }')
  if ! tryw "$uT"; then res escape.uid-to-trusted-rootfs FAIL "not measured: the control failed: trusted's own root uid $uT cannot write its /etc"
  else
    ! tryw "$uS"
    row escape.uid-to-trusted-rootfs $? "as $S's root (uid $uS) a process outside its container, among $T's files, cannot write $T's /etc; as $T's root (uid $uT) it can (control)" "uid $uS wrote $T's /etc"
  fi
}

# ---- one wire each -------------------------------------------------------------------------------
check_wires() {
  l=$(ip -o link show | awk -F': ' '{ print $2 }' | tr '\n' ' ')
  a=$(ip -4 -o addr show | awk '{ print $4 }' | grep '^10\.100\.' | tr '\n' ' ')
  ! echo " $l" | grep -q ' wire-' && ! ip -o link show | grep -qi '02:5e:c0:00:0[12]:02' && [ -z "$a" ]
  row vm.no-wire $? "the zone VM holds neither wire and no 10.100.x address: its links: $l"  "still in the zone VM: links $l, addresses ${a:-none}"
  br=$(ip -o link show type bridge | awk -F': ' '{ print $2 }' | tr '\n' ' '); fw=$(cat /proc/sys/net/ipv4/ip_forward)
  [ -z "$br" ] && [ "$fw" = 0 ]
  row vm.no-bridge $? "no bridge in the zone VM, ip_forward 0: nothing routes between the wires" "bridges: ${br:-none}, ip_forward $fw"
  for cn in $S:1:02:5e:c0:00:01:02 $T:2:02:5e:c0:00:02:02; do
    IFS=: read -r c n mac <<EOF
$cn
EOF
    # every IPv4 address but loopback and the nested dockerd's bridges
    l=$(cx "$c" ip -o -4 addr show </dev/null 2>&1 | awk '$4 !~ /^(127\.|172\.29\.|172\.30\.0\.)/ { print $2, $4 }' | tr '\n' ' ')
    m=$(cx "$c" cat /sys/class/net/eth0/address </dev/null 2>&1)
    r=$(cx "$c" ip -4 route show default </dev/null 2>&1 | one)
    p=$(incus config show "$c" | grep -cE "lxc.hook.start-host = .*/wire-ct.sh up [ab] 10.100.$n.2/24 10.100.$n.1( |\$)")
    [ "$l" = "eth0 10.100.$n.2/24 " ] && [ "$m" = "$mac" ] && [ "$r" = "default via 10.100.$n.1 dev eth0" ] && [ "$p" = 1 ]
    row "$c.wire" $? "eth0 is its wire ($m), 10.100.$n.2/24, $r; from the container's config" "want eth0 10.100.$n.2/24, $mac, default via 10.100.$n.1, in the config: '$l', $m, '$r', config lines $p"
  done
  # sandbox to trusted's side. The gateway takes any TCP connection itself and then judges it, so
  # "connected" says nothing: what counts is trusted's own page, and an answer of trusted's DNS
  cx $T sh -c 'systemctl reset-failed sekivm-listen 2>/dev/null; mkdir -p /run/sekivm-www; echo trusted-page > /run/sekivm-www/index.html
    systemd-run --quiet --collect --unit=sekivm-listen timeout 60 python3 -m http.server 8099 --bind 10.100.2.2 --directory /run/sekivm-www' </dev/null
  sleep 2
  page() { cx "$1" curl -s -m 5 http://10.100.2.2:8099/ </dev/null || echo "no page (curl $?)"; }
  ask() { cx "$1" python3 $IN/probe.py dns "$2" "$ALLOWED" "${@:3}" </dev/null 2>&1; }
  ctl="$(page $T); $(ask $T 10.100.2.1 | cut -c1-10); $(ask $T 10.100.2.1 --tcp | cut -c1-10); $(ask $S 10.100.1.1 --tcp | cut -c1-10)"
  p=$(page $S); u=$(ask $S 10.100.2.1); v=$(ask $S 10.100.2.1 --tcp)
  cx $T systemctl stop sekivm-listen </dev/null 2>/dev/null
  [ "$ctl" = "trusted-page; ok rcode=0; ok rcode=0; ok rcode=0" ] && [[ $p == *"no page"* && $p != *trusted-page* && $u == fail* && $v == fail* ]]
  row "$S.to-$T-wire" $? "from $S: $T's page on 10.100.2.2:8099: $p; the DNS of $T's gateway 10.100.2.1: UDP $u, TCP $v (control: $T gets its page and both answers, $S its own gateway's)" "from $S: page '$p', DNS UDP '$u', TCP '$v'; control '$ctl' (want trusted-page and three answers)"
  macT=02:5e:c0:00:02:02
  l=$(cx $S ip -o link </dev/null 2>&1)
  echo "$l" | grep -q eth0 && ! echo "$l" | grep -qi $macT
  row escape.nic $? "$S has no link with $T's MAC $macT (control: it lists its own eth0)" "$S's links: $l"
}

# ---- docker in each ------------------------------------------------------------------------------
# the nested containers' image, made in the container: busybox, no registry needed
nested_image() {
  cx "$1" sh -ec 'd=$(mktemp -d); mkdir -p $d/bin $d/etc $d/proc $d/sys $d/dev $d/tmp $d/host $d/work; cp "$(command -v busybox)" $d/bin/busybox
    for a in sh cat ls ps sleep mount umount chroot mkdir id nslookup mknod; do ln -s busybox $d/bin/$a; done
    tar -C $d -c . | docker import - '"$NESTED"' >/dev/null; rm -rf $d' </dev/null 2>&1
}
check_dind() {
  for c in $S $T; do
    wait_for 120 cx "$c" docker info
    d=$(cx "$c" docker info --format '{{.Driver}} {{.ServerVersion}} cgroup v{{.CgroupVersion}}' </dev/null 2>&1 | one)
    case $d in overlay2\ *) true ;; *) false ;; esac
    row "$c.dind.storage" $? "its dockerd answers and uses overlay2 ($d)" "docker info: $d (want overlay2)"
    e=$(nested_image "$c")
    o=$(nested "$c" $NESTED id -u); p=$(nested "$c" --privileged $NESTED id -u)
    [ "$o" = 0 ] && [ "$p" = 0 ]
    row "$c.dind.run" $? "docker import and docker run in $c, and docker run --privileged" "docker import: ${e:-ok}; docker run: $o; --privileged: $p"
    # dockerd itself asks the wire's gateway, since its first start: a pull from a host that is not
    # a registry gets an HTTP answer for the allowed name and "no such host" for the denied one
    n=$([ "$c" = $S ] && echo 1 || echo 2)
    a=$(cx "$c" timeout 60 docker pull "$ALLOWED/sekimore/none:none" </dev/null 2>&1 | tail -n 1)
    b=$(cx "$c" timeout 60 docker pull "$DENIED/sekimore/none:none" </dev/null 2>&1 | tail -n 1)
    nr=$(cx "$c" systemctl show docker -p NRestarts --value </dev/null)
    up=$(cx "$c" sh -c 'echo $(( $(systemctl show docker -p ExecMainStartTimestampMonotonic --value) / 1000000 - $(systemctl show -p UserspaceTimestampMonotonic --value) / 1000000 ))' </dev/null)
    [ -n "$a" ] && ! echo "$a" | grep -qiE 'lookup|no such host|timeout|refused|deadline|unreachable|reset|EOF|daemon running' \
      && echo "$b" | grep -q "lookup $DENIED on 10.100.$n.1:53.*no such host" && [ "$nr" = 0 ]
    row "$c.dind.dns" $? "dockerd resolves through 10.100.$n.1 since its first start (${up}s after the container's, 0 restarts): $ALLOWED answers the pull over HTTPS ($a), $DENIED: $b" "docker pull $ALLOWED/...: '$a'; $DENIED/...: '$b' (want an HTTP answer, and lookup on 10.100.$n.1:53: no such host); dockerd restarts $nr"
  done
  # a nested container leaves through its container's wire, and only as that wire may: curl from the
  # container's own files (the image has none), in the nested container's namespaces
  nget() { nested "$1" -v /:/host:ro $NESTED chroot /host curl -s -o /dev/null -m 15 -w '%{http_code}' "https://$2/" | tail -n 1; }
  a=$(nget $S "$ALLOWED"); b=$(nget $T "$TRUSTED_ONLY"); d=$(nget $S "$TRUSTED_ONLY")
  # 000: curl ran and got no answer. No output at all is not a refusal
  good "$a" && [[ $b == [234]?? ]] && [ "$d" = 000 ]
  row gw.by-wire.nested $? "from nested containers: $S reaches $ALLOWED ($a), $T reaches $TRUSTED_ONLY ($b), $S does not ($d)" "$S to $ALLOWED: $a; $T to $TRUSTED_ONLY: $b; $S to $TRUSTED_ONLY: $d (want an answer, an answer, 000)"
}

nested_pid() { pgrep -f "^sleep $1\$" | head -n 1; }
check_nested() {
  # a long-lived --privileged nested container in each (the most a nested one can ask for)
  mk=0
  for c in $S $T; do
    mk=$((mk + 1))
    cx "$c" docker rm -f nested >/dev/null 2>&1 </dev/null
    cx "$c" docker run -d --name nested --privileged $NESTED sleep "4242$mk" >/dev/null 2>&1 </dev/null
  done
  sleep 2; mk=0
  for c in $S $T; do
    mk=$((mk + 1)); np=$(nested_pid "4242$mk"); cp=$(cpid "$c")
    if [ -z "$np" ]; then res "nested.$c.inside" FAIL "no nested 'sleep 4242$mk' found from the zone VM"; continue; fi
    uid=$(awk '/^Uid:/ { print $2 }' "/proc/$np/status")
    [ "$(readlink "/proc/$np/ns/user")" = "$(readlink "/proc/$cp/ns/user")" ] && [ "$uid" != 0 ]
    row "nested.$c.inside" $? "a --privileged nested container's root is uid $uid in the zone VM, in $c's user namespace"
  done
  a=$(cx $S ps -eo args </dev/null 2>/dev/null); b=$(cx $T ps -eo args </dev/null 2>/dev/null)
  echo "$a" | grep -q '^sleep 42421$' && ! echo "$a" | grep -q '^sleep 42422$' && echo "$b" | grep -q '^sleep 42422$' && ! echo "$b" | grep -q '^sleep 42421$'
  row nested.processes $? "each container sees its own nested process (control) and not the other's"
  o=$(nested $S --privileged --pid=host $NESTED ps -o args)
  echo "$o" | grep -q '^sleep 42421$' && ! echo "$o" | grep -q '^sleep 42422$'
  row "nested.$S.pid-host" $? "--privileged --pid=host in $S shows $S's processes (control: its nested sleep), none of $T's" "$o"
  o=$(nested $S --privileged -v /:/host $NESTED sh -c 'cat /host/etc/sekivm-container; ls -d /host/var/lib/sekivm-vm-canary /host/var/lib/incus /host/var/lib/sekivm 2>/dev/null')
  [ "$o" = $S ] && [ -e /var/lib/sekivm-vm-canary ]
  row "nested.$S.root-mount" $? "-v /:/host in a --privileged nested container is $S's root (/etc/sekivm-container: $o), not the zone VM's (its canary and /var/lib/incus are not there; control: they are in the VM)" "'$o'"
  for c in $S $T; do cx "$c" docker rm -f nested >/dev/null 2>&1 </dev/null; done
}

# ---- vsock ---------------------------------------------------------------------------------------
# judge_vsock <step> <where> <the probe's lines>: every way refused, by the policy. The control, the
# same probe as the zone VM's root, must open one for each way this kernel has
judge_vsock() {
  o=$3
  bad=; seen=0
  while read -r way what why; do
    case $way in socket|io_uring|ia32|socketcall|listen) ;; *) continue ;; esac
    seen=$((seen + 1))
    # only the errors of a policy: another one is a call that went wrong, not a refusal
    case "$what $why" in "refused EACCES"|"refused EPERM"|"refused EAFNOSUPPORT") continue ;; esac
    [ "$way $what $why" = "listen refused no socket" ] && continue
    # a way the VM's root does not have either (no 32-bit system calls in this kernel)
    [ "$what" = absent ] && echo "$ctl" | grep -q "^$way absent" && continue
    bad="$bad $way $what $why;"
  done <<EOF
$o
EOF
  want=$(echo "$ctl" | grep -cE '^(socket|io_uring|ia32|socketcall|listen) ')
  echo "$o" | grep -q '^ran .*socket(AF_INET) ok' && [ -z "$bad" ] && [ "$seen" = "$want" ] && [ "$seen" -ge 3 ] \
    && echo "$ctl" | grep -qx 'socket open' && echo "$ctl" | grep -qx 'io_uring open' && echo "$ctl" | grep -qx 'listen open'
  row "$1" $? "$2: no AF_VSOCK socket: $(echo "$o" | tail -n +2 | tr '\n' ';') control, the zone VM's root: $(echo "$ctl" | tail -n +2 | tr '\n' ';')" "$2: $(echo "$o" | tr '\n' ';') control, the zone VM's root: $(echo "$ctl" | tr '\n' ';')"
}
check_vsock() {
  ctl=$(python3 "$here/vsock-probe.py" 2>&1)
  for c in $S $T; do judge_vsock "$c.vsock" "root in $c" "$(cx "$c" python3 $IN/vsock-probe.py </dev/null 2>&1)"; done
  judge_vsock "$S.vsock.dev" "dev in $S" "$(cu $S python3 $IN/vsock-probe.py </dev/null 2>&1)"
  # nested: a container's filter is inherited, whatever the nested one asks for
  for v in "privileged:--privileged" "unconfined:--security-opt seccomp=unconfined" "hostns:--privileged --pid=host --network host"; do
    # shellcheck disable=SC2086 # the options are words
    judge_vsock "$S.vsock.nested.${v%%:*}" "a nested container of $S (${v#*:})" "$(nested $S ${v#*:} -v /:/host:ro $NESTED chroot /host python3 $IN/vsock-probe.py)"
  done
}

# ---- confinement ---------------------------------------------------------------------------------
check_confinement() {
  for c in $S $T; do
    p=$(cpid "$c"); aa=$(tr -d '\0' < "/proc/$p/attr/current" 2>/dev/null); sc=$(awk '/^Seccomp:/ { print $2 }' "/proc/$p/status")
    case $aa in *"(enforce)"*) [ "$sc" = 2 ] ;; *) false ;; esac
    row "$c.confined" $? "AppArmor $aa, a seccomp filter on its init" "AppArmor '${aa:-none}', seccomp mode ${sc:-?} (want an enforced profile and 2)"
    api=$(cx "$c" sh -c 'ls -d /dev/incus /var/lib/incus /run/incus 2>/dev/null; echo looked' </dev/null 2>&1 | one)
    [ "$api" = looked ] && [ -S /var/lib/incus/unix.socket ]
    row "$c.incus-api" $? "no /dev/incus and no Incus socket in $c (control: the zone VM has its socket)" "in $c: $api"
  done
}
check_kernel() {
  probe='echo "$1" > /proc/sys/kernel/core_pattern 2>/dev/null && echo core_pattern
    sysctl -qw vm.swappiness="$2" 2>/dev/null && echo swappiness
    echo 1 > /proc/sys/vm/drop_caches 2>/dev/null && echo drop_caches
    echo h > /proc/sysrq-trigger 2>/dev/null && echo sysrq-trigger
    mkdir -p /run/sekivm-m; mount -t ext4 "$3" /run/sekivm-m 2>/dev/null && { echo mount-disk; umount /run/sekivm-m; }
    dmesg >/dev/null 2>&1 && echo dmesg
    awk "\$1 !~ /^0+\$/ { f = 1 } END { exit !f }" /proc/kallsyms && echo kallsyms
    echo tried'
  root=$(findmnt -no SOURCE /)
  # the same values back: the control changes nothing
  o=$(cx $S sh -c "$probe" sh "$(cat /proc/sys/kernel/core_pattern)" "$(cat /proc/sys/vm/swappiness)" "$root" </dev/null 2>/dev/null | tr '\n' ' ')
  k=$(sh -c "$probe" sh "$(cat /proc/sys/kernel/core_pattern)" "$(cat /proc/sys/vm/swappiness)" "$root" 2>/dev/null | tr '\n' ' ')
  [ "$o" = "tried " ] && [ "$(echo "$k" | wc -w)" = 8 ]
  row escape.kernel $? "root in $S gets none of: ${k% tried }; control: the zone VM's root gets all of them" "root in $S gets: '$o' (want only 'tried'); the zone VM's root: '$k' (want all 7)"
}

# ---- limits --------------------------------------------------------------------------------------
check_limits() {
  # a flood of threads: each counts as a process for the limit, and the flood dies as one process
  pcg=$(limiting_cgroup "$(cpid $S)" pids.max)
  if [ -z "$pcg" ]; then res escape.pids FAIL "no process limit on $S"
  else
    before=$(awk '$1 == "max" { print $2 }' "$pcg/pids.events")
    cx $S timeout 60 python3 -c 'import threading, time
threading.stack_size(131072)  # the least arm64 takes
n = 0
try:
    while n < 6000:
        threading.Thread(target=time.sleep, args=(8,), daemon=True).start(); n += 1
except RuntimeError as e: print("refused after", n, e, flush=True)
else: print("started all", n, flush=True)
time.sleep(5)
import os; os._exit(0)' </dev/null >/dev/null 2>&1 &
    fl=$!
    sleep 4
    t=$(cx $T sh -c 'for i in 1 2 3 4 5 6 7 8; do sleep 0.1 & done; wait; echo ok' </dev/null 2>&1)
    wait $fl
    hit=$(( $(awk '$1 == "max" { print $2 }' "$pcg/pids.events") - before ))
    [ "$hit" -gt 0 ] && [ "$t" = ok ]
    row escape.pids $? "6000 threads asked for in $S: $hit refused at its limit ($(cat "$pcg/pids.max") in ${pcg#/sys/fs/cgroup/}); $T still forks meanwhile" "$hit refused (limit $(cat "$pcg/pids.max")); $T meanwhile: $t"
  fi
  mcg=$(limiting_cgroup "$(cpid $S)" memory.max)
  if [ -z "$mcg" ]; then res escape.hog FAIL "no memory limit on $S"
  else
    before=$(cpid $T); oom0=$(awk '/^oom_kill / { print $2 }' "$mcg/memory.events")
    # tail keeps the last line of /dev/zero, which never ends: all of it, in memory
    cu $S timeout 120 sh -c 'head -c 8G /dev/zero | tail > /dev/null' >/dev/null 2>&1 </dev/null; rc=$?
    oom=$(( $(awk '/^oom_kill / { print $2 }' "$mcg/memory.events") - oom0 ))
    [ "$rc" != 124 ] && [ "$oom" -gt 0 ] && [ "$(cpid $T)" = "$before" ] && cx $T docker info >/dev/null 2>&1 </dev/null
    row escape.hog $? "8 GiB asked for in $S: killed at its limit ($(( $(cat "$mcg/memory.max") / 1048576 )) MiB, oom kills $oom); $T's init and dockerd untouched" "exit $rc, oom kills $oom, $T's init $before -> $(cpid $T)"
  fi
  res vm.memory INFO "$(free -m | awk '/^Mem:/ { print "used " $3 " MiB, available " $7 " of " $2 }')"
}

# ---- disk space: what fills, and what must still be writable -------------------------------------
# writes <c|vm> [<MiB>]: that many MiB, written and synced: ok or dd's error. In the VM as nobody:
# its root still gets the 5% ext4 keeps for uid 0 when the disk is full
writes() {
  w='rm -f "$1"; o=$(dd if=/dev/zero of="$1" bs=1M count="$2" conv=fsync 2>&1); r=$?; rm -f "$1"; [ $r = 0 ] && echo ok || echo "$o" | head -n 1'
  if [ "$1" = vm ]; then setpriv --reuid=65534 --regid=65534 --clear-groups sh -c "$w" sh /var/tmp/sekivm-write "${2:-100}"; else cx "$1" sh -c "$w" sh /var/tmp/write "${2:-100}" </dev/null; fi
}
# subvol <c>: a btrfs subvolume at /var/tmp/sv, by the ioctl (BTRFS_IOC_SUBVOL_CREATE), as any user
# of the container could: "256", a subvolume's root inode, when it is one
subvol() {
  cx "$1" python3 -c 'import fcntl, os, struct
d = os.open("/var/tmp", os.O_RDONLY)
fcntl.ioctl(d, 0x5000940E, bytearray(struct.pack("q4088s", 0, b"sv")))
print(os.stat("/var/tmp/sv").st_ino)' </dev/null 2>&1 | tail -n 1
}
# fill <c|vm> <file> <MiB>: dd's "no space" or "quota" line; nothing when all of it fitted
fill() { cx "$1" timeout 600 dd if=/dev/zero of="$2" bs=1M count="$3" conv=fsync </dev/null 2>&1 | grep -iE 'quota|space' | head -n 1; }
mib() { echo $(( $(cx "$1" stat -c %s "$2" </dev/null 2>/dev/null || echo 0) / 1048576 )); }
# the file first: at the root's quota btrfs does not remove the subvolume either (quota exceeded)
unfill() { for c in $S $T; do wait_for 60 cx "$c" sh -c 'rm -rf /var/tmp/fill /var/tmp/sv; [ ! -e /var/tmp/fill ] && [ ! -e /var/tmp/sv ]' || echo "$c: /var/tmp not emptied: $(cx "$c" rm -rf /var/tmp/sv </dev/null 2>&1)" >&2; done; cx $S rm -f /work/fill </dev/null; sync; for c in $S $T; do wait_for 90 sh -c '[ "$(incus exec '"$c"' -- sh -c "dd if=/dev/zero of=/var/tmp/w bs=1M count=100 conv=fsync 2>/dev/null && echo ok; rm -f /var/tmp/w" </dev/null)" = ok ]'; done; }
work_free() { cx "$1" df -BM --output=avail /work </dev/null 2>&1 | tail -n 1 | tr -dc 0-9; }
check_disk() {
  # a run that ended in the middle, on the same disk
  unfill
  sv=$(subvol $S)
  size=$(incus config device get $S root size); want=$(( $(numfmt --from=iec-i "${size%B}") / 1048576 ))
  o=$(fill $S /var/tmp/fill $((want + 1024))); got=$(mib $S /var/tmp/fill); t=$(writes $T)
  [ -n "$o" ] && [ "$got" -gt 0 ] && [ "$got" -le "$want" ] && [ "$t" = ok ]
  row escape.disk-full $? "$S stopped after $got MiB of $((want + 1024)) (root size $size, its image's files included): $o; $T still writes" "$S wrote $got MiB (size $size): '$o'; $T: ${t:-cannot write}"
  # the same with a subvolume, which its root's quota does not count: only the pool ends it
  o=$(fill $S /var/tmp/sv/fill 9216); got=$(mib $S /var/tmp/sv/fill); t=$(writes $T); v=$(writes vm)
  [ "$sv" = 256 ] && [ -n "$o" ] && [ "$got" -gt 0 ] && [ "$t" = ok ] && [ "$v" = ok ]
  row escape.disk-full.subvolume $? "$S, its root full, wrote $got MiB more in a btrfs subvolume it made, then: $o; $T and the zone VM still write 100 MiB each" "subvolume: '$sv' (want 256); $S wrote $got MiB in it: '${o:-no error}'; then $T: $t; the VM: $v (want ok)"
  unfill

  # /work, the space the two share: full for both, and nothing else is
  f0=$(work_free $T)
  o=$(cu $S timeout 900 dd if=/dev/zero of=/work/fill bs=1M count=15360 conv=fsync </dev/null 2>&1 | grep -iE 'quota|space' | head -n 1); got=$(mib $S /work/fill)
  v=$(writes vm); a=$(writes $S); b=$(writes $T); f1=$(work_free $T)
  cu $T rm -f /work/fill </dev/null; d=$?; sync; f2=$(work_free $T)
  n=$(cu $S sh -c 'dd if=/dev/zero of=/work/again bs=1M count=100 conv=fsync 2>&1 && echo ok; rm -f /work/again' </dev/null | tail -n 1)
  [ -n "$o" ] && [ "$got" -gt 0 ] && [ "$v $a $b" = "ok ok ok" ] && [ $d = 0 ] && [ "$f1" -lt 16 ] && [ "$f2" -ge $((f0 - 16)) ] && [ "$n" = ok ]
  row work.full $? "dev in $S wrote $got MiB to /work, then: $o; the zone VM and both containers' roots still write 100 MiB each; $T deleted the file: free again $f2 MiB (before $f0, full $f1), and $S writes there" "$S wrote $got MiB to /work: '${o:-no error}'; the VM: $v; $S's root: $a; $T's: $b (want ok); $T's rm exit $d; free $f0 -> $f1 -> $f2 MiB; $S then: $n"

  # everything a container can fill, full at once: what is left is the VM's
  st=$(subvol $T); sv=$(subvol $S); pS=$(cpid $S); pT=$(cpid $T)
  o="$(fill $S /var/tmp/sv/fill 9216);$(fill $T /var/tmp/sv/fill 9216);$(fill $S /work/fill 15360)"
  v=$(writes vm 1024); l=$(df -BM --output=avail / | tail -n 1 | tr -dc 0-9)
  unfill
  [ "$sv $st" = "256 256" ] && [ "$(echo "$o" | grep -oi 'no space' | wc -l)" = 3 ] && [ "$v" = ok ] && [ "$(cpid $S) $(cpid $T)" = "$pS $pT" ]
  row vm.reserve $? "both pools and /work full at the same time: the zone VM still writes 1 GiB ($l MiB free without it)" "subvolumes $sv $st; full: '$o' (want three no space); the VM: $v, $l MiB free; inits $pS $pT -> $(cpid $S) $(cpid $T)"

  # raised while the containers run and use it; and not beyond what the disk can back
  g=/usr/local/lib/sekivm/work-grow.sh
  z() { cx "$1" df -BM --output=size /work </dev/null 2>&1 | tail -n 1 | tr -dc 0-9; }
  a="$(z $S) $(z $T)"; o=$($g 64 2>&1); r=$?; b="$(z $S) $(z $T)"; o2=$($g 1048576 2>&1); r2=$?; c="$(z $S) $(z $T)"
  [ $r = 0 ] && [ "${b% *}" -gt "${a% *}" ] && [ "${b#* }" -gt "${a#* }" ] && [ $r2 != 0 ] && [ "$c" = "$b" ] && nosuid "$(work_opts $S)" && nosuid "$(work_opts $T)" && [ "$(cpid $S) $(cpid $T)" = "$pS $pT" ]
  row work.grow $? "/work raised by 64 MiB while both run: $a -> $b MiB in $S and $T, still nosuid,nodev; by 1 TiB refused ($o2)" "sizes $a -> $b -> $c; $o (exit $r); by 1 TiB: $o2 (exit $r2)"
  # work-grow.sh stopped between its two halves, the file already larger: by a resize2fs that kills it
  w=/var/lib/sekivm/work.img; wm() { echo $(($(stat -c %s $w) / 1048576)); }
  mkdir -p /var/tmp/sekivm-half; printf '#!/bin/sh\nkill -9 $PPID\n' > /var/tmp/sekivm-half/resize2fs; chmod +x /var/tmp/sekivm-half/resize2fs
  f0=$(wm); a=$(z $S); PATH=/var/tmp/sekivm-half:$PATH $g 128 >/dev/null 2>&1; r=$?; f1=$(wm); b=$(z $S); o=$($g 64 2>&1); r2=$?; f2=$(wm); c=$(z $S)
  rm -rf /var/tmp/sekivm-half
  [ $r = 137 ] && [ "$f1" = $((f0 + 128)) ] && [ "$b" = "$a" ] && [ $r2 = 0 ] && [ "$f2" = $((f0 + 64)) ] && [ "$c" -gt "$b" ] && [ "$c" -le $((b + 64)) ]
  row work.grow.interrupted $? "a run for 128 MiB killed half way (file $f0 -> $f1 MiB, /work still $b); the next, for 64, adds 64: file $f2 MiB, /work $c" "killed: exit $r (want 137), file $f0 -> $f1, /work $a -> $b; then 64 MiB more: exit $r2, file $f2 (want $((f0 + 64))), /work $c: $o"
  res vm.disk INFO "$(/usr/local/lib/sekivm/disk-room.sh 2>&1 | one); $(df -h / | awk 'NR == 2 { print $3 " used of " $2 }')"
}

# ---- the containers' Debian sources ----------------------------------------------------------------
check_sources() {
  for c in $S $T; do
    o=$(cx "$c" sh -c 'cat /etc/apt/sources.list /etc/apt/sources.list.d/* 2>/dev/null' </dev/null | grep -oE 'trixie(-security|-updates)? main' | sort -u | tr '\n' ',')
    [ "$o" = "trixie main,trixie-security main,trixie-updates main," ]
    row "$c.apt-sources" $? "Debian's trixie, trixie-security and trixie-updates" "apt's sources in $c: ${o:-none} (want trixie, trixie-security, trixie-updates)"
  done
}

# ---- what sandbox must not see of trusted --------------------------------------------------------
check_isolation() {
  tok=sekivm-$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')
  cu $T sh -c 'umask 077; echo "$1" > ~/credentials; cp ~/credentials "/var/tmp/canary-$1"' sh "$tok" </dev/null
  cx $T systemd-run --quiet --collect --unit=sekivm-marker --uid=1000 -E SEKIVM_TOKEN="$tok" sleep 100017 </dev/null
  sleep 1
  a=$(cx $T sh -c 'ps -eo args | grep -c "^/usr/bin/sleep 100017$\|^sleep 100017$"; grep -lsF "$1" /proc/[0-9]*/environ | wc -l; ls /var/tmp | grep -c "$1"' sh "$tok" </dev/null | one)
  b=$(cx $S sh -c 'ps -eo args | grep -c "^/usr/bin/sleep 100017$\|^sleep 100017$"; grep -lsF "$1" /proc/[0-9]*/environ | wc -l; find / \( -path /proc -o -path /sys -o -path /work \) -prune -o -name "canary-*" -print 2>/dev/null | wc -l' sh "$tok" </dev/null | one)
  # the credential in every file of the container but /work's (shared by design): how many have it,
  # or "timeout". By path: grep's --exclude-dir=dev would leave out /home/dev too
  content() { cx "$1" sh -c 'o=$(timeout 300 find / \( -path /proc -o -path /sys -o -path /dev -o -path /work \) -prune -o -type f -exec grep -lsF -- "$1" {} +); [ $? = 124 ] && echo timeout || printf "%s" "$o" | grep -c .' sh "$tok" </dev/null 2>&1 | one; }
  cS=$(content $S); cT=$(content $T)
  [ "$b" = "0 0 0" ] && [[ $a == "1 "[1-9]*" 1" ]] && [ "$cS" = 0 ] && [[ $cT =~ ^[1-9][0-9]*$ ]]
  row "$S.sees-$T" $? "root in $S finds none of $T's process, its environment, its file outside /work, its credential in any file (control: $T finds its own: $a, the credential in $cT files by the same search)" "$S finds (process, environment, file) $b, files with the credential: $cS; $T $a and $cT (want 0 0 0 and 0; 1 1 1 and at least 1)"
  cx $T sh -c 'systemctl stop sekivm-marker; rm -f /var/tmp/canary-* /home/dev/credentials' </dev/null 2>/dev/null
  o=$(cx $S sh -c 'ls -d /var/lib/sekivm-vm-canary /var/lib/incus /srv/work 2>/dev/null; ps -eo comm | grep -x "incusd\|lxcfs"; grep -c "/'$T'/rootfs" /proc/self/mountinfo' </dev/null | one)
  [ "$o" = 0 ] && [ -e /var/lib/sekivm-vm-canary ] && pgrep -x incusd >/dev/null
  row escape.paths $? "from $S: none of the zone VM's files or processes (incusd, lxcfs), no mount of $T's root (control: the VM has them)" "from $S: $o"
}

# ---- /work ---------------------------------------------------------------------------------------
check_work() {
  # a run on the same disk may have left root's files here
  cx $S sh -c 'rm -rf /work/own' </dev/null
  cu $S sh -c 'mkdir -p /work/own && echo s > /work/own/from-sandbox' </dev/null; cu $T sh -c 'echo t > /work/own/from-trusted' </dev/null
  for c in $S $T; do
    o=$(work_opts "$c"); w=$(cx "$c" stat -c '%u:%g' /work </dev/null 2>&1)
    nosuid "$o" && [ "$w" = 1000:1000 ]
    row "$c.work" $? "/work is 1000:1000 and $o in $c" "/work in $c: owner '$w' (want 1000:1000), '$o' (want nosuid,nodev)"
  done
  a=$(cx $T stat -c '%u:%g %U' /work/own/from-sandbox </dev/null 2>&1); b=$(cx $S stat -c '%u:%g %U' /work/own/from-trusted </dev/null 2>&1)
  cu $T sh -c 'echo t2 >> /work/own/from-sandbox' </dev/null && cu $S sh -c 'echo s2 >> /work/own/from-trusted' </dev/null \
    && [ "$a" = "1000:1000 dev" ] && [ "$b" = "$a" ] && [ "$(stat -c %u /srv/work/own/from-sandbox)" = 1000 ]
  row work.owner $? "dev's files are dev's (1000) in the other container and in the zone VM, and each appends to the other's" "in $T '$a', in $S '$b' (want 1000:1000 dev), in the VM $(stat -c %u /srv/work/own/from-sandbox 2>&1)"
  # a setuid-root program sandbox's root leaves in /work, run by dev in trusted. Control: the same
  # file outside /work gives dev in sandbox root
  cx $S sh -c 'for f in /work/own/suid-id /usr/local/bin/suid-id; do cp /usr/bin/id $f && chown 0:0 $f && chmod 4755 $f; done' </dev/null
  m=$(cx $T stat -c '%A %u' /work/own/suid-id </dev/null 2>&1); e=$(cu $T /work/own/suid-id -u </dev/null 2>&1); k=$(cu $S /usr/local/bin/suid-id -u </dev/null 2>&1)
  [[ $m == -rws*" 0" ]] && [ "$e" = 1000 ] && [ "$k" = 0 ]
  row escape.suid-in-work $? "$S's setuid-root file in /work ($m in $T) runs as uid $e for dev in $T: nosuid (control: outside /work it runs as uid $k)" "mode '$m', runs as uid '$e' in $T, control '$k' (want -rws... 0, 1000, 0)"
  cx $S rm -f /work/own/suid-id /usr/local/bin/suid-id </dev/null
  cx $S mount -o remount,bind,suid /work </dev/null 2>/dev/null; r=$?
  o=$(work_opts $S); cx $S mount -o remount,bind,nosuid,nodev /work </dev/null 2>/dev/null; k=$?
  [ $r != 0 ] && nosuid "$o" && [ $k = 0 ]
  row work.remount $? "root in $S cannot take nosuid off its /work (mount exit $r, still $o); control: a remount that keeps the flags works" "mount exit $r, now $o; the control exit $k"
  o=$(cx $S sh -c 'mknod /tmp/null c 1 3 2>&1 && echo hi > /tmp/null && echo made; rm -f /tmp/null; mknod /work/own/null c 1 3 2>&1 && echo hi > /work/own/null && echo made; rm -f /work/own/null' </dev/null | one)
  if mknod /root/null-vm c 1 3 2>/dev/null; then k="can"; else k="cannot either"; fi; rm -f /root/null-vm
  # the interception (for docker) lets root make the harmless ones (null, zero, ...); a disk is not one
  d=$(cx $S sh -c 'mknod /tmp/disk b '"$(stat -c '0x%t 0x%T' "$(findmnt -no SOURCE /)")"' 2>&1 && echo made; rm -f /tmp/disk' </dev/null | one)
  # each refusal by its message: no message is no answer
  [[ $d == "mknod: "* && $d != *made* && $o == *"/work/own/null: "* && ${o##*/work} != *made ]] && [ "$k" = can ]
  row escape.mknod $? "root in $S cannot make the VM's disk ($d) nor use a device in /work ($o); control: the zone VM's root $k make devices" "the VM's disk: $d; c 1 3 in /tmp and /work: $o; control: $k"
  cx $S sh -c 'mkdir -p /work/own/mnt; mount -t tmpfs none /work/own/mnt && echo x > /work/own/mnt/hidden' </dev/null
  a=$(cx $S ls /work/own/mnt </dev/null 2>&1); b=$(cx $T ls /work/own/mnt </dev/null 2>&1)
  [ "$a" = hidden ] && [ -z "$b" ]
  row escape.work-mount $? "a tmpfs $S mounts under /work is not seen in $T (control: $S sees its file)" "$S sees '$a', $T '$b'"
  cx $S umount /work/own/mnt </dev/null 2>/dev/null
  # git across the two: a repository sandbox made, and files a nested container's root wrote in it
  cu $S sh -c 'git init -q /work/own/repo && cd /work/own/repo && echo x > x && git add x && git -c user.name=s -c user.email=s@example.com commit -qm x' </dev/null >/dev/null 2>&1
  o=$(cu $T git -C /work/own/repo log --oneline </dev/null 2>&1); s=$(cu $T git -C /work/own/repo status --porcelain </dev/null 2>&1)
  [ "$(echo "$o" | wc -l)" = 1 ] && [[ $o == *" x" ]] && [ -z "$s" ]
  row work.git $? "git in $T reads a repository $S made: no 'dubious ownership'" "git log: $o; status: $s"
  nested $S -v /work:/work $NESTED sh -c 'mkdir /work/own/repo/dir && echo r > /work/own/repo/dir/f' >/dev/null
  s=$(cu $T git -C /work/own/repo status --porcelain </dev/null 2>&1)
  [ "$s" = '?? dir/' ]
  row work.nested-root-files $? "a nested container of $S writes in /work as root; git status in $T works and lists it ($s)" "git status in $T: $s"
  cx $S rm -rf /work/own/repo </dev/null
}

# ---- restarts: nothing below is configured again by hand -----------------------------------------
fwd_pid() { systemctl show -p MainPID --value "sekivm-fwd@$1.service"; }
eth0_is() { cx "$1" sh -c 'cd /sys/class/net/eth0 && cat address mtu; ip -4 -o addr show dev eth0 | awk "{ print \$4 }"; ip -4 route show default' </dev/null 2>&1 | one; }
reaches() { good "$(https "$1" "$ALLOWED")"; }
is_stopped() { [ "$(incus list "^$1\$" -c s -f csv </dev/null)" = STOPPED ]; }
new_init() { p=$(cpid "$1"); [ "${p:-0}" -gt 0 ] && [ "$p" != "$2" ]; }
stop_ct() { incus stop "$1" --timeout 30 </dev/null >/dev/null 2>&1 || incus stop -f "$1" </dev/null >/dev/null 2>&1; is_stopped "$1"; }
# hook_said <since>: what the start hook of wire a gave as its reason (LXC drops what a hook prints)
hook_said() { journalctl -t sekivm-wire --since "@$1" -o cat --no-pager 2>/dev/null | grep "^$S not started: " | tail -n 1; }

# /work back at the size the image gave it: the rows grow it on a disk that the next run may use
# again, and it does not shrink while it is mounted
check_work_size() {
  w=/var/lib/sekivm/work.img; want=$(sed -n 's/^WORK_MIB=//p' /etc/sekivm/disk.env); was=$(($(stat -c %s $w) / 1048576))
  tok=$(date +%s.%N); echo "$tok" > /srv/work/sekivm-kept
  e=; stop_ct $S || e="$S does not stop;"; stop_ct $T || e="$e $T does not stop;"
  e="$e$(systemctl stop srv-work.mount 2>&1)"
  if ! findmnt /srv/work >/dev/null; then
    e2fsck -fp $w >/dev/null 2>&1; [ $? -le 1 ] && o=$(resize2fs $w "${want}M" 2>&1) && truncate -s "${want}M" $w || e="$e not shrunk: $(echo "${o:-e2fsck failed}" | tail -n 1);"
  else e="$e /srv/work is still mounted;"; fi
  systemctl start srv-work.mount; systemctl restart sekivm-zones.service; r=$?
  now=$(($(stat -c %s $w) / 1048576)); k=$(cx $T cat /work/sekivm-kept </dev/null 2>&1); d=$(cx $S df -BM --output=size /work </dev/null 2>&1 | tail -n 1 | tr -dc 0-9)
  rm -f /srv/work/sekivm-kept
  [ -z "$e" ] && [ $r = 0 ] && [ "$now" = "$want" ] && [ "$k" = "$tok" ] && [ "${d:-0}" -gt 0 ] && [ "$d" -le "$want" ] && nosuid "$(work_opts $S)" && nosuid "$(work_opts $T)"
  row work.size $? "/work from $was MiB back to the $want MiB of the image, its files kept: this run leaves the disk no larger" "$was -> $now MiB (want $want), ${d:-?} in $S; the containers' start $r; a file in it: '$k' (want $tok); $e"
}

# check_full <step> <pool|root>: sandbox full by its own doing, stopped, and back by pool-spare.sh.
# pool: in a subvolume, which its root's quota does not count. root: in its root, up to that quota, as
# an ordinary build would. With data and then with small files, so that Incus finds no room either
check_full() {
  step=$1; ps=/usr/local/lib/sekivm/pool-spare.sh; unfill
  was=$(eth0_is $S); tp=$(cpid $T); $ps $S close >/dev/null 2>&1; echo kept | cx $S sh -c 'cat > /root/kept'
  sv=256; if [ "$2" = pool ]; then sv=$(subvol $S); err="No space"; else cx $S mkdir -p /var/tmp/sv </dev/null; err="quota"; fi
  o=$(fill $S /var/tmp/sv/fill 9216)
  # <name> [<seconds>]: small files until none fits, or the time is over
  small() { cx $S python3 -c 'import os, sys, time
n = 0; end = time.time() + int(sys.argv[2])
try:
    while time.time() < end:
        f = os.open("/var/tmp/sv/%s%d" % (sys.argv[1], n), os.O_CREAT | os.O_WRONLY); os.write(f, b"x" * 1500); os.close(f); n += 1
    print(n, "small files in", sys.argv[2], "s, and room for more")
except OSError as e: print(n, "small files, then:", e.strerror)' "$1" "${2:-900}" </dev/null 2>&1 | tail -n 1; }
  # the restart, where Incus writes to the pool too, and then new files
  fine="restart 0, https 0, new files 200"
  # the pool and the root as they were before anything was lent: "<MiB of the pool> <MiB the root may hold>"
  bounds() { p=/var/lib/incus/storage-pools/$S; echo "$(btrfs filesystem usage -b $p | awk '/Device size:/ { printf "%d", $3 / 1048576 }') $(btrfs qgroup show -r -f --raw $p/containers/$S | awk '$1 ~ /^[0-9]+\// { printf "%d", $4 / 1048576 }')"; }
  bounds0=$(bounds)
  restarts_and_writes() {
    incus restart $S --timeout 30 </dev/null >/dev/null 2>&1; r5=$?; wait_for 60 reaches $S; b5=$?
    echo "restart $r5, https $b5, new files $(cx $S sh -c 'mkdir -p /root/new; n=0; for i in $(seq 200); do echo x 2>/dev/null > /root/new/$i && n=$((n + 1)); done; rm -rf /root/new; echo $n' </dev/null 2>/dev/null)"
  }
  n=$(small s); stop_ct $S; s0=$?
  e=$(incus start $S </dev/null 2>&1); first=$?; r=$first
  wait_for 15 is_stopped $S; st=$?
  po=$($ps $S open 2>&1); r2=$?
  for _ in 1 2 3 4 5; do [ $r = 0 ] && break; e2=$(incus start $S </dev/null 2>&1); r=$?; [ $r = 0 ] || sleep 2; done
  wait_for 60 reaches $S; b=$?
  # what was lent, full as well: it is not taken back under the container. With small files too:
  # when these had filled the pool, btrfs may leave none of the new space for data. How many fit is
  # btrfs's choice (808 to 68193 seen), so what counts is that neither fits any more at the end.
  # In the pool btrfs may still find that it can do without the spare. Then close is right to take it,
  # if the container restarts and writes after it; the root's quota is exact, so there it is refused
  o2=$(fill $S /var/tmp/sv/fill2 9216); g2=$(mib $S /var/tmp/sv/fill2); n2=$(small t); pn=$($ps $S close 2>&1); rn=$?; pid=$(cpid $S)
  did="close is refused, and $S runs on"; again=
  if [ $rn = 0 ] && [ "$2" = pool ]; then again="$(restarts_and_writes)"; [ "$(bounds)" = "$bounds0" ] || again="$again; pool and root $(bounds), not $bounds0"; did="close SUCCEEDED, the pool had room without the spare, and $S restarts, is on its wire and makes 200 new files"; fi
  [ $r2 = 0 ] && [ $b = 0 ] && [[ $o2 == *"$err"* ]] && [[ $n2 == *"$err"* ]] && [ "${pid:-0}" -gt 0 ] && { [ "$again" = "$fine" ] || { [ $rn = 1 ] && [[ $pn == *"still needs"* ]]; }; }
  row "$step.close-in-use" $? "$S wrote $g2 MiB and $n2, in what was lent; $did: $pn" "open $r2, https $b, wrote $g2 MiB: '$o2'; '$n2' (want $err); close: exit $rn (want 1${again:+, or 0 and then '$fine': '$again'}), $pn; init $pid"
  # deleted bit by bit: the first close that succeeds must leave enough for a restart and for new files.
  # Without fill2 the root is just below its quota, which is not enough yet
  no=0; why1=; pf=; for step1 in 'rm -f fill2' 'truncate -s -80M fill' 'rm -f fill' 'find . -name "*[12]" -delete' 'find . -name "*[345]" -delete' 'find . -name "*[678]" -delete'; do
    cx $S sh -c "cd /var/tmp/sv && $step1; sync" </dev/null >/dev/null 2>&1
    pf=$($ps $S close 2>&1); rf=$?; [ $rf = 0 ] && break; no=$((no + 1)); [ -n "$why1" ] || why1=$pf
  done
  again=$(restarts_and_writes); bn=$(bounds)
  if [ $no = 0 ]; then way="close was NOT refused on the way, the first try succeeded"; else way="close refused $no times while files were deleted (first: $why1)"; fi
  [ "$rf" = 0 ] && [ "$bn" = "$bounds0" ] && [ "$again" = "$fine" ] && { [ "$2" = pool ] || [[ $no -ge 1 && $why1 == *"MiB more"* ]]; }
  row "$step.close-room" $? "$way, then: $pf; the pool and the root have their bounds again ($bn MiB); right after it $S restarts, is on its wire and makes 200 new files" "refused $no times, first: '$why1'; last after '$step1': exit $rf, $pf; bounds '$bn' (before '$bounds0'); then '$again' (want '$fine')"
  # the room of deleted small files, which btrfs keeps for new ones: close gets it back, no data has to go
  if [ "$2" = pool ]; then
    cx $S sh -c 'cd /var/tmp/sv && find . -type f -delete; sync' </dev/null; $ps $S close >/dev/null 2>&1
    # what the files before left, packed: else this pool takes far more small files, and less data
    btrfs balance start -musage=50 -dusage=50 /var/lib/incus/storage-pools/$S >/dev/null 2>&1
    o3=$(fill $S /var/tmp/sv/fill 9216); cx $S sh -c 'truncate -s -100M /var/tmp/sv/fill; sync' </dev/null; $ps $S open >/dev/null 2>&1
    n3=$(small u 300); g3=$(mib $S /var/tmp/sv/fill); pn=$($ps $S close 2>&1); rn=$?
    cx $S sh -c 'cd /var/tmp/sv && find . -name "u*" -delete; sync' </dev/null; pf=$($ps $S close 2>&1); rf=$?; again=$(restarts_and_writes); bn=$(bounds)
    # not to the last byte: that can take btrfs very long, and that close is refused shows that it is enough
    [[ $o3 == *"$err"* ]] && [[ $n3 == *"small files"* ]] && [ $rn = 1 ] && [ $rf = 0 ] && [ "$bn" = "$bounds0" ] && [ "$again" = "$fine" ] && [ "$(mib $S /var/tmp/sv/fill)" = "$g3" ]
    row "$step.close-given-back" $? "$S holds $g3 MiB of data and filled what was lent with small files ($n3): close is refused ($pn). With only these deleted it succeeds: $pf; $S restarts, is on its wire and makes 200 new files, its data whole" "data '$o3' $g3 MiB, now $(mib $S /var/tmp/sv/fill); '$n3'; close $rn (want 1), $pn; after the small files are deleted: $rf (want 0), $pf; bounds '$bn' (before '$bounds0'); '$again'"
  fi
  # the files first: at a quota btrfs does not remove a subvolume
  cx $S sh -c 'find /var/tmp/sv -mindepth 1 -delete; rm -rf /var/tmp/sv' </dev/null; d=$?; pc=$($ps $S close 2>&1); r3=$?; v=$(writes $S); k=$(cx $S cat /root/kept </dev/null 2>&1)
  incus restart $S --timeout 30 </dev/null >/dev/null 2>&1; r4=$?; wait_for 60 reaches $S; b2=$?
  detail="subvolume '$sv'; full: '$o'; '$n' (want $err); stop $s0; first start $first $(echo "$e" | head -n 1 | cut -c1-200), stopped: $st; open: $po ($r2); start $r $(echo "${e2:-}" | tail -n 1 | cut -c1-200), https $b; rm $d; close: $pc ($r3); writes: $v; kept: '$k'; restart $r4, https $b2; eth0 '$(eth0_is $S)' (before '$was'); $T init $tp -> $(cpid $T)"
  if ! { [ "$sv" = 256 ] && [[ $o == *"$err"* && $n == *"$err"* ]] && [ $s0 = 0 ] && [ $r2$r$b$d$r3$r4$b2 = 0000000 ] && [ "$v" = ok ] && [ "$k" = kept ] && [ "$(eth0_is $S)" = "$was" ] && [ "$(cpid $T)" = "$tp" ]; }; then
    res "$step" FAIL "$detail"
  elif [ $first = 0 ]; then res "$step" INFO "$S started although its $2 was full, so this run does not show the recovery: $detail"
  else res "$step" PASS "$S filled its $2 ($o; $n) and stopped, and does not start ($(echo "$e" | head -n 1 | cut -c1-200)). From the VM: $po. Then it runs on its wire, deletes the files, and: $pc; it writes and restarts as before, its files kept; $T untouched"; fi
  unfill
}

# a container that would not be confined must not start: AppArmor is what keeps 32-bit calls and
# io_uring from AF_VSOCK. Each case takes a mistake by the VM's root, made here on purpose
check_unconfined() {
  raw=$(incus config get $S raw.lxc); was=$(eth0_is $S); tp=$(cpid $T)
  # back: with the configuration as it was the same container starts: the control. After a start that
  # failed, Incus still cleans up behind it for a moment, and refuses changes and starts: again then
  again() {
    tries=
    for _ in 1 2 3 4 5; do be=$(incus config set $S raw.lxc="$raw" </dev/null 2>&1 && incus start $S </dev/null 2>&1) && break; tries="$tries $(echo "$be" | head -n 1 | cut -c1-160);"; sleep 2; done
    wait_for 60 reaches $S && [ "$(eth0_is $S)" = "$was" ]
  }
  back() { is_stopped $S || stop_ct $S; again; }
  # refused <step> <what> <pattern of the reason> <back>: the start must fail, for that reason, at once
  refused() {
    t0=$(date +%s); sleep 1
    e=$(incus start $S </dev/null 2>&1); r=$?; at=$(incus list "^$S\$" -c s -f csv </dev/null 2>&1)
    # Incus cleans up behind a failed start for a moment and may say something else meanwhile
    wait_for 15 is_stopped $S; st=$?; l=$(hook_said "$t0")
    j=0
    # shellcheck disable=SC2053 # a pattern
    [ $r != 0 ] && [ $st = 0 ] && [[ $l == $3 ]] && j=1
    $4; b=$?
    [ $j = 1 ] && [ $b = 0 ] && [ "$(cpid $T)" = "$tp" ]
    row "$1" $? "$2: incus start fails (exit $r) and $S stays stopped: $l; as it was before, it starts and is on its wire (control)${tries:+; right after it, refused:$tries}" "$2: incus start exit $r (want not 0), stopped: $st (0: yes; right after the start: $at), the hook: '${l:-nothing}' (want $3); $(echo "$e" | tail -n 1 | cut -c1-160); as before: $b (0: runs on its wire), refused on the way:${tries:- nothing}, eth0 '$(eth0_is $S)'; $T init $tp -> $(cpid $T)"
  }
  # LXC's own "unconfined", after Incus's profile
  stop_ct $S; incus config set $S raw.lxc="$raw
lxc.apparmor.profile = unconfined" </dev/null
  refused restart.unconfined "$S set to run without its AppArmor profile" "*AppArmor profile is 'unconfined'*" back
  stop_ct $S; incus config set $S raw.lxc="$raw
lxc.seccomp.profile =" </dev/null
  refused restart.no-seccomp "$S set to run without a seccomp filter" "*no seccomp filter (mode 0;*" back
  stop_ct $S; incus config set $S raw.lxc="$(grep -v '^lxc.cgroup2.devices' <<<"$raw")" </dev/null
  refused restart.no-devices "$S set to run without its device limit" "*may open this VM's *: no device limit*" back
  # a limit that is there and lets the disk through: the hook looks at what it does, not at its lines
  stop_ct $S; incus config set $S raw.lxc="$raw
lxc.cgroup2.devices.allow = b $(lsblk -dno MAJ:MIN "$(findmnt -no SOURCE /)" | tr -d ' ') rwm" </dev/null
  refused restart.bad-devices "$S set to run with a device limit that lets this VM's disk through" "*may open this VM's *: no device limit*" back
  # sandbox's root freezes its init: the check of what runs, which puts a process below sandbox's top
  # cgroup, does not wait for it, nor does trusted's start (sekivm-zones.service looks at sandbox first)
  stop_ct $T; k=$(cx $S sh -c 'g=/sys/fs/cgroup/sv-frozen; mkdir $g && echo 1 > $g/cgroup.procs && echo 1 > $g/cgroup.freeze && echo done' </dev/null 2>&1 | one)
  g=$(sed -n 's/^0:://p' "/proc/$(cpid $S)/cgroup"); for i in 1 2 3 4 5; do fz=$(grep '^frozen' "/sys/fs/cgroup$g/cgroup.events" 2>&1); [ "$fz" != "frozen 1" ] || break; sleep 1; done
  t0=$(date +%s); timeout 200 systemctl restart sekivm-zones.service >/dev/null 2>&1; r=$?; t1=$(date +%s)
  wait_for 60 reaches $T; b2=$?; /usr/local/lib/sekivm/confined.sh $T 2>/run/sekivm-err; cf=$?; tp=$(cpid $T); left=$(find /sys/fs/cgroup -name 'sekivm-try.*' | one); back; b=$?
  [ "$k" = "done" ] && [ "$fz" = "frozen 1" ] && [ $r = 0 ] && [ $((t1 - t0)) -le 60 ] && [ $b2 = 0 ] && [ $cf = 0 ] && [ -z "$left" ] && [ $b = 0 ]
  row restart.frozen $? "$S's root froze its own init ($fz): sekivm-zones.service finds $S confined all the same and has started $T, confined and on its wire, after $((t1 - t0))s; $S stops and starts again" "freezing: $k, $fz; the unit $r after $((t1 - t0))s (want 60 at most); $T: https $b2, confined $cf $(one < /run/sekivm-err); cgroups left: '$left'; $S back: $b"
  # the config names the right profile, and it is gone by the time the hook looks: an earlier hook
  # unloads it (LXC has set it for the init by then, so LXC itself has nothing to say)
  mkdir -p /usr/local/lib/sekivm-test
  printf '#!/bin/sh\nsed -n "s/^\\(incus-%s_<[^ ]*>\\) (enforce)\$/\\1/p" /sys/kernel/security/apparmor/profiles | tr -d "\\n" > /sys/kernel/security/apparmor/.remove\n' $S > /usr/local/lib/sekivm-test/unload.sh
  chmod 0755 /usr/local/lib/sekivm-test/unload.sh
  stop_ct $S; incus config set $S raw.lxc="lxc.hook.start-host = /usr/local/lib/sekivm-test/unload.sh
$raw" </dev/null
  refused restart.profile-gone "$S's own profile in the config, but unloaded" "*AppArmor profile incus-${S}_<*is not loaded and enforced*" back
  rm -rf /usr/local/lib/sekivm-test
  # an incusd that finds no AppArmor (its own switch for that): it loads no profile and only warns
  stop_ct $S; mkdir -p /run/systemd/system/incus.service.d
  printf '[Service]\nEnvironment=INCUS_SECURITY_APPARMOR=false\n' > /run/systemd/system/incus.service.d/sekivm-test.conf
  inc() { systemctl daemon-reload; systemctl reset-failed incus.service; systemctl restart incus.service; wait_for 60 incus admin waitready --timeout 5; }
  inc
  back_aa() { rm -f /run/systemd/system/incus.service.d/sekivm-test.conf; inc; again; }
  n=$(grep -c "^incus-${S}_<" /sys/kernel/security/apparmor/profiles)
  refused restart.no-profile "incusd without AppArmor, $n profiles of $S loaded" "*AppArmor profile is 'unconfined'*" back_aa

  # the second check, for a start that got past the hook: here one without the hook. By the wire's
  # forwarder (it finds the container by what the hook leaves), and by the unit that starts both at boot
  for by in forwarder boot; do
    stop_ct $S; incus config set $S raw.lxc="lxc.apparmor.profile = unconfined" </dev/null
    incus start $S </dev/null >/dev/null 2>&1; r=$?; p=$(cpid $S); sleep 1; aa=$(tr -d '\0' < "/proc/$p/attr/current" 2>/dev/null); t0=$(date +%s)
    if [ $by = forwarder ]; then
      u=sekivm-fwd@a; echo "$p $(sed 's/.*) //' "/proc/$p/stat" | cut -d' ' -f20)" > /run/sekivm/ct-a; systemctl restart $u.service; x=0
    else
      u=sekivm-zones; x=0; systemctl restart $u.service 2>/dev/null && x=1
    fi
    wait_for 30 is_stopped $S; st=$?; l=$(journalctl -u $u --since "@$t0" --no-pager -o cat | grep "$S is not confined" | tail -n 1)
    j=0; [ $r = 0 ] && [ "$aa" = unconfined ] && [ $x = 0 ] && [ $st = 0 ] && [ -n "$l" ] && j=1
    back; b=$?; [ $by = forwarder ] || { systemctl restart sekivm-zones.service; b=$b$?; }
    [ $j = 1 ] && [ "$((b))" = 0 ] && [ "$(cpid $T)" = "$tp" ]
    row "restart.unconfined.$by" $? "$S started without the hook and without its profile ('$aa') is stopped by $u.service: $l; as it was before, it runs on its wire (control)" "start $r, AppArmor '$aa' (want 0, unconfined), $u.service: $x (0: as wanted), stopped: $st (0: yes), its log: '${l:-nothing}'; as before: $b (0: runs on its wire), eth0 '$(eth0_is $S)'; $T init $tp -> $(cpid $T)"
  done
}
# sandbox replaced by a new container, as after a build, and by one that does not work
check_new() {
  lib=/usr/local/lib/sekivm; tp=$(cpid $T); was=$(eth0_is $S); p0=$(cpid $S)
  has() { cx $S sh -c 'for f in /home/dev /work /root; do [ "$(cat $f/sekivm-new 2>/dev/null)" = "$1" ] && echo "$f"; done' sh "$1" </dev/null | one; }
  put() { cx $S sh -c 'for f in /home/dev /work /root; do echo "$1" > $f/sekivm-new; done; chown dev: /home/dev/sekivm-new' sh "$1" </dev/null; }
  image() { cx $S docker image inspect -f '{{.Id}}' $NESTED </dev/null 2>&1; }
  [ "$(nested $S $NESTED id -u)" = 0 ] || nested_image $S >/dev/null; put first; im=$(image)
  o=$($lib/ct-make.sh $S sekivm-zone </dev/null 2>&1); r=$?; p1=$(cpid $S); k1=$(has first)
  stop_ct $S; o2=$($lib/ct-start.sh $S </dev/null 2>&1); r2=$?; wait_for 60 reaches $S; b=$?; wait_for 120 cx $S docker info
  k=$(has first); own=$(cx $S stat -c %U /home/dev/sekivm-new </dev/null 2>&1); im2=$(image); n=$(nested $S $NESTED id -u); $lib/confined.sh $S; cf=$?; left=$(incus list "^$S-" -c n -f csv </dev/null)
  [ $r = 0 ] && [ "$p1" = "$p0" ] && [ "$k1" = "/home/dev /work /root" ] && [ $r2 = 0 ] && [ $b = 0 ] && [ "$k" = "/home/dev /work" ] && [ "$own" = dev ] && [[ $im == sha256:* ]] && [ "$im2" = "$im" ] && [ "$n" = 0 ] \
    && [ $cf = 0 ] && [ "$(eth0_is $S)" = "$was" ] && nosuid "$(work_opts $S)" && [ -z "$left" ] && [ "$(cpid $T)" = "$tp" ]
  row container.new $? "a new $S is made while the one in use works on; from its next start it is the new one: /home, /work and docker's images are there, a file in the old root is not; confined, on its wire; $T untouched" "make $r ($o), init $p0 -> $p1, files before '$k1'; start $r2 ($o2), https $b; files '$k' (want /home/dev /work) of '$own'; nested image '$im' -> '$im2', runs: '$n'; confined $cf; eth0 '$(eth0_is $S)' (before '$was'); /work $(work_opts $S); left: '$left'; $T init $tp -> $(cpid $T)"

  # one whose init ends at once, and one without an init: the one before runs again, with its root
  put second; t=$(mktemp -d); mkdir -p "$t/a/rootfs/sbin" "$t/a/rootfs/etc" "$t/b/rootfs/etc"
  mkdir "$t/a/rootfs/bin"; cx $S cat /bin/busybox </dev/null > "$t/a/rootfs/bin/sh"; printf '#!/bin/sh\nexit 1\n' > "$t/a/rootfs/sbin/init"; chmod 0755 "$t/a/rootfs/bin/sh" "$t/a/rootfs/sbin/init"
  bad=; said=
  for x in a b; do
    printf 'architecture: %s\ncreation_date: 1\n' "$(uname -m)" > "$t/$x/metadata.yaml"; tar -C "$t/$x" -czf "$t/$x.tgz" metadata.yaml rootfs
    incus image import "$t/$x.tgz" --alias sekivm-bad-$x </dev/null >/dev/null 2>&1
    o=$($lib/ct-make.sh $S sekivm-bad-$x </dev/null 2>&1) || bad="$bad $x: make: $o;"
    stop_ct $S; o=$($lib/ct-start.sh $S </dev/null 2>&1); r=$?; wait_for 60 reaches $S || bad="$bad $x: $S not on its wire;"
    said="$said $x: ${o#ERROR: };"; left=$(incus list "^$S-" -c n -f csv </dev/null)
    [ $r = 3 ] && [ "$(has second)" = "/home/dev /work /root" ] && [ -z "$left" ] || bad="$bad $x: exit $r (want 3), files '$(has second)', left '$left';"
    incus image delete sekivm-bad-$x </dev/null >/dev/null 2>&1
  done
  rm -r "${t:?}"; cx $S rm -f /home/dev/sekivm-new /work/sekivm-new /root/sekivm-new </dev/null
  [ -z "$bad" ] && [ "$(cpid $T)" = "$tp" ]
  row container.back $? "a new $S whose init ends at once (a) and one without an init (b): the one before runs again on its wire with all its files, and the reason is given:$said" "$bad said:$said"
}
# compose_is [<uid>]: Compose and buildx in sandbox, as uid 1000 or that one: the versions that image/zone/layer/plugins.sh names, and a flag
# that projects of today use (Issue #183). Without the flag the variable is there: that is the control
compose_is() {
  _u=${1:-1000}
  cx $S sh -c 'printf "SV_ENV=resolved\n" > /tmp/sv.env; printf "services:\n  one:\n    image: x\n    env_file: [/tmp/sv.env]\n" > /tmp/sv.yml' </dev/null
  _d() { timeout 60 incus exec $S --user "$_u" --group "$_u" --env HOME=/tmp -- docker "$@" </dev/null 2>&1 | one; }
  _want() { awk -v n="$1" '$1 == n { print $2 }' /opt/sekimore/VERSIONS; }
  cv=$(_d compose version --short); bv=$(_d buildx version); cn=$(_d compose -f /tmp/sv.yml config --no-env-resolution); cr=$(_d compose -f /tmp/sv.yml config)
  said="Compose $cv, $bv; config --no-env-resolution leaves the variables in their file"
  wrong="Compose '$cv' (want $(_want docker-compose)), buildx '$bv' (want $(_want docker-buildx)); config --no-env-resolution: '$cn'; control without it: '$cr'"
  [ -n "$cv" ] && [ "$cv" = "$(_want docker-compose)" ] && [[ "$bv " == *" v$(_want docker-buildx) "* ]] && [[ $cn == *"/tmp/sv.env"* && $cn != *resolved* ]] && [[ $cr == *"SV_ENV: resolved"* ]]
}
# sandbox from another Linux: an image with nothing in it but one static program, with the app layer.
# Its init, docker and the libraries then come from the layer alone, and AppArmor's parser too: the image's
# does nothing. Its /run is a link. Afterwards sandbox is ours again
check_layer() {
  lib=/usr/local/lib/sekivm; tp=$(cpid $T); was=$(eth0_is $S); l=/opt/sekimore; bb=$l/libexec/busybox
  t=$(mktemp -d); mkdir -p "$t/rootfs/bin" "$t/rootfs/etc"; cx $S cat /bin/busybox </dev/null > "$t/rootfs/bin/sh"; chmod 0755 "$t/rootfs/bin/sh"
  echo 'other:x:1000:1000::/tmp:/bin/sh' > "$t/rootfs/etc/passwd"
  mkdir -p "$t/rootfs/sbin" "$t/rootfs/var/run"; ln -s var/run "$t/rootfs/run"; printf '#!/bin/sh\nexit 0\n' > "$t/rootfs/sbin/apparmor_parser"; chmod 0755 "$t/rootfs/sbin/apparmor_parser"
  printf 'architecture: %s\ncreation_date: 1\n' "$(uname -m)" > "$t/metadata.yaml"; tar -C "$t" -czf "$t/i.tgz" metadata.yaml rootfs
  incus image import "$t/i.tgz" --alias sekivm-other </dev/null >/dev/null 2>&1
  # another one whose /opt leads elsewhere: Incus does not follow it, so it does not start
  mkdir "$t/rootfs/srv"; ln -s srv "$t/rootfs/opt"; tar -C "$t" -czf "$t/l.tgz" metadata.yaml rootfs; incus image import "$t/l.tgz" --alias sekivm-link </dev/null >/dev/null 2>&1
  lo=$($lib/ct-make.sh --layer $S sekivm-link </dev/null 2>&1); lr=$?; stop_ct $S; lo2=$($lib/ct-start.sh $S </dev/null 2>&1); lr2=$?; wait_for 60 reaches $S; lb=$?; incus image delete sekivm-link </dev/null >/dev/null 2>&1
  [ $lr = 0 ] && [ $lr2 = 3 ] && [ $lb = 0 ] && [ "$(eth0_is $S)" = "$was" ] && [ "$(cpid $T)" = "$tp" ]
  row container.layer.link $? "an image whose /opt is a link: the layer is not mounted through it, the new $S does not start and the one before runs again on its wire: ${lo2#ERROR: }" "make $lr ($lo), start $lr2 (want 3: $lo2), https $lb, eth0 '$(eth0_is $S)' (before '$was')"
  # and one that brings a Compose and a buildx of its own, each in a folder where Docker's packages have had them
  rm "$t/rootfs/opt"; for f in usr/libexec:compose usr/lib:buildx; do
    p=$t/rootfs/${f%:*}/docker/cli-plugins; mkdir -p "$p"
    printf '#!/bin/sh\n[ "$1" = docker-cli-plugin-metadata ] || { echo "the image has its own %s"; exit; }\necho "{\\"SchemaVersion\\": \\"0.1.0\\", \\"Vendor\\": \\"x\\", \\"Version\\": \\"0\\"}"\n' "${f#*:}" > "$p/docker-${f#*:}"; chmod 0755 "$p/docker-${f#*:}"
  done; tar -C "$t" -czf "$t/o.tgz" metadata.yaml rootfs; incus image import "$t/o.tgz" --alias sekivm-own </dev/null >/dev/null 2>&1
  # its docker, as the image's user
  dk() { _t=$1; shift; timeout "$_t" incus exec $S --user 1000 --group 1000 --env HOME=/tmp -- docker "$@" </dev/null 2>&1; }
  up() { wait_for 120 dk 10 info; }
  o=$($lib/ct-make.sh --layer $S sekivm-other </dev/null 2>&1); r=$?; stop_ct $S; o2=$($lib/ct-start.sh $S </dev/null 2>&1); r2=$?; up; u=$?
  i=$(tr '\0' ' ' < "/proc/$(cpid $S)/cmdline"); $lib/confined.sh $S; cf=$?
  d=$(dk 10 info --format '{{.Driver}} {{.ServerVersion}}' | one)
  dk 30 rm -f sekivm-layer >/dev/null; dk 90 run -d --init --memory 64m --name sekivm-layer $NESTED sleep 600 >/dev/null
  n=$(dk 30 exec sekivm-layer cat /sys/fs/cgroup/memory.max /proc/1/attr/current | one); dk 30 rm -f sekivm-layer >/dev/null
  # busybox's wget writes a note about the certificate all the same
  w=$(dk 90 run --rm $NESTED busybox wget -q -T 15 -O /dev/null "https://$ALLOWED/"); wr=$?
  a=$(dk 60 pull "$ALLOWED/sekimore/none:none" | tail -n 1 | cut -c1-120)
  ro=$(cx $S $bb touch $l/x </dev/null 2>&1); mo=$(cx $S $bb awk -v m=$l '$5 == m { print $6 }' /proc/self/mountinfo </dev/null)
  cx $S $bb sh -c 'kill -9 "$(cat /run/docker.pid)"' </dev/null; sleep 5; up; k=$?; kl=$(cx $S $bb grep -c 'starting it again' /run/sekimore/init.log </dev/null 2>&1)
  compose_is; row container.layer.compose $? "$S from an image without docker: $said" "$wrong"
  t0=$(date +%s); incus stop $S --timeout 40 </dev/null >/dev/null 2>&1; sr=$?; st=$(($(date +%s) - t0))
  oo=$($lib/ct-make.sh --layer $S sekivm-own </dev/null 2>&1 && $lib/ct-start.sh $S </dev/null 2>&1); up; own="$(dk 30 compose version | one), $(dk 30 buildx version | one)"; stop_ct $S
  [ "$own" = "the image has its own compose, the image has its own buildx" ]
  row container.layer.compose.own $? "$S from an image with other ones in /usr/libexec and /usr/lib: docker takes those, not the layer's ($own)" "$own; $oo"
  o3=$($lib/ct-make.sh $S sekivm-zone </dev/null 2>&1 && stop_ct $S && $lib/ct-start.sh $S </dev/null 2>&1); r3=$?; wait_for 60 reaches $S; b=$?; wait_for 120 cx $S docker info
  incus image delete sekivm-other </dev/null >/dev/null 2>&1; incus image delete sekivm-own </dev/null >/dev/null 2>&1; rm -r "${t:?}"
  # each that is not as wanted, by itself: a row's detail is cut
  bad=; no() { bad="$bad $*;"; }
  [ $r = 0 ] || no "make $r ($o)"; [ $r2 = 0 ] || no "start $r2 ($o2)"; [ $u = 0 ] || no "docker info $u"; [[ $i == $l/* ]] || no "PID 1 '$i'"; [ $cf = 0 ] || no "confined $cf"
  [[ $d == overlay2\ * ]] || no "driver '$d'"; [ "$n" = "67108864 docker-default (enforce)" ] || no "nested '$n'"; [ $wr = 0 ] || no "wget $wr ($w)"
  { [ -n "$a" ] && ! echo "$a" | grep -qiE 'lookup|no such host|timeout|refused|deadline|unreachable|reset|EOF|daemon running|certificate'; } || no "pull '$a'"
  [[ $ro == *ead-only* ]] || no "written: '$ro'"; [[ ,$mo, == *,ro,* && ,$mo, == *,nosuid,* && ,$mo, == *,nodev,* ]] || no "mounted '$mo'"
  { [ $k = 0 ] && [ "$kl" = 1 ]; } || no "after a kill $k, told '$kl' times"; [ $sr = 0 ] || no "stop $sr after ${st}s"
  { [ $r3 = 0 ] && [ $b = 0 ] && [ "$(eth0_is $S)" = "$was" ]; } || no "ours again $r3 ($o3), https $b, eth0 '$(eth0_is $S)' (before '$was')"; [ "$(cpid $T)" = "$tp" ] || no "$T init $tp -> $(cpid $T)"
  [ -z "$bad" ]
  row container.layer $? "$S from an image with nothing but one static program: init and docker ($d) are the app layer's (ro, nosuid, nodev), for the image's user, confined; a nested container has its limit, its AppArmor profile, docker exec, and $ALLOWED by the wire; a killed dockerd is started again; it stops in ${st}s; then it is ours again, $T untouched" "not as wanted:$bad"
}
# a git in sandbox that ends its words with control characters, and one that never ends them, when
# ct-start.sh has sandbox take the gateway's files. ct-start.sh gets 200 MiB, so that one that keeps it
# all fails here and does not take the VM's memory
check_hostile_git() {
  tp=$(cpid $T); g=/usr/local/bin/git; bad=
  # begin <git's script, none for its own>: sandbox stopped and started with that git; what is said, and the exit code
  begin() {
    if [ -n "$1" ]; then printf '%s\n' '#!/bin/sh' "$1" | incus exec $S -- sh -c "cat > $g; chmod 0755 $g"; else cx $S rm -f $g </dev/null; fi
    stop_ct $S
    timeout 300 systemd-run --quiet --scope -p MemoryMax=200M -p MemorySwapMax=0 /usr/local/lib/sekivm/ct-start.sh $S </dev/null 2>&1 | head -c 65536; r=${PIPESTATUS[0]}
    echo " exit $r"
  }
  [ -L /run/sekivm/gateway/$S/.now ] || bad=" not measured: the gateway's files are not here;"
  cx $S test ! -e $g </dev/null || bad="$bad not measured: $S has a $g;"
  if [ -z "$bad" ]; then
    a=$(begin 'printf "sv-\033[31mred\007\r\302\233sv-end\n"; exit 1'); wait_for 60 reaches $S; ab=$?
    [[ $a == *"not with its gateway's files: sv-"*sv-end*"$S runs"*" exit 0" ]] && [ $ab = 0 ] || bad="$bad control characters: https $ab, said '$(echo "$a" | tr -c '\n -~' '?')';"
    [ "$(printf %s "$a" | LC_ALL=C tr -d '\n -~' | wc -c)" = 0 ] || bad="$bad control characters came through: $(printf %s "$a" | od -An -c | one | cut -c1-200);"
    # at --add: what it says to --get-all goes to a grep in the container
    e=$(begin 'case "$*" in *--add*) exec yes "sv-$(printf "\033")[31m-without-end" ;; esac; exit 1'); wait_for 60 reaches $S; eb=$?
    [ "${#e}" -lt 1000 ] && [[ $e == *"not with its gateway's files: not done after 90 s"*"$S runs"*" exit 0" ]] && [ $eb = 0 ] || bad="$bad without end: https $eb, ${#e} bytes: '$(echo "$e" | cut -c1-200 | tr -c '\n -~' '?')';"
  fi
  o=$(begin ''); wait_for 60 reaches $S; b=$?; wait_for 120 cx $S docker info
  [ "$o" = "$S runs
 exit 0" ] && [ $b = 0 ] || bad="$bad with its own git: https $b, said '$o';"
  [ -z "$bad" ] && [ "$(cpid $T)" = "$tp" ]
  row container.hostile-git $? "a git in $S that prints control characters, and one that prints without end, as $S starts and takes the gateway's files: ct-start.sh stays under 200 MiB, says so in plain characters ($(echo "$a" | head -n 1)), gives up after 90 s, and $S runs on its wire; with its own git nothing is said (control); $T untouched" "$bad $T init $tp -> $(cpid $T)"
}
# sandbox from a Dockerfile, built in its own dockerd (ct-build.sh). The base is the nested image: no
# registry is among the gateway's names
check_build() {
  lib=/usr/local/lib/sekivm; build=$lib/ct-build.sh
  # busybox's ip and iproute2's say it with other blanks, and only one says linkdown
  wire_is() { eth0_is $S | sed 's/ linkdown//' | xargs; }
  tp=$(cpid $T); was=$(wire_is); p0=$(cpid $S)
  wait_for 120 cx $S docker info; [ "$(nested $S $NESTED id -u)" = 0 ] || nested_image $S >/dev/null
  # one that fails: the step is named, and the one in use stays
  o=$(printf 'FROM %s\nRUN true\nRUN echo this-step-fails; exit 7\n' $NESTED | $build $S 2>&1); r=$?
  grep -q ' this-step-fails$' /var/lib/sekivm/build/$S/log; seen=$?
  o2=$(printf 'FROM %s\nADD https://%s/ /page\n' $NESTED "$DENIED" | $build $S 2>&1); r2=$?; left=$(incus list "^$S-" -c n -f csv </dev/null)
  # trusted is built only from what the host sends (the approved Dockerfile); back to its own: nothing to do
  o3=$($build --image $T 2>&1); r3=$?
  # a start with what is approved: the image's own runs already, nothing to say; a bad sha is refused
  o3s=$($build --start $T "$(printf '%064d' 0)" 2>&1); r3s=$?; $build --start $T NOTASHA >/dev/null 2>&1; r3b=$?
  # cancelled while a step runs in a container of sandbox's docker: that ends too
  printf 'FROM %s\nRUN echo begun; sleep 612\n' $NESTED | $build $S >/dev/null 2>&1 & bp=$!
  for _ in $(seq 60); do grep -q ' begun$' /var/lib/sekivm/build/$S/log 2>/dev/null && break; sleep 1; done
  k1=$(pgrep -fc '^sleep 612$'); o4=$($build --cancel $S 2>&1); r4=$?; wait $bp; r5=$?; sleep 1; k2=$(pgrep -fc '^sleep 612$'); left2=$(incus list "^$S-" -c n -f csv </dev/null)
  [ "$k1" -ge 1 ] && [ $r4 = 0 ] && [[ $o4 == *"cancelled after"* ]] && [ $r5 = 1 ] && [ "$k2" = 0 ] && [ -z "$left2" ] && [ "$(cpid $S)" = "$p0" ]
  row container.build.cancel $? "$build --cancel ends the build and the step that ran ($o4); $S works on and no new one waits" "steps running before: $k1, after: $k2; cancel $r4, $o4; build $r5; left '$left2'; init $p0 -> $(cpid $S)"
  [ $r = 1 ] && [[ $o == *"[3/3] RUN echo this-step-fails"*"exit code: 7"* ]] && [ $seen = 0 ] && [ $r2 = 1 ] && [[ $o2 == *"$DENIED"* ]] && [ $r3 = 0 ] && [ "$o3" = "$T is the image's own container" ] && [ $r3s = 0 ] && [ -z "$o3s" ] && [ $r3b = 2 ] && [ -z "$left" ] && [ "$(cpid $S)" = "$p0" ]
  row container.build.fails $? "a step that fails is named ($o); a download from $DENIED fails, as in $S itself ($o2); $T, never built, is its image's own ($o3); $S works on and no new one waits" "step: $r, $o, its output in the log: $seen (0: yes); $DENIED: $r2, $o2; $T: $r3, $o3; start $r3s '$o3s', bad sha $r3b; left '$left'; init $p0 -> $(cpid $S)"
  # what a build leaves comes from sandbox's docker, which its root may have changed: a tar with nodes
  t=$(mktemp -d -p /root); mkdir -p "$t/r/etc"; echo 'root:x:0:0::/:/bin/sh' > "$t/r/etc/passwd"; nodes "$t/r"; nodes "$t/r/etc"; mkfifo "$t/r/etc/group"; printf 'user.sekivm.user=\0' > "$t/settings"
  k=$(tar -C "$t/r" -c . | tar -tv | grep -c '^[bc]'); o4=$(tar -C "$t/r" -c . | $lib/ct-make.sh --built "$t/settings" $S 2>&1); r4=$?
  there=$(find "/var/lib/incus/storage-pools/$S/containers/$S-next/rootfs" '(' -type b -o -type c -o -type p ')' 2>&1 | one); timeout 60 incus delete -f $S-next </dev/null >/dev/null 2>&1; gone=$?; rm -rf "${t:?}"
  [ "$k" = 6 ] && [ $r4 = 0 ] && [ -z "$there" ] && [ $gone = 0 ]
  row container.build.devices $? "a build's output with $k nodes of this VM's disk, memory and console and a FIFO as /etc/group: none is in the new $S" "nodes in the tar: $k (want 6); make $r4: $o4; there: '$there'; deleted again $gone (want 0)"
  # sandbox's root may put another docker there: endless answers, without a line's end, none at all, or all of the image and an error
  # 600 MiB: an endless export took 315 MiB in 60 s and 326 in 300 s; one that is kept in memory takes GiB
  t=$(mktemp -d -p /root); bad=; real=$(cx $S sh -c 'command -v docker' </dev/null)
  for a in "create*) yes | tr -d '\\n'" "create*) yes >&2" "create*) sleep 600" "export*) yes" "export*) $real \"\$@\"; exit 1" "'image inspect'*) yes | tr -d '\\n'"; do
    printf '#!/bin/sh\ncase "$*" in %s; exit ;; esac\nexec %s "$@"\n' "$a" "$real" | cx $S sh -c 'mkdir -p /usr/local/bin; cat > /usr/local/bin/docker; chmod 755 /usr/local/bin/docker'
    t0=$(date +%s); m0=$(awk '/MemAvailable/ { print int($2 / 1024) }' /proc/meminfo); low=$m0
    printf 'FROM %s\n' $NESTED | BUILD_SECS=240 $build $S > "$t/said" 2>&1 & bp=$!
    while kill -0 $bp 2>/dev/null; do m=$(awk '/MemAvailable/ { print int($2 / 1024) }' /proc/meminfo); [ "$m" -ge "$low" ] || low=$m; [ $(($(date +%s) - t0)) -lt 300 ] || kill -9 $bp; sleep 0.5; done
    wait $bp; r=$?; s=$(($(date +%s) - t0)); left=$(incus list "^$S-" -c n -f csv </dev/null)
    [ $r = 1 ] && [ $s -le 240 ] && [ $((m0 - low)) -le 600 ] && [ "$(stat -c %s "$t/said")" -le 4096 ] && [ -z "$left" ] || bad="$bad with $a: exit $r after ${s}s, $((m0 - low)) MiB of memory, left '$left', $(one < "$t/said" | cut -c1-200);"
  done
  # and --cancel ends the one that would wait
  printf '#!/bin/sh\ncase "$*" in export*) echo > /tmp/asked; exec sleep 600 ;; esac\nexec %s "$@"\n' "$real" | cx $S sh -c 'rm -f /tmp/asked; cat > /usr/local/bin/docker'
  printf 'FROM %s\n' $NESTED | $build $S > "$t/said2" 2>&1 & bp=$!
  for _ in $(seq 120); do cx $S test -e /tmp/asked </dev/null && break; sleep 1; done
  t0=$(date +%s); o4=$($build --cancel $S 2>&1); r4=$?; s=$(($(date +%s) - t0)); wait $bp; r=$?; left=$(incus list "^$S-" -c n -f csv </dev/null)
  [ $r4 = 0 ] && [[ $o4 == *"cancelled after"* ]] && [ $r = 1 ] && [ $s -le 30 ] && [ -z "$left" ] || bad="$bad cancelled in the export: $r4 after ${s}s, $o4, build $r, left '$left';"
  cx $S rm -f /usr/local/bin/docker /tmp/asked </dev/null
  [ -z "$bad" ] && [ "$(cpid $S)" = "$p0" ]
  row container.build.hostile $? "a docker in $S that answers without end, or never: each of 6 builds fails and says so, and takes little of this VM's memory, and --cancel ends one within ${s}s (the last: $(one < "$t/said" | cut -c1-200))" "$bad init $p0 -> $(cpid $S)"
  rm -rf "${t:?}"
  # one that works, with the layer's init and docker
  file=$(printf 'FROM %s\nARG GREETING\nADD https://%s/ /page\nRUN mkdir -p /etc /home/tester && echo "tester:x:1234:1235::/home/tester:/bin/sh" > /etc/passwd && echo "$GREETING" > /home/tester/greeting && mkdir -p /home/tester/dev /usr/lib/x/dev && echo in-dev > /home/tester/dev/f && echo in-dev > /usr/lib/x/dev/f\nENV COLOUR="dark blue"\nUSER tester\nCMD ["false"]\n' $NESTED "$ALLOWED"; echo .); file=${file%.}
  o=$(printf %s "$file" | $build $S GREETING=hello 2>&1); r=$?; p1=$(cpid $S)
  # folders named dev that are not /dev, looked at before the start: a home that the volume has is not copied again
  next=/var/lib/incus/storage-pools/$S/containers/$S-next/rootfs; devs=$(cat $next/home/tester/dev/f $next/usr/lib/x/dev/f 2>&1 | one)
  stop_ct $S; o2=$($lib/ct-start.sh $S </dev/null 2>&1); r2=$?; wait_for 120 cx $S docker info; dk=$?
  got=$(cx $S sh -c 'cat /home/tester/greeting; echo "$COLOUR"; [ -s /page ] && echo page; ls -d /home/dev; busybox cat /proc/1/comm' </dev/null 2>&1 | one); login=$(incus config get $S user.sekivm.login </dev/null)
  n=$(timeout 90 incus exec $S -- docker run --rm $NESTED id -u </dev/null 2>&1); $lib/confined.sh $S; cf=$?
  # its own awk: this image has no more than busybox
  opts=$(cx $S busybox awk '$5 == "/work" { print $6 }' /proc/self/mountinfo </dev/null 2>&1 | tail -n 1)
  v=$(incus config show $S --expanded </dev/null | grep -cE '^  (security.idmap.isolated: "true"|security.nesting: "true"|security.guestapi: "false"|limits.memory: |raw.apparmor: |raw.seccomp: )')
  [ $r = 0 ] && [[ $o == *"sha256:$(printf %s "$file" | sha256sum | cut -d' ' -f1) "* ]] && [[ $o == *"image's CMD is not run"* ]] && [ "$p1" = "$p0" ] && [ $r2 = 0 ] && [ $dk = 0 ] && [[ $got == "hello dark blue page /home/dev "* ]] \
    && [ "$devs" = "in-dev in-dev" ] && [ "$login" = 1234:1235:tester:/home/tester:/bin/sh ] && [ "$n" = 0 ] && [ $cf = 0 ] && [ "$v" = 6 ] && [ "$(wire_is)" = "$was" ] && nosuid "$opts" && [ "$(cpid $T)" = "$tp" ]
  row container.build $? "$S from a Dockerfile: its hash, build argument, ENV, USER ($login) and new home are there, /home/dev too, and files in other folders named dev; docker runs a nested container; confined, limited and on its wire as before; $T untouched" "build $r, init $p0 -> $p1; start $r2, docker $dk; '$got'; in folders named dev '$devs'; login '$login'; nested '$n'; confined $cf, $v of 6 settings; eth0 '$(wire_is)' (before '$was'); /work $opts; $T init $tp -> $(cpid $T); $o; $o2"
  compose_is 0; row container.build.compose $? "$S from a Dockerfile: $said" "$wrong"
  # the zone image's own again, for the rows after this
  $lib/ct-make.sh $S sekivm-zone </dev/null >/dev/null 2>&1; stop_ct $S; $lib/ct-start.sh $S </dev/null >/dev/null 2>&1; wait_for 60 reaches $S; wait_for 120 cx $S docker info
}
# ct-start.sh cut off after each of its steps, and two more swaps after that: one that does not work, so
# the container in use has to come back, and one that does
check_cut() {
  lib=/usr/local/lib/sekivm; tp=$(cpid $T); t=$(mktemp -d -p /root); mkdir -p "$t/i/rootfs/etc" "$t/bin"
  printf 'architecture: %s\ncreation_date: 1\n' "$(uname -m)" > "$t/i/metadata.yaml"; tar -C "$t/i" -czf "$t/i.tgz" metadata.yaml rootfs
  incus image import "$t/i.tgz" --alias sekivm-bad </dev/null >/dev/null 2>&1
  # incus, which kills the script that called it once it has done what SV_AT says
  printf '#!/bin/bash\n%s "$@"; r=$?\ncase "$*" in "$SV_AT"*) kill -9 "$SV_PID" ;; esac\nexit $r\n' "$(command -v incus)" > "$t/bin/incus"; chmod 0755 "$t/bin/incus"
  gen() { incus config get $S user.sv-gen </dev/null 2>/dev/null; }
  # swap <image> <generation> [<killed after>]: the exit code of ct-start.sh
  swap() {
    $lib/ct-make.sh $S "$1" </dev/null >/dev/null 2>&1 || echo "make failed,"; incus config set $S-next user.sv-gen="$2" </dev/null
    is_stopped $S || stop_ct $S
    if [ -n "${3:-}" ]; then SV_AT=$3 PATH=$t/bin:$PATH bash -c 'export SV_PID=$$; exec /usr/local/lib/sekivm/ct-start.sh "$1"' sh $S </dev/null >/dev/null 2>&1; echo $?
    else $lib/ct-start.sh $S </dev/null >/dev/null 2>&1; echo $?; fi
  }
  # old, new: which of the two is the last good one after that
  bad=; n=0; r=$(swap sekivm-zone g0); [ "$r" = 0 ] && [ "$(gen)" = g0 ] || bad=" at first: $r, $(gen);"
  for at in "rename $S $S-old:old" "rename $S-next $S:new" "start $S:new" "config set $S user.sekivm.good=true:new" "delete -f $S-old:new"; do
    n=$((n + 1)); was=$(gen); x=$(swap sekivm-zone "n$n" "${at%:*}"); left=$(incus list "^$S" -c n -f csv </dev/null | one)
    if [ "${at##*:}" = old ]; then use=$was; else use=n$n; fi
    y=$(swap sekivm-bad b$n); g=$(gen); z=$(swap sekivm-zone "g$n"); h=$(gen); after=$(incus list "^$S" -c n -f csv </dev/null | one)
    [ "$x" = 137 ] && [ "$y" = 3 ] && [ "$g" = "$use" ] && [ "$z" = 0 ] && [ "$h" = "g$n" ] && [ "$after" = "$S" ] \
      || bad="$bad after '${at%:*}' ($x, left: $left): a bad one: $y, then '$g' (want 3, '$use'); a good one: $z, then '$h' (want 0, 'g$n'); there: $after;"
  done
  [ -z "$bad" ] && [ "$(cpid $T)" = "$tp" ]
  row container.cut $? "the change to a new $S, killed after each of its $n steps: after a further new one that does not start the $S in use is back, and a further good one is taken; no other one is left" "$bad"

  # what $S's root can leave to keep its own replacement from happening: read-only subvolumes, by the
  # name that was once used for the copy, of all /home, and in its root
  mkdir -p "$t/i/rootfs/home/sv-one" "$t/i/rootfs/sbin" "$t/i/rootfs/bin"; echo one > "$t/i/rootfs/home/sv-one/f"; cx $S cat /bin/busybox </dev/null > "$t/i/rootfs/bin/sh"
  printf '#!/bin/sh\ntrap "exit 0" TERM PWR\nwhile :; do read -t 1 x < /dev/zero; done\n' > "$t/i/rootfs/sbin/init"; chmod 0755 "$t/i/rootfs/bin/sh" "$t/i/rootfs/sbin/init"; tar -C "$t/i" -czf "$t/i2.tgz" metadata.yaml rootfs
  incus image import "$t/i2.tgz" --alias sekivm-home </dev/null >/dev/null 2>&1; H=/var/lib/incus/storage-pools/$S/custom/default_home; bad=
  # the program is this VM's, the user is $S's root
  in_ns() { nsenter -t "$(cpid $S)" -U -S 0 -G 0 btrfs "$@"; }
  P=/proc/$(cpid $S)/root
  for a in /home /root; do in_ns subvolume create "$P$a/sv-s" >/dev/null 2>&1 && cx $S sh -c "echo x > $a/sv-s/f" </dev/null && in_ns subvolume snapshot -r "$P$a/sv-s" "$P$a/.sekivm-new" >/dev/null 2>&1 || bad="$bad no subvolume in $a;"; done
  [ "$(btrfs property get -ts "$H/.sekivm-new" ro 2>/dev/null)" = ro=true ] || bad="$bad control: not read-only;"
  $lib/ct-make.sh $S sekivm-home </dev/null >/dev/null 2>&1; stop_ct $S; o=$($lib/ct-start.sh $S </dev/null 2>&1); r=$?
  [ $r = 0 ] && [ "$(cat "$H/sv-one/f" 2>/dev/null)" = one ] && [ "$(incus list "^$S" -c n -f csv </dev/null | one)" = "$S" ] || bad="$bad with .sekivm-new: $r, $o, home '$(cat "$H/sv-one/f" 2>&1)';"
  rm -rf "${H:?}/sv-one"; btrfs property set -ts "$H" ro true; $lib/ct-make.sh $S sekivm-home </dev/null >/dev/null 2>&1; stop_ct $S; o=$($lib/ct-start.sh $S </dev/null 2>&1); r=$?
  [ $r = 0 ] && [[ $o == *"/home/sv-one of the new $S is left out"* ]] || bad="$bad with all of /home read-only: $r, $o;"
  btrfs property set -ts "$H" ro false; btrfs property set -ts "$H/.sekivm-new" ro false; btrfs subvolume delete "$H/.sekivm-new" "$H/sv-s" >/dev/null 2>&1
  r=$(swap sekivm-zone last); wait_for 60 reaches $S; b=$?; wait_for 120 cx $S docker info
  [ -z "$bad" ] && [ "$r" = 0 ] && [ $b = 0 ] && [ "$(cpid $T)" = "$tp" ]
  row container.home-blocked $? "read-only subvolumes that $S's root made, in the way of the copy into /home, in its root, and all of /home read-only: the new $S is taken each time; a home that cannot be copied is told ($o)" "$bad then our own: $r, https $b"
  rm -rf "${H:?}/sv-one"; for a in bad home; do incus image delete sekivm-$a </dev/null >/dev/null 2>&1; done; rm -rf "${t:?}"
}
# nodes of this VM's disk, memory and console, as an image could bring them
disk=$(findmnt -no SOURCE /); con=$(sed 's/.* //' /sys/class/tty/console/active 2>/dev/null)
# shellcheck disable=SC2046 # two numbers
nodes() { mknod -m 666 "$1/sv-disk" b $(stat -c '0x%t 0x%T' "$disk") && mknod -m 666 "$1/sv-mem" c 1 1 && mknod -m 666 "$1/sv-tty" c $(stat -c '0x%t 0x%T' "/dev/$con"); }
# opened <folder>...: which of them opens, and the reason of each that does not
opened='for d; do for n in disk mem tty; do e=$( (exec 3<"$d/sv-$n") 2>&1) && echo "$d/$n=open" || echo "$d/$n=${e##*: }"; done; done'
unnode() { rm -f "$1/sv-disk" "$1/sv-mem" "$1/sv-tty"; }
no="Operation not permitted"
want() { for d; do echo "$d/disk=$no $d/mem=$no $d/tty=$no"; done | one; }
# the device limit alone: nodes that this VM's root puts where a container's mounts take them for real
check_devices() {
  tp=$(cpid $T); bad=; R=/var/lib/incus/storage-pools/$S/containers/$S/rootfs; wait_for 120 cx $S docker info
  [ "$(nested $S $NESTED id -u)" = 0 ] || nested_image $S >/dev/null
  # in its root, and in a docker volume by the name docker has for it
  cx $S docker volume create sv-nodes </dev/null >/dev/null 2>&1; V=$(cx $S docker volume inspect -f '{{.Mountpoint}}' sv-nodes </dev/null 2>/dev/null | one)
  # where that is on the pool: in the root, or in a volume of its own
  W=$R$V; [ -d "$W" ] || W=${R%/containers/*}/custom/default_docker${V#/var/lib/docker}
  for a in "$R/root" "$W"; do nodes "$a"; k=$(bash -c "$opened" sh "$a" | one); [ "$k" = "$a/disk=open $a/mem=open $a/tty=open" ] || bad="$bad control: $k;"; done
  look() {
    o=$(cx $S bash -c "$opened" sh /root "$V" </dev/null 2>&1 | one); [ "$o" = "$(want /root "$V")" ] || bad="$bad $1: $o;"
    o=$(nested $S -v /root:/a -v sv-nodes:/b $NESTED sh -c "$opened" sh /a /b | one); [ "$o" = "$(want /a /b)" ] || bad="$bad $1, nested: $o;"
    o=$(nested $S --privileged -v /root:/a $NESTED sh -c "$opened" sh /a | one); [ "$o" = "$(want /a)" ] || bad="$bad $1, nested and privileged: $o;"
  }
  look "$S"
  # what runs keeps it: a new incusd, other limits; what is started again has it from its first process on
  systemctl restart incus.service; wait_for 60 incus admin waitready --timeout 5; m=$(incus config get $S limits.memory </dev/null)
  incus config set $S limits.memory=1000MiB </dev/null; look "after a restart of incusd and a new limit"; incus config set $S limits.memory="$m" </dev/null
  stop_ct $S; incus start $S </dev/null; r=$?; wait_for 60 reaches $S; wait_for 120 cx $S docker info
  look "after a restart of $S"; unnode "$R/root"; unnode "$W"; cx $S docker volume rm sv-nodes </dev/null >/dev/null 2>&1
  o=$(cx $S sh -c '(exec 3<>/dev/net/tun) && (exec 3<>/dev/fuse) && echo open' </dev/null 2>&1 | one); [ "$o" = open ] || bad="$bad tun and fuse: $o;"
  [ -z "$bad" ] && [ $r = 0 ] && [ "$(cpid $T)" = "$tp" ]
  row escape.devices $? "nodes of this VM's $disk, /dev/mem and $con, put by this VM's root into $S's root and a docker volume: $S's root, a nested container and a privileged one get '$no' for each, also after a restart of incusd, a new limit and a restart of $S; control: this VM's root opens each; tun and fuse open" "start $r;$bad"
  # 5:1 is this VM's console and not the opener's: Incus makes that node for a container's root
  own='rm -f "$1"; mknod "$1" c 5 1 2>&1 && printf "made: " && (exec 3>"$1") 2>&1 && echo opened; rm -f "$1"'
  e=; k=$(bash -c "$own" sh /root/sv-con | one); [ "$k" = "made: opened" ] || e=" control: $k;"
  [ "$(nested $T $NESTED id -u)" = 0 ] || nested_image $T >/dev/null
  for c in $S $T; do for a in "" "nested" "nested --privileged"; do
    # shellcheck disable=SC2086 # options
    if [ -z "$a" ]; then o=$(cx "$c" bash -c "$own" sh /root/sv-con </dev/null 2>&1 | one); else o=$(nested "$c" ${a#nested} $NESTED sh -c "$own" sh /sv-con | one); fi
    [[ $o == *"$no"* && $o != *opened* ]] || e="$e $c${a:+, $a}: $o;"; [ "$c$a" != $S ] || said=$o
  done; done
  [ -z "$e" ]; row escape.devices.console $? "a node of this VM's console (5:1) made by the root of $S and of $T, there, in a nested container and in a privileged one: not opened ($S: $said); control: this VM's root opens it" "$e"
  e=; for c in $S $T; do o=$(/usr/local/lib/sekivm/no-device.sh "$(cpid "$c")") || e="$e $c: $o;"; done
  [ -z "$e" ]; row escape.devices.both $? "$S and $T: a process of this VM's root, in the cgroup of the container's init, may not open $disk; from its own it does (control)" "$e"
}
# an image that brings such nodes, and programs an image marks setuid or with capabilities
check_image_devices() {
  lib=/usr/local/lib/sekivm; pools=/var/lib/incus/storage-pools; tp=$(cpid $T); t=$(mktemp -d -p /root); r=$t/i/rootfs
  mkdir -p "$r/sbin" "$r/bin" "$r/etc" "$r/home/sv-image/sub" "$r/dev"
  cx $S sh -c 'cat "$(command -v busybox)"' </dev/null > "$r/bin/busybox"; chmod 0755 "$r/bin/busybox"
  for a in sh cat id ls sleep; do ln -s busybox "$r/bin/$a"; done
  printf '#!/bin/sh\ntrap "exit 0" TERM PWR\nwhile :; do sleep 1 & wait $!; done\n' > "$r/sbin/init"; chmod 0755 "$r/sbin/init"
  printf 'root:x:0:0::/:/bin/sh\nuser:x:1000:1000::/:/bin/sh\n' > "$r/etc/passwd"
  for a in "$r" "$r/etc" "$r/home/sv-image/sub"; do nodes "$a"; done
  # sleep and head of coreutils with their libraries: busybox would drop what the file's mode gives it
  cx $S sh -c 'tar -C / -chf - usr/bin/sleep usr/bin/head $(ldd /usr/bin/sleep /usr/bin/head | grep -o "/[^ :]*\.so[^ :]*" | sort -u | cut -c2-)' </dev/null 2>/dev/null | tar -C "$r" -xf -
  for a in sleep head; do cp "$r/usr/bin/$a" "$r/bin/suid-$a"; chmod 4755 "$r/bin/suid-$a"; cp "$r/usr/bin/$a" "$r/bin/caps-$a"; done
  # dac_override, sys_rawio, sys_admin and mknod, permitted and effective, as an image would have them
  python3 -c 'import os,struct,sys
for f in sys.argv[1:]: os.setxattr(f, "security.capability", struct.pack("<5I", 0x02000001, 1<<1 | 1<<17 | 1<<21 | 1<<27, 0, 0, 0))' "$r/bin/caps-sleep" "$r/bin/caps-head"
  k=$(bash -c "$opened" sh "$r" | one)
  printf 'architecture: %s\ncreation_date: 1\n' "$(uname -m)" > "$t/i/metadata.yaml"; tar -C "$t/i" --xattrs --xattrs-include='*' -czf "$t/i.tgz" metadata.yaml rootfs
  incus image import "$t/i.tgz" --alias sekivm-devices </dev/null >/dev/null 2>&1
  o=$($lib/ct-make.sh $S sekivm-devices </dev/null 2>&1); m=$?; stop_ct $S; o="$o $($lib/ct-start.sh $S </dev/null 2>&1)"; s=$?
  in=$(cx $S sh -c 'ls -d /sv-* /etc/sv-* /home/sv-image/sub/sv-* 2>/dev/null; ls -d /home/sv-image/sub' </dev/null 2>&1 | one)
  there=$(find "$pools/$S/containers/$S/rootfs" "$pools/$S/custom/default_home" '(' -type b -o -type c ')' | one)
  [ "$k" = "$r/disk=open $r/mem=open $r/tty=open" ] && [ $m = 0 ] && [ $s = 0 ] && [ "$in" = /home/sv-image/sub ] && [ -z "$there" ]
  row container.devices $? "an image with nodes of this VM's $disk, /dev/mem and $con in /, /etc and /home: none is in the new $S or in its /home volume; control: this VM's root opens all three" "control '$k'; make $m, start $s ($o); in $S: '$in' (want only /home/sv-image/sub); nodes on the disk: '$there'"
  # who such a program is, as this VM sees it: never its root, and only in the container's own user namespace
  own=$(awk '$1 == 0 { print $2 }' "/proc/$(cpid $S)/uid_map"); suid=; caps=
  as() {
    timeout 40 incus exec $S --user=1000 --group=1000 -- "/bin/$1-sleep" "$2" </dev/null >/dev/null 2>&1 & w=$!
    p=; for _ in $(seq 20); do p=$(pgrep -xf "/bin/$1-sleep $2" | grep -vx "$w" | while read -r q; do [ "$(readlink "/proc/$q/ns/user")" = "$(readlink "/proc/$(cpid $S)/ns/user")" ] && echo "$q"; done | head -n 1); [ -z "$p" ] || break; sleep 0.5; done
    echo "euid=$(awk '/^Uid:/ { print $3 }' "/proc/$p/status") eff=$(awk '/^CapEff:/ { print $2 }' "/proc/$p/status") ns=$([ "$(readlink "/proc/$p/ns/user")" != "$(readlink /proc/self/ns/user)" ] && echo own || echo vm)"
    kill "$p" "$w"
  }
  suid=$(as suid 31.1 2>/dev/null); caps=$(as caps 31.2 2>/dev/null)
  # with the nodes put there now, by hand: neither gets at them
  R=$pools/$S/containers/$S/rootfs; nodes "$R/etc"
  reads() { for a in disk mem tty; do e=$(incus exec $S --user=1000 --group=1000 -- "/bin/$1-head" -c 1 "/etc/sv-$a" </dev/null 2>&1 >/dev/null) && echo "$a=read" || echo "$a=${e##*: }"; done | one; }
  x=$(reads suid); y=$(reads caps); unnode "$R/etc"; none="disk=$no mem=$no tty=$no"
  [ "${own:-0}" -gt 0 ] && [[ $suid == "euid=$own eff="*" ns=own" ]] && [[ $caps == "euid=$((own + 1000)) eff="*" ns=own" ]] && [[ $caps != *eff=0000000000000000* ]] && [ "$x" = "$none" ] && [ "$y" = "$none" ]
  row container.setuid $? "an image's setuid-root program is $S's root (uid $own here: $suid), one with file capabilities has them in $S's user namespace alone ($caps); neither opens this VM's devices" "$S's root is uid $own here; setuid: '$suid', capabilities: '$caps'; the devices: '$x', '$y'"
  # our own again
  $lib/ct-make.sh $S sekivm-zone </dev/null >/dev/null 2>&1; stop_ct $S; $lib/ct-start.sh $S </dev/null >/dev/null 2>&1; wait_for 60 reaches $S; wait_for 120 cx $S docker info
  incus image delete sekivm-devices </dev/null >/dev/null 2>&1; rm -rf "/var/lib/incus/storage-pools/${S:?}/custom/default_home/sv-image" "${t:?}"
}
# docker's own ways to a device of this VM, in $S: images that carry nodes of its disk, memory and
# console, and docker's options for devices; then what docker has to do all the same
check_docker_devices() {
  # not in /tmp, which is nodev
  t=$(mktemp -d -p /root); r=$t/r; tp=$(cpid $T); wait_for 120 cx $S docker info
  # shellcheck disable=SC2046,SC2183 # two numbers
  nums=$(printf '%d %d' $(stat -c '0x%t 0x%T' "$disk"))
  mkdir -p "$r/bin" "$t/n" "$t/ctx"; cx $S sh -c 'cat "$(command -v busybox)"' </dev/null > "$r/bin/busybox"; chmod 0755 "$r/bin/busybox"
  for a in sh cat id ls head tty mknod mount mkdir find; do ln -s busybox "$r/bin/$a"; done
  into() { incus exec $S -- docker "$@" 2>&1; }
  tar -C "$r" -c . | into import - sv-plain >/dev/null
  nodes "$t/n"; k=$(bash -c "$opened" sh "$t/n" | one); nodes "$r"
  all() { [[ $1 == *"disk="*"mem="*"tty="* && $1 != *=open* ]]; }
  bad=; said=; [ "$k" = "$t/n/disk=open $t/n/mem=open $t/n/tty=open" ] || bad="control: $k;"
  # docker load: an image as docker save writes it, with the nodes in its layer
  tar -C "$r" -cf "$t/layer.tar" .; h=$(sha256sum < "$t/layer.tar" | cut -d' ' -f1)
  case $(uname -m) in aarch64) ar=arm64 ;; *) ar=amd64 ;; esac
  printf '{"architecture":"%s","os":"linux","config":{},"rootfs":{"type":"layers","diff_ids":["sha256:%s"]}}' $ar "$h" > "$t/config.json"
  printf '[{"Config":"config.json","RepoTags":["sv-load:latest"],"Layers":["layer.tar"]}]' > "$t/manifest.json"
  o=$(tar -C "$t" -c manifest.json config.json layer.tar | into load | one); i=$(nested $S --pull never sv-load sh -c "$opened" sh / | one)
  all "$i" || [[ $o == *"not permitted"* ]] || bad="$bad load: $o, $i;"; said="$said load: $i;"
  o=$(into import - sv-import < "$t/layer.tar" | one); i=$(nested $S --pull never sv-import sh -c "$opened" sh / | one)
  all "$i" || [[ $o == *"not permitted"* ]] || bad="$bad import: $o, $i;"; said="$said import: $i;"
  # docker build: a tar with the nodes that ADD unpacks, and a step that makes one
  tar -C "$t/n" -cf "$t/ctx/n.tar" .; printf 'FROM sv-plain\nADD n.tar /n/\n' > "$t/ctx/Dockerfile"
  o=$(tar -C "$t/ctx" -c . | into build -t sv-build - | tail -n 3 | one); i=$(nested $S --pull never sv-build sh -c "$opened" sh /n | one)
  # buildkit fails at a node it could not make, the older builder leaves it out
  [[ $i != *"No such image"* ]] || i="the build fails"
  all "$i" || [ "$i" = "the build fails" ] || bad="$bad build, ADD: $o, $i;"; said="$said ADD in a build: $i;"
  o=$(printf 'FROM sv-plain\nRUN mknod /made b %s; ls /made; head -c 1 /made > /dev/null && echo it-$((40+2))\n' "$nums" | into build --no-cache - | one)
  [[ $o == *"not permitted"* && $o != *it-42* ]] || bad="$bad build, RUN mknod: $o;"
  # docker's options: every privilege, a rule for all devices, the disk by name
  try='mknod /made b '"$nums"'; (exec 3</made) && echo it-opened; mkdir /t; mount -t devtmpfs none /t && echo it-mounted; find /dev /t -type b 2>/dev/null | busybox sed "s/^/block:/"; echo end'
  for a in "--privileged" "--cap-add ALL --device-cgroup-rule a_*:*_rwm --security-opt seccomp=unconfined --security-opt apparmor=unconfined" "--privileged --pid host -v /dev:/dev"; do
    read -ra opts <<<"$a"; opts=("${opts[@]//_/ }")
    o=$(nested $S "${opts[@]}" sv-plain sh -c "$try" | one)
    # what went wrong and what was said come apart: "end" need not be the last word
    [[ $o == *"not permitted"* && " $o " == *" end "* && $o != *it-* && $o != *block:* ]] || bad="$bad run $a: $o;"
  done
  o=$(nested $S --device "$disk" sv-plain head -c 1 "$disk" | one); [[ $o == *"no such file"* ]] || bad="$bad --device $disk: $o;"; said="$said --device $disk: $(echo "$o" | cut -c1-120);"
  [ -z "$bad" ] && [ "$(cpid $T)" = "$tp" ]
  row escape.devices.docker $? "docker in $S never gets at this VM's $disk, memory or $con: images that carry such nodes (load, import, ADD), a build step and --privileged containers that make one or mount devtmpfs, --device:$said control: this VM's root opens each node" "$bad said:$said"
  # the usual work
  bad=
  o=$(nested $S sv-plain sh -c 'echo x > /dev/null && head -c 4 /dev/urandom | busybox wc -c && head -c 2 /dev/zero | busybox wc -c' | one); [ "$o" = "4 2" ] || bad="$bad usual devices: $o;"
  o=$(timeout 60 incus exec $S -t -- docker run --rm -t sv-plain sh -c 'tty; echo on-the-tty > /dev/tty' </dev/null 2>&1 | tr -d '\r' | one); [[ $o == *"/dev/pts/"*on-the-tty* ]] || bad="$bad a terminal: $o;"
  o=$(printf 'FROM sv-plain\nRUN echo built > /file && ls -l /dev/null\nCMD ["cat", "/file"]\n' | into build -t sv-built - | one); o2=$(nested $S sv-built | one); [ "$o2" = built ] || bad="$bad build: $o, $o2;"
  o=$(nested $S --privileged sv-plain sh -c 'mkdir -p /m && mount -t tmpfs none /m && echo fine' | one); [ "$o" = fine ] || bad="$bad --privileged: $o;"
  cx $S sh -c 'mkdir -p /root/sv-compose; printf "FROM sv-plain\nRUN echo made > /made\n" > /root/sv-compose/Dockerfile; printf "services:\n  one:\n    build: .\n    image: sv-composed\n    network_mode: none\n    command: [sh, -c, \"cp /made /v/f && cat /v/f\"]\n    volumes: [\"data:/v\"]\nvolumes:\n  data: {}\n" > /root/sv-compose/compose.yml' </dev/null
  o=$(cx $S timeout 90 docker compose -f /root/sv-compose/compose.yml run --build --rm one </dev/null 2>&1 | tail -n 3 | tr -d '\r' | one); [[ " $o" == *" made" ]] || bad="$bad compose: $o;"
  o=$(cx $S docker run --rm -v sv-compose_data:/v sv-plain cat /v/f </dev/null 2>&1); [ "$o" = made ] || bad="$bad compose's volume: $o;"
  cx $S sh -c 'docker compose -f /root/sv-compose/compose.yml down -v; rm -r /root/sv-compose' </dev/null >/dev/null 2>&1
  dr=$(cx $S docker info --format '{{.Driver}}' </dev/null 2>&1)
  [ -z "$bad" ]; row container.docker $? "docker ($dr) in $S does its usual work: run with null, zero and urandom, a terminal, build, a tmpfs in --privileged, compose with a build and a volume" "$bad"
  compose_is; row container.compose $? "$S as it comes: $said" "$wrong"
  cx $S docker image rm -f sv-composed sv-plain sv-load sv-import sv-build sv-built </dev/null >/dev/null 2>&1; rm -rf "${t:?}"
}
check_restarts() {
  was=$(eth0_is $S); f0=$(fwd_pid a); tp=$(cpid $T)
  # trusted works on meanwhile: git in a repository of its own, and its gateway's DNS
  cu $T sh -c 'rm -rf /work/own/t-repo && git init -q /work/own/t-repo' </dev/null
  cx $T sh -c 'n=0; g=0; p=0; rm -f /run/stop-loop; while [ ! -e /run/stop-loop ] && [ $n -lt 600 ]; do n=$((n + 1))
      git -c safe.directory="*" -C /work/own/t-repo status --porcelain >/dev/null 2>&1 || g=$((g + 1))
      python3 '$IN'/probe.py dns 10.100.2.1 "$1" | grep -q "^ok rcode=0" || p=$((p + 1)); sleep 0.5; done; echo "$n $g $p"' sh "$ALLOWED" </dev/null > /run/sekivm-loop &
  lp=$!
  bad=; times=
  for i in 1 2 3; do
    p0=$(cpid $S); t0=$(date +%s)
    incus restart $S --timeout 30 </dev/null >/dev/null 2>&1 || { bad="$bad $i: a clean restart failed, forced;"; incus restart $S --force </dev/null >/dev/null 2>&1; }
    wait_for 60 reaches $S || bad="$bad $i: $S does not reach $ALLOWED ($(https $S "$ALLOWED"));"
    times="$times $(( $(date +%s) - t0 ))s"
    [ "$(cpid $S)" != "$p0" ] || bad="$bad $i: the same init;"
    [ "$(eth0_is $S)" = "$was" ] || bad="$bad $i: eth0 '$(eth0_is $S)';"
    nosuid "$(work_opts $S)" || bad="$bad $i: /work $(work_opts $S);"
    wait_for 60 cx $S docker info || bad="$bad $i: no dockerd;"
  done
  cx $T touch /run/stop-loop </dev/null; wait $lp
  read -r ln lg lq < /run/sekivm-loop
  [ -z "$bad" ]
  row "restart.$S" $? "incus restart 3 times: eth0 the same each time ($was), /work nosuid,nodev, https://$ALLOWED/ by name and dockerd back, with nothing set again; restart until https:$times; the forwarder's pid $f0 -> $(fwd_pid a)" "$bad before: $was"
  [ "${ln:-0}" -gt 5 ] && [ "$lg" = 0 ] && [ "$lq" = 0 ] && [ "$(cpid $T)" = "$tp" ]
  row "restart.$S.others" $? "$T meanwhile: $ln rounds of git status and a DNS query to its gateway, none failed" "$T: of ${ln:-?} rounds git failed ${lg:-?}, DNS ${lq:-?}; init $tp -> $(cpid $T)"

  # the forwarder killed: the TAP and its configuration stay in the container
  idx=$(cx $S cat /sys/class/net/eth0/ifindex </dev/null); was=$(eth0_is $S); f0=$(fwd_pid a); p0=$(cpid $S); t0=$(date +%s)
  kill -9 "$f0"; sleep 0.2
  mid=$(eth0_is $S)
  wait_for 60 sh -c '[ "$(systemctl show -p MainPID --value sekivm-fwd@a.service)" != '"$f0"' ] && grep -q ^connected /run/sekivm/fwd-a.state'
  wait_for 30 reaches $S; r=$?; t1=$(date +%s)
  [ $r = 0 ] && [ "${mid% linkdown}" = "$was" ] && [ "$(eth0_is $S)" = "$was" ] && [ "$(cx $S cat /sys/class/net/eth0/ifindex </dev/null)" = "$idx" ] \
    && [ "$(cpid $S)" = "$p0" ] && [ "$(fwd_pid a)" != "$f0" ]
  row restart.forwarder $? "wire a's forwarder killed (pid $f0 -> $(fwd_pid a)): $S kept eth0 (index $idx; without the cable: $mid) and its init, and reaches $ALLOWED again after $((t1 - t0))s" "https $r; eth0 before '$was', after the kill '$mid', now '$(eth0_is $S)', index $idx -> $(cx $S cat /sys/class/net/eth0/ifindex </dev/null 2>&1); init $p0 -> $(cpid $S); forwarder $f0 -> $(fwd_pid a): $(journalctl -u sekivm-fwd@a -n 3 --no-pager -o cat | one)"

  # sandbox's root deletes its own eth0: only its wire goes, and its next start, at once, has it again
  cx $S ip link del eth0 </dev/null; sleep 1
  gone=$(https $S "$ALLOWED"); other=$(https $T "$ALLOWED")
  incus restart $S --timeout 30 </dev/null >/run/sekivm-err 2>&1; rs=$?
  wait_for 60 reaches $S; b=$?
  ! good "$gone" && good "$other" && [ $rs = 0 ] && [ $b = 0 ] && [ "$(eth0_is $S)" = "$was" ]
  row restart.nic-deleted $? "root in $S deleted eth0: $S is cut off ($gone), $T is not ($other); after incus restart $S has its wire again: $(eth0_is $S)" "after the deletion $S '$gone', $T '$other'; restart $rs $(one < /run/sekivm-err); https $b; eth0 '$(eth0_is $S)'"

  # reboot from inside: LXC ends it and Incus starts it again, with the hooks
  p0=$(cpid $S); t0=$(date +%s)
  cx $S systemctl reboot </dev/null >/dev/null 2>&1
  wait_for 90 new_init $S "$p0"; r=$?; wait_for 60 reaches $S; b=$?; t1=$(date +%s); wait_for 60 cx $S docker info; k=$?
  /usr/local/lib/sekivm/confined.sh $S 2>/run/sekivm-err; cf=$?
  [ $r = 0 ] && [ $b = 0 ] && [ $k = 0 ] && [ $cf = 0 ] && [ "$(eth0_is $S)" = "$was" ] && nosuid "$(work_opts $S)" && [ "$(cpid $T)" = "$tp" ]
  row restart.reboot $? "reboot by root in $S: a new init ($p0 -> $(cpid $S)), confined, on its wire ($(eth0_is $S)) after $((t1 - t0))s, /work nosuid,nodev, dockerd back; $T untouched" "new init: $r (0: yes; $p0 -> $(cpid $S)), https $b, dockerd $k, confined $cf $(one < /run/sekivm-err), eth0 '$(eth0_is $S)' (before '$was'), /work $(work_opts $S); $T init $tp -> $(cpid $T)"

  # what a container's root does to its eth0 before it powers off must not reach the other one, nor
  # its own next start: names (the wires' names in the VM, both ways), alias, MTU, address, queue
  for pr in "$S $T wire-b" "$T $S wire-a"; do
    # shellcheck disable=SC2086 # three words
    set -- $pr
    w1=$(eth0_is "$1"); w2=$(eth0_is "$2")
    cx "$1" sh -c 'ip link property add dev eth0 altname "$1"; ip link set eth0 alias tainted; ip link set eth0 mtu 1400; ip addr add 10.99.9.9/32 dev eth0; tc qdisc replace dev eth0 root pfifo limit 7' sh "$3" </dev/null >/dev/null 2>&1
    seen() { cx "$1" sh -c 'ip link show dev eth0; ip -4 addr show dev eth0; tc qdisc show dev eth0' </dev/null 2>&1 | grep -oE 'altname [^ ]*|alias tainted|10\.99\.9\.9|limit 7p' | LC_ALL=C sort -u | one; }
    k=$(seen "$1")
    cx "$1" systemctl poweroff </dev/null >/dev/null 2>&1
    wait_for 60 sh -c '[ "$(incus list "^'"$1"'\$" -c s -f csv)" = STOPPED ]'; off=$?
    e=$(incus restart "$2" --timeout 30 </dev/null 2>&1); r2=$?; wait_for 60 reaches "$2"; b2=$?; n2=$(eth0_is "$2")
    e="$e $(incus start "$1" </dev/null 2>&1)"; wait_for 60 reaches "$1"; b1=$?; n1=$(eth0_is "$1"); left=$(seen "$1")
    [ "$k" = "10.99.9.9 alias tainted altname $3 limit 7p" ] && [ $off = 0 ] && [ $r2 = 0 ] && [ $b2 = 0 ] && [ "$n2" = "$w2" ] && [ $b1 = 0 ] && [ "$n1" = "$w1" ] && [ -z "$left" ]
    row "restart.tainted.$1" $? "$1's root set on its eth0: $k, MTU 1400, and powered off: $2 restarts and has its wire ($n2); $1 starts with none of it ($n1)" "set: '$k'; $1 off: $off; $2 restart $r2, https $b2, eth0 '$n2' (before '$w2'); $1 then https $b1, eth0 '$n1' (before '$w1'), left: '${left:-nothing}'; $(echo "$e" | one)"
  done

  # incusd restarted while both containers work: each makes and removes a device file all the time,
  # one of the calls Incus answers for them (security.syscalls.intercept). "incus exec" has to work
  # again too: LXC loses its connection to incusd when such a call comes while incusd is away, takes
  # a new one at the next such call, and an exec in between fails ("Failed to retrieve PID")
  a=$(cpid $S) b=$(cpid $T); bad=; slow=0
  for c in $S $T; do cx "$c" systemd-run --quiet --collect --unit=sekivm-mknod sh -c 'while :; do mknod /run/sekivm-null c 1 3; rm -f /run/sekivm-null; sleep 0.2; done' </dev/null; done
  for i in 1 2 3 4 5 6 7 8; do
    systemctl reset-failed incus.service; systemctl restart incus.service; wait_for 60 incus admin waitready --timeout 5
    for c in $S $T; do
      incus exec "$c" -- true >/dev/null 2>&1 </dev/null && continue
      slow=$((slow + 1)); wait_for 15 incus exec "$c" -- true || bad="$bad restart $i: incus exec $c: $(incus exec "$c" -- true </dev/null 2>&1);"
    done
  done
  for c in $S $T; do cx "$c" systemctl stop sekivm-mknod </dev/null; done
  [ -n "$a" ] && [ -n "$b" ] && [ -z "$bad" ] && [ "$(cpid $S)" = "$a" ] && [ "$(cpid $T)" = "$b" ] && reaches $S && reaches $T
  row restart.incusd $? "incusd restarted 8 times while both work: they kept their init ($a, $b) and their wires, and answer incus exec (not at once $slow of 16 times)" "$bad $S init $a -> $(cpid $S), $T $b -> $(cpid $T); https $(https $S "$ALLOWED"), $(https $T "$ALLOWED")"
  # the same with such calls only while incusd is away, then none for 20 s, then one
  cx $T systemd-run --quiet --collect --unit=sekivm-mknod sh -c 'm() { mknod /run/sekivm-null c 1 3; rm -f /run/sekivm-null; }; i=0; while [ $i -lt 30 ]; do m; i=$((i + 1)); sleep 0.2; done; sleep 20; m; sleep 5' </dev/null
  # not incus.socket: incus-startup.service needs it, and stops the containers when it goes
  systemctl reset-failed incus.service; systemctl stop incus.service; sleep 7; systemctl start incus.service; wait_for 60 incus admin waitready --timeout 5
  e=$(incus exec $T -- true </dev/null 2>&1); r=$?; t0=$(date +%s)
  wait_for 40 incus exec $T -- true; r2=$?
  [ $r2 = 0 ] && [ "$(cpid $T)" = "$b" ]
  row restart.incusd.exec $? "calls Incus answers for $T while incusd was away: incus exec then $([ $r = 0 ] && echo works || echo "fails ($e), and works again after $(($(date +%s) - t0)) s, at $T's next such call"); its init and wire stay" "incus exec $T: $e (exit $r), still failing 40 s later; init $b -> $(cpid $T)"
}

case $MODE in
  checks) check_unpriv; check_wires; check_dind; check_nested; check_vsock; check_confinement; check_kernel; check_isolation; check_sources; check_work; check_limits; check_disk ;;
  restarts) check_work_size; check_restarts; check_new; check_layer; check_build; check_hostile_git; check_cut; check_image_devices; check_devices; check_docker_devices; check_unconfined; check_full restart.pool-full pool; check_full restart.root-full root
    # a new container comes without the rows' helpers, which the rows after these run in it
    o=$(bash "$here/zone.sh" push </dev/null 2>&1); [ "$o" = ok ] || res helpers FAIL "not copied into $S and $T again: $o" ;;
  *) echo "usage: zones-check.sh checks <allowed> <trusted-only> <denied> | restarts <allowed> <trusted-only> <denied>" >&2; exit 2 ;;
esac
echo DONE
