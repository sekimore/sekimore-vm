#!/bin/bash
# Linux check of ONEVM=1's zone-lib.sh and zone-check.sh without VMs and without Incus (which
# needs a domain cgroup to start containers; Docker Desktop's is threaded). A privileged Debian
# container with its own dockerd plays the zone VM; two privileged containers inside it play
# sandbox and trusted (each with its own dockerd and sshd, /srv/work at /work); veth pairs with
# the wires' MACs play the zone VM's two NICs, their other ends in two network namespaces with the
# gateways' addresses. zone-check.sh then runs unchanged with ZONE_RUNTIME=docker.
# What this cannot show (the zone VM run does): unprivileged containers (these are privileged, so
# <c>.unprivileged and nested.<c>.inside must FAIL here: the checks catch it), the gateway rows
# (no sekimore-gw: ZONE_WIRING=0, no TRUSTED_ONLY), Incus itself, npm over the network.
#   bash test/onevm-in-docker.sh [clean]
# shellcheck disable=SC2016 # the checks are eval'd strings
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
VM=spike-onevm-vm
cleanup() { docker rm -f "$VM" >/dev/null 2>&1; docker volume rm spike-onevm-vm-docker >/dev/null 2>&1; }
cleanup; [ "${1:-}" = clean ] && exit 0
die() { echo "onevm-in-docker: $*" >&2; exit 1; }
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

ctx=$(mktemp -d); trap 'rm -rf "$ctx"' EXIT
# the containers' stand-in: what zone-setup.sh's mmdebstrap puts in the image, plus an entry that
# starts dockerd and sshd (no systemd here)
cat > "$ctx/Dockerfile" <<'EOF'
FROM debian:trixie
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      iproute2 iputils-ping netcat-openbsd curl ca-certificates bind9-dnsutils procps psmisc socat inotify-tools git docker.io docker-cli \
      openssh-server openssh-client sudo nodejs npm util-linux jq \
 && rm -rf /var/lib/apt/lists/* && useradd -m -u 1000 -U -s /bin/bash -G docker dev && mkdir -p /run/sshd
COPY entry.sh /usr/local/bin/entry
ENTRYPOINT ["/usr/local/bin/entry"]
EOF
cat > "$ctx/entry.sh" <<'EOF'
#!/bin/sh
if [ -f /sys/fs/cgroup/cgroup.controllers ]; then
  mkdir -p /sys/fs/cgroup/init
  xargs -rn1 < /sys/fs/cgroup/cgroup.procs > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null || :
  sed -e 's/ / +/g' -e 's/^/+/' < /sys/fs/cgroup/cgroup.controllers > /sys/fs/cgroup/cgroup.subtree_control 2>/dev/null || :
fi
dockerd --bip 172.30.0.1/24 --default-address-pool base=172.29.0.0/16,size=24 > /var/log/dockerd.log 2>&1 &
/usr/sbin/sshd
exec sleep infinity
EOF
chmod 755 "$ctx/entry.sh"
docker build -q -t spike-onevm-c "$ctx" >/dev/null || die "build spike-onevm-c"
docker image inspect alpine:3.20 >/dev/null 2>&1 || docker pull -q alpine:3.20 >/dev/null || die "alpine:3.20"

docker run -d --name "$VM" --hostname spike-zone --privileged -v spike-onevm-vm-docker:/var/lib/docker spike-onevm-c >/dev/null || die "run $VM"
for _ in $(seq 60); do docker exec "$VM" docker info >/dev/null 2>&1 && break; sleep 1; done
docker save spike-onevm-c | docker exec -i "$VM" docker load -q >/dev/null || die "loading spike-onevm-c"
docker exec "$VM" mkdir -p /opt/spike/onevm /etc/spike /srv/work /var/lib/spike-vm-canary
docker cp "$here/guest/common.sh" "$VM:/opt/spike/common.sh"
docker cp "$here/../wiring/wiring-test.sh" "$VM:/opt/spike/wiring-test.sh"
for f in zone-lib.sh zone-check.sh git-fixture.sh git-stress.sh git-state.sh bench.sh; do
  docker cp "$here/guest/onevm/$f" "$VM:/opt/spike/onevm/$f"
done
docker exec -i "$VM" sh -c 'cat > /etc/spike/env' <<'EOF'
SPIKE_VM='zone'
ZONE_CONTAINERS='sandbox,02:5e:c0:00:01:02,1 trusted,02:5e:c0:00:02:02,2'
ALL_WIRES='1 2 3'
HOSTS='192.0.2.1'
MAC_LISTEN_PORT='18080'
ALLOWED='pypi.org'
DENIED='cloud.debian.org'
TRUSTED_ONLY=''
NESTED_IMAGE='alpine:3.20'
STRESS_SECS='20'
ZONE_HOG='0'
ZONE_WIRING='0'
ZONE_RUNTIME='docker'
EOF

# the wires: the zone VM's NIC (the app MAC) and the gateway's end in its own namespace
docker exec "$VM" sh -ec '
for x in 1 2; do
  ip netns add gw-$x
  ip link add wire$x address 02:5e:c0:00:0$x:02 type veth peer name lan0 netns gw-$x
  ip -n gw-$x addr add 10.100.$x.1/24 dev lan0; ip -n gw-$x link set lan0 up; ip -n gw-$x link set lo up
done' || die "wires"
# the containers, as zone-setup.sh makes them (here with docker run): no network but the wire,
# /srv/work at /work owned by dev, a pids limit (Incus: limits.processes), no --hostname (the
# checks must not depend on it: Incus's image has the build VM's /etc/hostname)
docker exec "$VM" chown 1000:1000 /srv/work
for cn in sandbox:1 trusted:2; do
  c=${cn%%:*}; n=${cn#*:}
  docker exec "$VM" docker run -d --name "$c" --init --privileged --network none --pids-limit 1500 \
    -v /srv/work:/work spike-onevm-c >/dev/null || die "run $c"
  docker exec "$VM" sh -ec "p=\$(docker inspect -f '{{.State.Pid}}' $c); ip link set wire$n netns \$p
    nsenter -t \$p -n ip link set wire$n name eth0" || die "moving wire$n into $c"
  docker exec "$VM" bash -c ". /opt/spike/common.sh; . /etc/spike/env; . /opt/spike/onevm/zone-lib.sh; wire_up $c $n && work_nosuid $c && mark $c" || die "wire_up / work_nosuid / mark $c"
  for _ in $(seq 60); do docker exec "$VM" docker exec "$c" docker info >/dev/null 2>&1 && break; sleep 1; done
  docker save alpine:3.20 | docker exec -i "$VM" docker exec -i "$c" docker load -q >/dev/null || die "alpine into $c"
done

docker exec "$VM" sh -c 'rm -f /var/log/spike.log; bash /opt/spike/onevm/zone-check.sh checks' > /dev/null 2>&1
docker exec "$VM" cat /var/log/spike.log | sed 's/^SPIKE RESULT //' > "$ctx/rows"
cat "$ctx/rows"
row() { grep -Eq "^zones?\.$1 $2 " "$ctx/rows"; }
echo
check "wire_up: one NIC each, its gateway reachable" 'row sandbox.wire PASS && row trusted.wire PASS && row sandbox.wire.gw PASS && row trusted.wire.gw PASS'
check "the zone VM keeps neither NIC" 'row vm.no-wire PASS'
check "sandbox cannot reach the trusted wire (control: trusted reaches its own sshd)" 'row trusted.sshd PASS && row sandbox.to-trusted-wire PASS'
check "privileged stand-ins are caught" 'row sandbox.unprivileged FAIL && row trusted.unprivileged FAIL && row nested.sandbox.inside FAIL && row sandbox.confined FAIL && row escape.proc-sys FAIL'
check "identity maps are caught: overlapping, and sandbox's root could write trusted's /etc" 'row idmap FAIL && row escape.uid-to-trusted-rootfs FAIL'
check "docker in both, nested containers" 'row sandbox.dind.run PASS && row trusted.dind.run PASS && row nested.processes PASS'
check "a --privileged nested container of sandbox: its pid ns and / are sandbox's" 'row nested.sandbox.pid-host PASS && row nested.sandbox.root-mount PASS'
check "sandbox does not see trusted's processes, files, ssh-agent, credentials" 'row sandbox.sees-trusted.processes PASS && row sandbox.sees-trusted.files PASS && row sandbox.sees-trusted.ssh-agent PASS && row sandbox.sees-trusted.credentials PASS && row sandbox.runtime PASS'
check "no Incus API, no storage paths, no other NIC, own mount namespace" 'row sandbox.incus-api PASS && row escape.paths PASS && row escape.nic PASS && row escape.mounts PASS'
check "a setuid-root file from sandbox's root runs as dev in trusted (/work nosuid)" 'row escape.suid-in-work PASS'
check "no hog here (the stand-in's dockerd gets no memory controller)" 'row escape.hog INFO'
check "the vsock listen probe sees a listener (a privileged stand-in can listen: its control)" 'row escape.vsock.listen FAIL'
check "the same probe from nested containers (--privileged, seccomp=unconfined, host namespaces) runs and sees the listener too" 'row escape.vsock.nested.privileged FAIL && row escape.vsock.nested.unconfined FAIL && row escape.vsock.nested.hostns FAIL'
check "a process flood in sandbox stops at its pids limit (--pids-limit here), trusted still forks" 'row escape.pids PASS'
check "the flood is cleaned up from the zone VM" 'row escape.pids.cleanup PASS'
check "/work is 1000:1000 and nosuid,nodev in both" 'row sandbox.work.owner PASS && row trusted.work.owner PASS && row sandbox.work.nosuid PASS && row trusted.work.nosuid PASS'
check "trusted's inotify sees sandbox's writes; sandbox's mounts under /work stay its own" 'row work.inotify PASS && row escape.work-mount PASS'
check "content trusted runs from /work is INFO (decided)" 'row work.exec-content INFO'
check "git: kill -9 of sandbox's git mid-stress (some killed), then fsck clean and the same status" 'grep -Eq "^zones\.git\.kill INFO kill -9 of [1-9][0-9]* git" "$ctx/rows" && row git.kill.fsck PASS && row git.kill.status PASS'
check "git: a stale lock fails trusted cleanly; root files from a nested container; fsync storm" 'row git.stale-lock PASS && row git.nested-root-files PASS && row git.fsync-storm PASS'
check "no stop condition (git) in the stand-in" 'row stop-conditions PASS'
check "stand-in: restarts and kernel probes need Incus (INFO)" 'row restart INFO && row escape.kernel INFO'
check "ownership both ways, git without safe.directory" 'row owner.sandbox-file-in-trusted PASS && row owner.trusted-file-in-sandbox PASS && row owner.write-both PASS && row owner.git PASS'
check "git from both at once: fsck clean, same status in both" 'row git.fixture INFO && row git.stress.1 INFO && row git.stress.2 INFO && row git.fsck PASS && row git.status PASS'
check "the gateway rows are skipped, not passed" 'row wiring INFO && row gw.by-wire INFO'

b=$(docker exec "$VM" env BENCH_FILES=2000 BENCH_TS=20 BENCH_NPM_DEPS= bash /opt/spike/onevm/zone-check.sh bench sandbox 2>&1)
echo "$b"
check "bench in a container: create, git-status, wt-add timed; npm skipped without packages" \
  'echo "$b" | grep -Eq "^bench.create [0-9.]+$" && echo "$b" | grep -Eq "^bench.git-status [0-9.]+$" && echo "$b" | grep -Eq "^bench.wt-add [0-9.]+$" && echo "$b" | grep -q "^bench.npm-install none no packages"'
check "bench ran as dev on /work" '[ "$(docker exec "$VM" stat -c %u /srv/work/bench-sandbox/repo)" = 1000 ]'
[ "${KEEP:-0}" = 1 ] || cleanup
echo "onevm-in-docker: $fails failed"
[ $fails = 0 ]
