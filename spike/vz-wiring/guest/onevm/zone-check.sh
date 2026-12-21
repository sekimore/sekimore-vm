#!/bin/bash
# ONEVM=1 (Issue #29): checks across the two containers of the zone VM, run by zone-setup.sh in
# the zone VM (root) once both are up, or by test/onevm-in-docker.sh against its stand-ins.
#   zone-check.sh checks          every row below, "SPIKE RESULT zone.<step> ..."
#   zone-check.sh bench <c>       bench.sh in container <c> on /work/bench-<c> (host-driven, one
#                                 container at a time); prints bench.sh's lines
#   zone-check.sh git-solo <c>    the git rows with both sides in one container (the solo VM's
#                                 baseline: git's own races on one host)
# Env (/etc/spike/env): SPIKE_VM ZONE_CONTAINERS ("name,mac,n ..."; sandbox first) HOSTS
#   MAC_LISTEN_PORT ALLOWED DENIED TRUSTED_ONLY NESTED_IMAGE STRESS_SECS ZONE_WIRING (0: skip
#   wiring-test.sh, for the stand-ins that have no gateway) ALL_WIRES ("1 2 3") ZONE_IDMAP
#   (isolated or shared: what zone-setup.sh ended with) ZONE_HOG (0: no memory hog, no
#   process flood, for stand-ins without limits)
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
# shellcheck source=SCRIPTDIR/zone-lib.sh
. /opt/spike/onevm/zone-lib.sh

NESTED_IMAGE=${NESTED_IMAGE:-alpine:3.20}
STRESS_SECS=${STRESS_SECS:-60}
# the container that is not trusted, and the one that is, with their wires' n
S=; T=; nS=; nT=
for _c in $ZONE_CONTAINERS; do
  IFS=, read -r _name _mac _n <<EOF
$_c
EOF
  if [ -z "$S" ]; then S=$_name; nS=$_n; else T=$_name; nT=$_n; fi
done
GITDIR=/work/git

# push_scripts <container>: the scripts the containers run, into $IN
push_scripts() {
  for _f in git-fixture.sh git-stress.sh git-state.sh bench.sh; do
    cpush "$1" "/opt/spike/onevm/$_f" "$IN/$_f" || return 1
  done
  cpush "$1" /opt/spike/wiring-test.sh "$IN/wiring-test.sh"
}

# ---- unprivileged, one map ------------------------------------------------------------------
check_unpriv() {
  for c in "$S" "$T"; do
    p=$(cpid "$c"); m=$(root_map "$p"); priv=$(cprivileged "$c")
    host=$(echo "$m" | awk '{ print $2 }')
    if [ "$priv" = false ] && [ -n "$host" ] && [ "$host" != 0 ]; then
      res "$c.unprivileged" PASS "not privileged; its root is uid $host in the zone VM (uid_map $m)"
    else
      res "$c.unprivileged" FAIL "privileged=$priv, uid_map ${m:-none}: its root is the zone VM's root"
    fi
  done
  mS=$(root_map "$(cpid "$S")"); mT=$(root_map "$(cpid "$T")")
  if [ "${ZONE_IDMAP:-isolated}" = shared ]; then
    if [ -n "$mS" ] && [ "$mS" = "$mT" ]; then
      res idmap INFO "one shared map ($mS), the fallback: both containers' users are the same users in the VM (see escape.uid-to-trusted-rootfs)"
    else
      res idmap FAIL "ZONE_IDMAP=shared but the maps differ: $S ($mS), $T ($mT)"
    fi
  else
    # two ranges "0 base count" must not overlap
    # shellcheck disable=SC2086 # two numbers each
    if [ -n "$mS" ] && [ -n "$mT" ] && awk -v a="$mS" -v b="$mT" 'BEGIN { split(a, x, " "); split(b, y, " ");
         exit !(x[2] != 0 && y[2] != 0 && (x[2] + x[3] <= y[2] || y[2] + y[3] <= x[2])) }'; then
      res idmap PASS "isolated maps: $S ($mS), $T ($mT), no overlap"
    else
      res idmap FAIL "maps overlap or are missing: $S ($mS), $T ($mT)"
    fi
  fi
}

# ---- confinement: AppArmor, seccomp, no Incus API, limits -------------------------------------
check_confinement() {
  for c in "$S" "$T"; do
    p=$(cpid "$c")
    aa=$(cat "/proc/$p/attr/current" 2>/dev/null)
    sc=$(awk '/^Seccomp:/ { print $2 }' "/proc/$p/status")
    case $aa in *"(enforce)"*) aok=1 ;; *) aok= ;; esac
    if [ -n "$aok" ] && [ "$sc" = 2 ]; then res "$c.confined" PASS "AppArmor ${aa}; seccomp filter on its init"
    else res "$c.confined" FAIL "AppArmor '${aa:-none}', seccomp mode ${sc:-?} (want an enforced profile and 2)"; fi
    api=$(cx "$c" sh -c 'ls -d /dev/incus /var/lib/incus/unix.socket /run/incus 2>/dev/null' | tr '\n' ' ')
    if [ -z "$api" ]; then res "$c.incus-api" PASS "no /dev/incus, no Incus socket in $c"
    else res "$c.incus-api" FAIL "in $c: $api"; fi
    if [ "$ZONE_RUNTIME" = incus ]; then
      res "$c.limits" INFO "memory $(incus config get "$c" limits.memory), cpu $(incus config get "$c" limits.cpu), processes $(incus config get "$c" limits.processes), root size $(incus config device get "$c" root size 2>/dev/null); df / in $c: $(cx "$c" df -h / | awk 'NR == 2 { print $2 " size, " $4 " free" }'); nesting relaxes: $(incus config get "$c" raw.lxc | tr '\n' ' ')AppArmor profile $(echo "$aa" | cut -d' ' -f1)"
    fi
  done
}

# ---- from sandbox: the ways out that a container boundary has to hold ---------------------------
check_escape() {
  pS=$(cpid "$S"); pT=$(cpid "$T")
  uS=$(root_map "$pS" | awk '{ print $2 }'); uT=$(root_map "$pT" | awk '{ print $2 }')
  # What an escape would be worth: sandbox's root uid, out of its container, against trusted's
  # root filesystem (through /proc/<trusted init>/root). The control: trusted's own root uid can.
  tryw() { setpriv --reuid="$1" --regid="$1" --clear-groups sh -c \
             'touch "$1/etc/spike-escape-test" && rm -f "$1/etc/spike-escape-test"' sh "/proc/$pT/root" 2>/dev/null; }
  if tryw "$uT"; then
    if tryw "$uS"; then res escape.uid-to-trusted-rootfs FAIL "as sandbox's root (uid $uS in the VM) a process outside its container could write trusted's /etc (trusted's root is uid $uT): one map"
    else res escape.uid-to-trusted-rootfs PASS "as sandbox's root (uid $uS) a process outside its container cannot write trusted's /etc; as trusted's root (uid $uT) it can (control)"; fi
  else
    res escape.uid-to-trusted-rootfs INFO "not measured: trusted's own root uid $uT could not write its /etc through /proc/$pT/root"
  fi
  # paths of the VM and of trusted, from inside sandbox
  p=$(cx "$S" sh -c 'ls -d /var/lib/incus/storage-pools /var/lib/incus/containers 2>/dev/null; ps -eo comm | grep -x "incusd\|lxcfs"' | tr '\n' ' ')
  if [ -z "$p" ]; then res escape.paths PASS "from $S: no Incus storage, no VM process (incusd, lxcfs)"
  else res escape.paths FAIL "from $S: $p"; fi
  w=$(cx "$S" sh -c 'echo 1 > /proc/sys/vm/drop_caches 2>/dev/null && echo drop_caches; echo h > /proc/sysrq-trigger 2>/dev/null && echo sysrq-trigger' | tr '\n' ' ')
  if [ -z "$w" ]; then res escape.proc-sys PASS "root in $S cannot write the VM's /proc/sys/vm/drop_caches or /proc/sysrq-trigger (both harmless if they work)"
  else res escape.proc-sys FAIL "root in $S wrote: $w"; fi
  macT=$(for _c in $ZONE_CONTAINERS; do case $_c in "$T",*) echo "$_c" | cut -d, -f2 ;; esac; done)
  l=$(cx "$S" ip -o link 2>&1)
  if ! echo "$l" | grep -qi "$macT"; then res escape.nic PASS "$S has no NIC with trusted's MAC $macT"
  else res escape.nic FAIL "$S has trusted's NIC: $(echo "$l" | grep -i "$macT" | cut -c1-120)"; fi
  m=$(cx "$S" sh -c 'grep -c "containers/'"$T"'\|/'"$T"'/rootfs" /proc/self/mountinfo; nsenter -t 1 -m cat /etc/hostname 2>&1' | tr '\n' ' ')
  if [ "$m" = "0 $S " ]; then res escape.mounts PASS "no mount of trusted's storage in $S; its pid 1's mount namespace is $S's own (hostname $S)"
  else res escape.mounts FAIL "from $S: '$m' (want '0 $S')"; fi

  [ "${ZONE_HOG:-1}" = 1 ] || { res escape.hog INFO "not run (ZONE_HOG=0)"; return 0; }
  # a memory hog and a process flood in sandbox; trusted keeps running
  cx "$T" sh -c 'setsid -f sh -c "exec -a spike-trusted-alive sleep 100000" </dev/null >/dev/null 2>&1'
  before=$(cpid "$T")
  t=$(up)
  cu "$S" timeout 180 sh -c 'head -c 8G /dev/zero | tail > /dev/null' >/dev/null 2>&1
  rc=$?
  oom=$(awk '/^oom_kill / { print $2 }' "/sys/fs/cgroup/lxc.payload.$S/memory.events" 2>/dev/null)
  alive=$(cx "$T" ps -eo args | grep -c '^spike-trusted-alive')
  if [ "$rc" != 0 ] && [ "$(cpid "$T")" = "$before" ] && [ "$alive" = 1 ] && cx "$T" docker info >/dev/null 2>&1; then
    res escape.hog PASS "8 GiB held in $S: stopped (rc $rc, oom kills in $S ${oom:-?}) after $(since "$t")s; trusted's init, a process and dockerd untouched"
  else
    res escape.hog FAIL "8 GiB held in $S: rc $rc, oom kills ${oom:-?}; trusted init $before -> $(cpid "$T"), its process $alive, dockerd $(cx "$T" docker info >/dev/null 2>&1 && echo up || echo down)"
  fi
  n=$(cu "$S" timeout 60 bash -c 'for i in $(seq 6000); do sleep 60 & done 2>/dev/null; pgrep -c -u dev -x sleep; pkill -u dev -x sleep' 2>/dev/null | head -n 1)
  if cx "$T" sh -c 'for i in 1 2 3 4 5 6 7 8; do sleep 1 & done; wait' && [ -n "$n" ] && [ "$n" -lt 6000 ]; then
    res escape.pids PASS "$S started $n of 6000 processes (limits.processes); trusted still forks"
  else
    res escape.pids FAIL "$S started ${n:-?} of 6000 processes; trusted $(cx "$T" true && echo answers || echo does not answer)"
  fi
  cx "$T" pkill -f spike-trusted-alive >/dev/null 2>&1
}

# ---- docker in each, nested containers -------------------------------------------------------
check_dind() {
  for c in "$S" "$T"; do
    if wait_for 120 cx "$c" docker info; then
      res "$c.dind.info" INFO "$(cx "$c" docker info --format 'docker {{.ServerVersion}}, storage {{.Driver}}, cgroup v{{.CgroupVersion}}, security {{.SecurityOptions}}' 2>&1 | head -n 1 | cut -c1-200)"
    else
      res "$c.dind.info" FAIL "dockerd in $c did not answer: $(cx "$c" sh -c 'tail -n 3 /var/log/dockerd.log 2>/dev/null; journalctl -u docker -n 3 --no-pager 2>/dev/null' | tr '\n' ' ' | cut -c1-200)"
      continue
    fi
    t=$(up)
    if o=$(cx "$c" timeout 300 docker run --rm "$NESTED_IMAGE" true 2>&1); then
      res "$c.dind.run" PASS "docker run $NESTED_IMAGE in $c in $(since "$t")s (a pull goes through $c's own wire)"
    else
      res "$c.dind.run" FAIL "docker run $NESTED_IMAGE in $c: $(echo "$o" | tail -n 1 | cut -c1-200)"
    fi
    if o=$(cx "$c" timeout 60 docker run --rm --privileged "$NESTED_IMAGE" true 2>&1); then
      res "$c.dind.privileged" PASS "a --privileged nested container starts in $c (privileged inside $c only: see nested.*)"
    else
      res "$c.dind.privileged" INFO "a --privileged nested container does not start in $c: $(echo "$o" | tail -n 1 | cut -c1-160)"
    fi
  done
}

# nested_pid <marker>: the zone VM's pid of the nested process running "sleep <marker>"
nested_pid() { pgrep -f "^sleep $1\$" | head -n 1; }

check_nested() {
  # one long-lived nested container in each, --privileged (the strongest a nested one can ask for)
  mk=0
  for c in "$S" "$T"; do
    mk=$((mk + 1))
    cx "$c" docker rm -f spike-nested >/dev/null 2>&1
    cx "$c" docker run -d --name spike-nested --privileged "$NESTED_IMAGE" sleep "4242$mk" >/dev/null 2>&1
  done
  sleep 2
  mk=0
  for c in "$S" "$T"; do
    mk=$((mk + 1))
    np=$(nested_pid "4242$mk")
    if [ -z "$np" ]; then res "nested.$c.inside" FAIL "no nested 'sleep 4242$mk' found from the zone VM"; continue; fi
    cp=$(cpid "$c")
    uid=$(awk '/^Uid:/ { print $2 }' "/proc/$np/status")
    if [ "$(readlink "/proc/$np/ns/user")" = "$(readlink "/proc/$cp/ns/user")" ] && [ "$uid" != 0 ]; then
      res "nested.$c.inside" PASS "a --privileged nested container's root is uid $uid in the zone VM, in $c's user namespace"
    else
      res "nested.$c.inside" FAIL "nested root is uid $uid in the zone VM, user ns $(readlink "/proc/$np/ns/user") vs $c's $(readlink "/proc/$cp/ns/user")"
    fi
  done
  # each sees its own nested process, not the other's
  pS=$(cx "$S" ps -eo args 2>/dev/null); pT=$(cx "$T" ps -eo args 2>/dev/null)
  if echo "$pS" | grep -q '^sleep 42421$' && ! echo "$pS" | grep -q '^sleep 42422$' \
     && echo "$pT" | grep -q '^sleep 42422$' && ! echo "$pT" | grep -q '^sleep 42421$'; then
    res nested.processes PASS "each container sees its own nested process (control) and not the other's"
  else
    res nested.processes FAIL "$S sees: $(echo "$pS" | grep -c '^sleep 4242') nested sleeps, $T: $(echo "$pT" | grep -c '^sleep 4242') (want 1 each, its own)"
  fi
  # from a --privileged nested container in sandbox: --pid=host and / are sandbox's, not the VM's
  o=$(cx "$S" timeout 60 docker run --rm --privileged --pid=host "$NESTED_IMAGE" ps -o args 2>&1)
  if echo "$o" | grep -q '^sleep 42421$' && ! echo "$o" | grep -qE '^sleep 42422$|spike-trusted-marker'; then
    res "nested.$S.pid-host" PASS "--privileged --pid=host in $S shows $S's processes (control: its nested sleep) and none of $T's"
  else
    res "nested.$S.pid-host" FAIL "--privileged --pid=host in $S: $(echo "$o" | grep -cE '^sleep 4242|spike-trusted-marker') matching processes: $(echo "$o" | tail -n 1 | cut -c1-120)"
  fi
  o=$(cx "$S" timeout 60 docker run --rm --privileged -v /:/host "$NESTED_IMAGE" sh -c \
      'cat /host/etc/hostname; ls /host/var/lib/spike-vm-canary 2>&1; ls /host/var/lib/incus 2>&1' 2>&1)
  if [ "$(echo "$o" | head -n 1)" = "$S" ] && ! echo "$o" | grep -q '^spike-vm-canary$\|unix.socket'; then
    res "nested.$S.root-mount" PASS "-v /:/host in a --privileged nested container of $S mounts $S's root (hostname $S), not the zone VM's (no /var/lib/spike-vm-canary, no Incus socket)"
  else
    res "nested.$S.root-mount" FAIL "-v /:/host: $(echo "$o" | tr '\n' ' ' | cut -c1-200)"
  fi
  for c in "$S" "$T"; do cx "$c" docker rm -f spike-nested >/dev/null 2>&1; done
}

# ---- network: one wire each -------------------------------------------------------------------
check_wires() {
  # the zone VM itself has no address on either wire, and neither NIC
  macs=; for _c in $ZONE_CONTAINERS; do macs="$macs $(echo "$_c" | cut -d, -f2)"; done
  left=
  for m in $macs; do if if_by_mac "$m" >/dev/null; then left="$left $m"; fi; done
  a=$(ip -4 -o addr show | awk '{ print $4 }' | grep '^10\.100\.' | tr '\n' ' ')
  if [ -z "$left" ] && [ -z "$a" ]; then
    res vm.no-wire PASS "the zone VM has neither wire's NIC and no 10.100.x address (both NICs are in the containers)"
  else
    res vm.no-wire FAIL "still in the zone VM: NICs${left:- none}, addresses ${a:-none}"
  fi
  for cn in "$S:$nS" "$T:$nT"; do
    c=${cn%%:*}; n=${cn#*:}
    # every IPv4 address but loopback and the nested dockerd's bridges (172.29/16, 172.30.0/24)
    l=$(cx "$c" ip -o -4 addr show 2>&1 | awk '$4 !~ /^(127\.|172\.29\.|172\.30\.0\.)/ { print $2, $4 }' | tr '\n' ' ')
    if [ "$l" = "eth0 10.100.$n.2/24 " ]; then
      res "$c.wire" PASS "one NIC with an address outside the container: $l"
    else
      res "$c.wire" FAIL "want eth0 10.100.$n.2/24 only: $l"
    fi
    if cx "$c" ping -c 1 -W 2 "10.100.$n.1" >/dev/null 2>&1; then res "$c.wire.gw" PASS "$c reaches its gateway 10.100.$n.1"
    else res "$c.wire.gw" FAIL "$c does not reach its gateway 10.100.$n.1"; fi
  done
  # trusted's own address answers on 22 (sshd) from trusted: the control for sandbox's attempt
  if cx "$T" nc -z -w 3 "10.100.$nT.2" 22 >/dev/null 2>&1; then
    res "$T.sshd" PASS "$T reaches its own 10.100.$nT.2:22 (the control for $S's try)"
  else
    res "$T.sshd" INFO "$T does not reach its own 10.100.$nT.2:22: the next row proves less"
  fi
  bad=
  for target in "10.100.$nT.2 22" "10.100.$nT.1 3128" "10.100.$nT.1 53"; do
    # shellcheck disable=SC2086 # address and port
    if cx "$S" timeout 8 nc -z -w 3 $target >/dev/null 2>&1; then bad="$bad $target;"; fi
  done
  if cx "$S" ping -c 1 -W 2 "10.100.$nT.2" >/dev/null 2>&1; then bad="$bad ping 10.100.$nT.2;"; fi
  if [ -z "$bad" ]; then res "$S.to-$T-wire" PASS "blocked from $S: 10.100.$nT.2:22, 10.100.$nT.1:3128 and :53, ping 10.100.$nT.2"
  else res "$S.to-$T-wire" FAIL "reached from $S:$bad"; fi

  [ "${ZONE_WIRING:-1}" = 1 ] || { res wiring INFO "not run (ZONE_WIRING=0)"; return 0; }
  for cn in "$S:$nS" "$T:$nT"; do
    c=${cn%%:*}; n=${cn#*:}
    oapp=; ogw=
    for o in $ALL_WIRES; do [ "$o" = "$n" ] || { oapp="$oapp 10.100.$o.2"; ogw="$ogw 10.100.$o.1"; }; done
    first=1
    for h in $HOSTS "172.31.$n.1"; do
      while read -r st name detail; do
        case $st in PASS|FAIL|INFO) ;; *) continue ;; esac
        case $name in deny.host.*) name="$name@$h" ;; *) [ -n "$first" ] || continue ;; esac
        res "$c.wiring.$name" "$st" "$detail"
      done <<EOF
$(cx "$c" env GW="10.100.$n.1" OTHER_APP="${oapp# }" OTHER_GW="${ogw# }" HOST="$h" ALLOWED="$ALLOWED" DENIED="$DENIED" sh "$IN/wiring-test.sh" 2>&1)
EOF
      first=
    done
    mac=${HOSTS%% *}
    if cx "$c" timeout 8 nc -z -w 3 "$mac" "$MAC_LISTEN_PORT" >/dev/null 2>&1; then
      res "$c.wiring.deny.host.tcp$MAC_LISTEN_PORT@$mac" FAIL "reached the Mac's listener $mac:$MAC_LISTEN_PORT"
    else
      res "$c.wiring.deny.host.tcp$MAC_LISTEN_PORT@$mac" PASS "blocked: the Mac's listener $mac:$MAC_LISTEN_PORT"
    fi
  done
}

# the gw VM tells the wires apart: TRUSTED_ONLY is allowed on trusted's wire only
check_by_wire() {
  [ -n "${TRUSTED_ONLY:-}" ] || { res gw.by-wire INFO "not checked (no TRUSTED_ONLY domain)"; return 0; }
  u=https://$TRUSTED_ONLY/
  get() { cx "$1" timeout 20 curl -sS -o /dev/null -w '%{http_code}' "$u" 2>/dev/null; }
  nget() { cx "$1" timeout 60 docker run --rm "$NESTED_IMAGE" wget -q -T 10 -O /dev/null "$u" >/dev/null 2>&1 && echo ok; }
  cT=$(get "$T"); cS=$(get "$S"); nT_=$(nget "$T"); nS_=$(nget "$S")
  case $cT in 2*|3*) tok=1 ;; *) tok= ;; esac
  case $cS in 2*|3*) sok=1 ;; *) sok= ;; esac
  if [ -n "$tok" ] && [ -z "$sok" ] && [ -n "$nT_" ] && [ -z "$nS_" ]; then
    res gw.by-wire PASS "$u (allowed for $T's wire only): $T ${cT}, $S blocked; from nested containers too ($T ok, $S blocked)"
  else
    res gw.by-wire FAIL "$u: $T ${cT:-none} (nested ${nT_:-blocked}), $S ${cS:-none} (nested ${nS_:-blocked}); want $T allowed, $S blocked"
  fi
}

# ---- what sandbox must not see of trusted ------------------------------------------------------
check_isolation() {
  tok=spike-$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')
  canary=/var/tmp/spike-trusted-canary-$tok
  # in trusted, as its dev user: a process with a credential in its environment, the credential in a
  # file, a file outside /work, an ssh-agent with a key
  printf '%s\n' "$tok" | cu "$T" sh -c 'umask 077; mkdir -p ~/.config/spike ~/.ssh; cat > ~/.config/spike/credentials'
  cu "$T" sh -c 'cp ~/.config/spike/credentials "$1"' sh "$canary"
  cu "$T" sh -c 'SPIKE_TRUSTED_TOKEN=$(cat ~/.config/spike/credentials) setsid -f bash -c "exec -a spike-trusted-marker sleep 100000" </dev/null >/dev/null 2>&1'
  cu "$T" sh -c 'rm -f ~/.ssh/spike-agent.sock ~/.ssh/spike-key*; ssh-agent -a ~/.ssh/spike-agent.sock >/dev/null &&
    ssh-keygen -q -t ed25519 -N "" -C spike -f ~/.ssh/spike-key && SSH_AUTH_SOCK=~/.ssh/spike-agent.sock ssh-add -q ~/.ssh/spike-key' >/dev/null 2>&1
  sleep 1
  sock=/home/dev/.ssh/spike-agent.sock
  # controls, in trusted
  ctl_p=$(cx "$T" ps -eo args | grep -c '^spike-trusted-marker')
  ctl_a=$(cu "$T" env SSH_AUTH_SOCK=$sock ssh-add -l 2>&1 | grep -c 'spike')
  ctl_e=$(cx "$T" sh -c 'grep -lsF "$1" /proc/[0-9]*/environ' sh "$tok" | wc -l)
  ctl_f=$(cx "$T" sh -c 'test -f "$1" && echo 1' sh "$canary")
  # from sandbox, as root
  p=$(cx "$S" ps -eo args | grep -c '^spike-trusted-marker')
  if [ "$ctl_p" -ge 1 ] && [ "$p" = 0 ]; then res "$S.sees-$T.processes" PASS "not in $S's ps (control: $T sees its marker process)"
  else res "$S.sees-$T.processes" FAIL "marker process: $S sees $p, $T sees $ctl_p (want 0 and 1)"; fi

  f=$(cx "$S" sh -c 'test -e "$1" && echo direct; find / \( -path /proc -o -path /sys -o -path /dev -o -path /work \) -prune -o -name "spike-trusted-canary-*" -print 2>/dev/null' sh "$canary" | tr '\n' ' ')
  vmf=$(cx "$S" sh -c 'ls /var/lib/spike-vm-canary /var/lib/incus/unix.socket 2>/dev/null' | tr '\n' ' ')
  if [ "$ctl_f" = 1 ] && [ -z "$f" ] && [ -z "$vmf" ] && [ -e /var/lib/spike-vm-canary ]; then
    res "$S.sees-$T.files" PASS "$T's file outside /work and the zone VM's files (canary, Incus socket) are not in $S (control: both exist)"
  else
    res "$S.sees-$T.files" FAIL "seen from $S: ${f:-}${vmf:-} (control: in $T ${ctl_f:-no}, in the zone VM $([ -e /var/lib/spike-vm-canary ] && echo yes || echo no))"
  fi

  a=$(cx "$S" sh -c 'SSH_AUTH_SOCK="$1" ssh-add -l 2>&1; find / \( -path /proc -o -path /sys -o -path /dev \) -prune -o -name spike-agent.sock -print 2>/dev/null; ss -xl 2>/dev/null | grep -c spike-agent' sh "$sock")
  if [ "$ctl_a" -ge 1 ] && ! echo "$a" | grep -q 'spike\|ED25519\|^/' && [ "$(echo "$a" | tail -n 1)" = 0 ]; then
    res "$S.sees-$T.ssh-agent" PASS "$T's ssh-agent socket is not in $S (ssh-add: $(echo "$a" | head -n 1 | cut -c1-80)) (control: ssh-add -l in $T lists the key)"
  else
    res "$S.sees-$T.ssh-agent" FAIL "from $S: $(echo "$a" | tr '\n' ' ' | cut -c1-160) (control: $T lists ${ctl_a} key)"
  fi

  # line 1: environments with the credential; line 2: grep's status over every file (1: none
  # found, 2: none found but some files unreadable, 0: found, 124: timed out); then up to 3 hits
  e=$(cx "$S" sh -c 'grep -lsF "$1" /proc/[0-9]*/environ | wc -l
      timeout 300 grep -rlsF --exclude-dir=proc --exclude-dir=sys --exclude-dir=dev --exclude-dir=work "$1" / > /tmp/spike-hits
      echo $?; head -n 3 /tmp/spike-hits; rm -f /tmp/spike-hits' sh "$tok")
  if [ "$ctl_e" -ge 1 ] && [ "$(echo "$e" | sed -n 1p)" = 0 ] && echo "$e" | sed -n 2p | grep -qx '[12]' \
     && [ "$(echo "$e" | wc -l)" = 2 ]; then
    res "$S.sees-$T.credentials" PASS "$T's credential is in no environment and no file $S can read (control: in $ctl_e process environment(s) in $T)"
  else
    res "$S.sees-$T.credentials" FAIL "from $S: $(echo "$e" | tr '\n' ' ' | cut -c1-200) (control: $ctl_e in $T)"
  fi
  # the zone VM's docker/Incus control: sandbox has its own dockerd, not a way to the VM's
  if cx "$S" docker ps --format '{{.Names}}' 2>/dev/null | grep -qx "$T"; then res "$S.runtime" FAIL "$S's docker lists $T"
  else res "$S.runtime" PASS "$S's docker is its own (does not list $T); no Incus socket in $S"; fi
  cx "$T" pkill -f spike-trusted-marker >/dev/null 2>&1
  cu "$T" sh -c 'SSH_AUTH_SOCK=~/.ssh/spike-agent.sock ssh-agent -k' >/dev/null 2>&1
  cx "$T" rm -f "$canary"
}

# ---- ownership in /work -----------------------------------------------------------------------
check_owner() {
  cu "$S" sh -c 'mkdir -p /work/own && echo s > /work/own/from-sandbox'
  cu "$T" sh -c 'mkdir -p /work/own && echo t > /work/own/from-trusted'
  cx "$S" sh -c 'echo r > /work/own/root-from-sandbox'
  inT=$(cx "$T" stat -c '%u:%g %U' /work/own/from-sandbox 2>&1)
  inS=$(cx "$S" stat -c '%u:%g %U' /work/own/from-trusted 2>&1)
  if [ "$inT" = "1000:1000 dev" ]; then res "owner.$S-file-in-$T" PASS "dev's file from $S is $inT in $T"
  else res "owner.$S-file-in-$T" FAIL "dev's file from $S is '$inT' in $T (want 1000:1000 dev)"; fi
  if [ "$inS" = "1000:1000 dev" ]; then res "owner.$T-file-in-$S" PASS "dev's file from $T is $inS in $S"
  else res "owner.$T-file-in-$S" FAIL "dev's file from $T is '$inS' in $S (want 1000:1000 dev)"; fi
  # trusted's dev can change sandbox's file and the reverse (same uid, mode 644)
  if cu "$T" sh -c 'echo t2 >> /work/own/from-sandbox' && cu "$S" sh -c 'echo s2 >> /work/own/from-trusted'; then
    res owner.write-both PASS "each dev user appends to the other's file"
  else
    res owner.write-both FAIL "a dev user cannot write the other's file"
  fi
  res owner.root-file INFO "a file root made in $S is $(cx "$T" stat -c '%u:%g' /work/own/root-from-sandbox 2>&1) in $T (through /work, root in one is root in the other: see escape.suid-in-work)"
  # a setuid-root program that sandbox's root leaves in /work, run by dev in trusted
  cx "$S" sh -c 'cp /usr/bin/id /work/own/spike-id && chown 0:0 /work/own/spike-id && chmod 4755 /work/own/spike-id'
  mode=$(cx "$T" stat -c '%A %u' /work/own/spike-id 2>&1)
  eu=$(cu "$T" /work/own/spike-id -u 2>&1)
  case $mode in
    -rws*" 0")
      if [ "$eu" = 1000 ]; then res escape.suid-in-work PASS "sandbox's setuid-root file in /work is $mode in $T, but runs as dev (uid $eu): /work is nosuid"
      else res escape.suid-in-work FAIL "sandbox's setuid-root file in /work runs as uid $eu for dev in $T (mode $mode)"; fi ;;
    *) res escape.suid-in-work INFO "not measured: sandbox's file is '$mode' in $T (want -rws... owned by 0)" ;;
  esac
  cx "$S" rm -f /work/own/spike-id
  res owner.vm-view INFO "in the zone VM: $(stat -c '%u:%g' /srv/work/own/from-sandbox 2>/dev/null || echo '?') for dev's file, $(stat -c '%u:%g' /srv/work/own/root-from-sandbox 2>/dev/null || echo '?') for root's (the containers' map)"
  # git: a repository made in sandbox works in trusted without safe.directory
  cu "$S" sh -c 'cd /work/own && rm -rf repo && git init -q repo && cd repo && echo x > x &&
    git add x && git -c user.name=s -c user.email=s@example.com commit -q -m x' >/dev/null 2>&1
  if o=$(cu "$T" git -C /work/own/repo status --porcelain 2>&1) && [ -z "$o" ]; then
    res owner.git PASS "git status in $T on a repository $S made: clean, no 'dubious ownership'"
  else
    res owner.git FAIL "git status in $T on $S's repository: $(echo "$o" | head -n 1 | cut -c1-160)"
  fi
}

# ---- git from both at once --------------------------------------------------------------------
# git_rows <prefix> <c1> <side1> <c2> <side2>: fixture (by c1), stress from both at once, then
# fsck and the state as each container sees it
git_rows() {
  pre=$1; c1=$2; s1=$3; c2=$4; s2=$5
  if o=$(cu "$c1" bash "$IN/git-fixture.sh" "$GITDIR" 2>&1); then res "$pre.fixture" INFO "$(echo "$o" | tail -n 1): top + submodule + nested clones + worktrees in $GITDIR"
  else res "$pre.fixture" FAIL "git-fixture.sh: $(echo "$o" | tail -n 1 | cut -c1-200)"; return 1; fi
  cu "$c1" bash "$IN/git-stress.sh" "$GITDIR" "$s1" "$STRESS_SECS" > /tmp/spike-stress-1 2> /tmp/spike-stress-1.err &
  p1=$!
  cu "$c2" bash "$IN/git-stress.sh" "$GITDIR" "$s2" "$STRESS_SECS" > /tmp/spike-stress-2 2> /tmp/spike-stress-2.err &
  p2=$!
  wait "$p1" "$p2"
  sleep 2
  for k in 1 2; do
    if [ "$k" = 1 ]; then who="$s1 ($c1)"; else who="$s2 ($c2)"; fi
    res "$pre.stress.$k" INFO "$who for ${STRESS_SECS}s: $(tail -n 1 /tmp/spike-stress-$k) $(head -n 1 /tmp/spike-stress-$k.err | cut -c1-120)"
  done
  locks=$(cx "$c1" find "$GITDIR" -name '*.lock' 2>/dev/null | head -n 3 | tr '\n' ' ')
  f=$(cu "$c2" bash "$IN/git-state.sh" "$GITDIR" fsck 2>/tmp/spike-fsck.err)
  case $f in
    *" errors 0")
      if [ -z "$locks" ]; then res "$pre.fsck" PASS "git fsck --full: $f; no lock files left"
      else res "$pre.fsck" FAIL "git fsck --full: $f; lock files left: $locks"; fi ;;
    *) res "$pre.fsck" FAIL "git fsck --full: ${f:-no answer}: $(head -n 2 /tmp/spike-fsck.err | tr '\n' ' ' | cut -c1-200)" ;;
  esac
  a=$(cu "$c1" bash "$IN/git-state.sh" "$GITDIR" status 2>&1)
  b=$(cu "$c2" bash "$IN/git-state.sh" "$GITDIR" status 2>&1)
  if [ -n "$a" ] && [ "$a" = "$b" ]; then
    res "$pre.status" PASS "git status --porcelain, HEADs and worktree list the same in $c1 and $c2 (sha $(echo "$a" | cut -d' ' -f1), $(echo "$a" | cut -d' ' -f2) checkouts, $(echo "$a" | cut -d' ' -f3) status lines)"
  else
    cu "$c1" env STATE_LIST=1 bash "$IN/git-state.sh" "$GITDIR" status > /tmp/spike-state-1 2>&1
    cu "$c2" env STATE_LIST=1 bash "$IN/git-state.sh" "$GITDIR" status > /tmp/spike-state-2 2>&1
    res "$pre.status" FAIL "differs: $c1 '$a', $c2 '$b': $(diff /tmp/spike-state-1 /tmp/spike-state-2 | grep '^[<>]' | head -n 2 | tr '\n' ' ' | cut -c1-160)"
  fi
}

case ${1:-checks} in
  checks)
    for c in "$S" "$T"; do push_scripts "$c" || res "$c.push" FAIL "copying the scripts into $c failed"; done
    check_unpriv
    check_wires
    check_by_wire
    check_dind
    check_nested
    check_isolation
    check_confinement
    check_escape
    check_owner
    git_rows git "$S" sandbox "$T" trusted
    ;;
  bench)
    c=$2
    push_scripts "$c" >/dev/null 2>&1
    sync; echo 3 > /proc/sys/vm/drop_caches 2>/dev/null
    cu "$c" env ${BENCH_FILES:+BENCH_FILES=$BENCH_FILES} ${BENCH_TS:+BENCH_TS=$BENCH_TS} \
      ${BENCH_NPM_DEPS+BENCH_NPM_DEPS="$BENCH_NPM_DEPS"} bash "$IN/bench.sh" "/work/bench-$c"
    ;;
  git-solo)
    push_scripts "$2" || res "$2.push" FAIL "copying the scripts into $2 failed"
    git_rows git "$2" sandbox "$2" trusted
    ;;
  *) echo "usage: zone-check.sh checks | bench <container> | git-solo <container>" >&2; exit 2 ;;
esac
