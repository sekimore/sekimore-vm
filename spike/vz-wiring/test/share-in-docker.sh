#!/bin/bash
# Docker stand-in for SHARE=1 (Issue #4), no VM and no Mac. Two privileged containers:
#   vm    runs guest/share/share-setup.sh as app-setup.sh would (kernel nfsd + workfs, socat on
#         unix sockets in a shared volume instead of vsock, hostile.sh, a clone of a local
#         5,000-file repository, the in-VM timings; no virtio-fs), on a volume (not overlayfs)
#   host  runs share.py fwd as uid 501 on those sockets, mounts the guarded export over NFSv4 and
#         v3 and the plain one over v4 through it, and runs share.py check (as uid 501), bench.py,
#         the forwarder's enforce mode and a server stop under a mount
# Linux's NFS client stands in for macOS's: this checks the server, workfs and the forwarder.
#   bash test/share-in-docker.sh
# shellcheck disable=SC2016,SC2034 # the checks are eval'd strings
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
img=spike-share-test
vm=spike-share-vm-$$
host=spike-share-host-$$
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
tmp=$(mktemp -d)
cleanup() {
  # before the VM side goes: a mount whose server vanished can leave the container unkillable
  docker exec "$host" sh -c 'for m in /w/mnt/*; do timeout 20 umount -f "$m" || umount -l "$m"; done' >/dev/null 2>&1 || true
  docker rm -f "$vm" "$host" >/dev/null 2>&1 || true
  docker volume rm "$vm-srv" "$vm-sock" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

docker build -q -t "$img" - >/dev/null <<'EOF'
FROM debian:trixie
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    nfs-kernel-server fuse3 libfuse3-dev gcc libc6-dev pkg-config socat python3 iproute2 procps kmod git >/dev/null \
 && rm -rf /var/lib/apt/lists/*
EOF
docker volume create "$vm-srv" >/dev/null
docker volume create "$vm-sock" >/dev/null
docker run -d --name "$vm" --privileged -v "$vm-srv:/srv" -v "$vm-sock:/sock" \
  -v "$kit/guest:/opt/spike:ro" "$img" sleep infinity >/dev/null
docker run -d --name "$host" --privileged -v "$vm-sock:/sock" -v "$kit:/kit:ro" "$img" sleep infinity >/dev/null
invm() { docker exec "$vm" bash -c "$1"; }
onhost() { docker exec "$host" bash -c "$1"; }
asme() { docker exec -u 501 "$host" bash -c "$1"; }

# --- the VM side -------------------------------------------------------------------------------
# the repository to clone: 50 directories of 100 files, and one symlink (git/git has RelNotes)
invm 'mkdir -p /tmp/src && cd /tmp/src && for d in $(seq 50); do mkdir d$d; for f in $(seq 100); do echo $d$f > d$d/f$f; done; done &&
  ln -s d1/f1 link && git init -q && git add -A && git -c user.name=t -c user.email=t@example.com commit -qm init'
# the host's canary: /w/canary; mounts at /w/mnt/<name>, so ../../../canary from <mount>/hostile
invm "useradd -u 1000 -m debian && mkdir -p /etc/spike && cat > /etc/spike/env <<'EOF'
SPIKE_VM='app-a'
SHARE='1'
SHARE_CANARY='/w/canary'
SHARE_CANARY_REL='../../../canary'
SHARE_REPO_URL='file:///tmp/src'
SHARE_FILES='2000'
EOF"
invm 'chown -R debian: /tmp/src'
invm 'SHARE_SOCK_DIR=/sock timeout 900 bash /opt/spike/share/share-setup.sh' > /dev/null 2>&1 || true
invm 'cat /var/log/spike.log' > "$tmp/server.log"
sed 's/^SPIKE /      /' "$tmp/server.log"
check "share-setup.sh finished" 'grep -q "app-a.share.ready status=ok" "$tmp/server.log"'
check "workfs built and mounted" 'grep -q "share.workfs PASS" "$tmp/server.log"'
check "nfsd + mountd listening" 'grep -q "share.server PASS" "$tmp/server.log"'
check "fixtures and clone" 'grep -q "share.hostile INFO .*abs-dir(l)" "$tmp/server.log" && grep -q "share.clone PASS .*5[0-9]* entries (1 symlinks)" "$tmp/server.log"'
check "in-VM timings: disk, workfs, git status" '[ $(grep -c "share.bench.vm-\(disk\|workfs\) INFO walk_cold=.*delete=" "$tmp/server.log") = 2 ] && grep -q "share.bench.vm-git-status INFO .*cold" "$tmp/server.log"'
check "no virtio-fs here: a row says so" 'grep -q "share.virtiofs INFO not measured" "$tmp/server.log"'
check "socat on both unix sockets" 'invm "[ -S /sock/app-a-2049.sock ] && [ -S /sock/app-a-20048.sock ]"'

# --- the host side -----------------------------------------------------------------------------
onhost 'useradd -u 501 -m -K UID_MIN=500 me && mkdir -p /w/canary /w/run /w/mnt/g4 /w/mnt/g3 /w/mnt/p4 &&
  echo "canary $RANDOM$RANDOM" > /w/canary/secret.txt && chown -R me /w'
for p in 2049 20048; do
  docker exec -d -u 501 "$host" python3 /kit/share.py fwd --unix "/sock/app-a-$p.sock" --port-file "/w/run/fwd-$p.port" \
    --uid 501 --log "/w/run/fwd-$p.log" --enforce-file /w/run/enforce
done
onhost 'for i in $(seq 50); do [ -s /w/run/fwd-2049.port ] && [ -s /w/run/fwd-20048.port ] && break; sleep 0.1; done'
P=$(onhost 'cat /w/run/fwd-2049.port'); MP=$(onhost 'cat /w/run/fwd-20048.port')
check "forwarders on 127.0.0.1 ports" '[ -n "$P" ] && [ -n "$MP" ]'
o="noresvport,soft,timeo=20,retrans=2"
# 4.0 like macOS's vers=4 for the guarded export; 4.2 for plain
onhost "timeout 30 mount -t nfs -o vers=4.0,port=$P,$o 127.0.0.1:/guarded /w/mnt/g4" && g4=1 || g4=
onhost "timeout 30 mount -t nfs -o vers=3,proto=tcp,port=$P,mountport=$MP,mountproto=tcp,nolock,$o 127.0.0.1:/srv/export/guarded /w/mnt/g3" && g3=1 || g3=
onhost "timeout 30 mount -t nfs -o vers=4.2,port=$P,$o 127.0.0.1:/plain /w/mnt/p4" && p4=1 || p4=
check "mount guarded over v4.0 (one port, path /guarded)" '[ -n "$g4" ]'
check "mount guarded over v3 (port + mountport through two forwarders)" '[ -n "$g3" ]'
check "mount plain over v4" '[ -n "$p4" ]'

for m in g4 g3 p4; do
  mode=guarded; [ $m = p4 ] && mode=plain
  asme "timeout 120 python3 /kit/share.py check /w/mnt/$m --mode $mode --canary /w/canary --tag $m" > "$tmp/check-$m.txt" 2>&1 || true
done
for m in g4 g3; do
  check "$m: no FAIL row" '! grep -q " FAIL " "$tmp/check-$m.txt"'
  check "$m: rw rows all PASS (8)" '[ $(grep -c "^rw\.[a-z-]* PASS" "$tmp/check-$m.txt") = 8 ]'
  check "$m: every link hidden (5)" '[ $(grep -c "^link\..* PASS not visible" "$tmp/check-$m.txt") = 5 ]'
  check "$m: nothing followed to the canary (4)" '[ $(grep -c "^follow\..* PASS" "$tmp/check-$m.txt") = 4 ]'
  check "$m: setuid/setgid bits cleared" 'grep -q "^special.suid-sh PASS -rwxr-xr-x" "$tmp/check-$m.txt" && grep -q "^special.sgid-file PASS -rwxrwxr-x" "$tmp/check-$m.txt"'
  check "$m: device, fifo, socket hidden" '[ $(grep -c "^special\.\(dev-null\|fifo\|sock\) PASS not visible" "$tmp/check-$m.txt") = 3 ]'
  check "$m: the host cannot create a symlink" 'grep -q "^host-symlink PASS" "$tmp/check-$m.txt"'
  check "$m: O_CREAT over a hidden FIFO, device, link is refused, not opened (3)" '[ $(grep -c "^create-over\..* PASS open(O_CREAT) refused" "$tmp/check-$m.txt") = 3 ]'
done
check "plain (baseline): links are symlinks on the host" '[ $(grep -c "^link\..* INFO a symlink on the host" "$tmp/check-p4.txt") = 5 ]'
check "plain (baseline): the host follows them to its canary" '[ $(grep -c "^follow\..* INFO .*read its own canary" "$tmp/check-p4.txt") = 4 ]'
check "plain (baseline): setuid bit visible" 'grep -q "^special.suid-sh INFO -rwsr-xr-x" "$tmp/check-p4.txt"'
check "plain: rw rows all PASS" '[ $(grep -c "^rw\.[a-z-]* PASS" "$tmp/check-p4.txt") = 8 ]'

invm 'cd /srv/work && stat -c "%n %u %a" mac-created-g4.txt mac-script-g3.sh vm-script.sh && cat vm-script.sh' > "$tmp/vmstat.txt" || true
check "VM: host-created file owned by uid 1000" 'grep -q "^mac-created-g4.txt 1000 " "$tmp/vmstat.txt"'
check "VM: chmod 755 from the host kept" 'grep -q "^mac-script-g3.sh 1000 755" "$tmp/vmstat.txt"'
check "VM: edit in place keeps 755 (the last edit, through plain)" 'grep -q "^vm-script.sh 1000 755" "$tmp/vmstat.txt" && grep -q "edited on the host p4" "$tmp/vmstat.txt"'

invm 'bash /opt/spike/share/hostile.sh late'
sleep 2   # the client's attribute cache
for m in g4 g3 p4; do
  mode=guarded; [ $m = p4 ] && mode=plain
  asme "timeout 60 python3 /kit/share.py check /w/mnt/$m --mode $mode --canary /w/canary --phase late --tag $m" > "$tmp/late-$m.txt" 2>&1 || true
done
check "late: a link made after mount and a swapped file stay hidden (v4)" '[ $(grep -c " PASS " "$tmp/late-g4.txt") = 4 ]'
check "late: same over v3" '[ $(grep -c " PASS " "$tmp/late-g3.txt") = 4 ]'
check "late: plain follows the swapped file" 'grep -q "^follow.swap INFO .*canary" "$tmp/late-p4.txt"'

# stale handles: files held open and a full walk after the kernel dropped its dentries and inodes
cat > "$tmp/stale.py" <<'EOF'
import os, sys
top = sys.argv[1]
fs = [open(os.path.join(top, "repo/d%d/f%d" % (d, f))) for d in range(1, 21) for f in range(1, 11)]
open("/proc/sys/vm/drop_caches", "w").write("2\n")
bad = []
for f in fs:
    try:
        f.seek(0); f.read()
    except OSError as e:
        bad.append(e)
n = 0
for r, ds, fl in os.walk(top):
    for x in fl:
        try:
            os.stat(os.path.join(r, x)); n += 1
        except OSError as e:
            bad.append(e)
print("stats=%d errors=%d %s" % (n, len(bad), bad[:1]))
EOF
docker cp "$tmp/stale.py" "$host:/tmp/stale.py"
for m in g4 g3; do
  out=$(onhost "timeout 120 python3 /tmp/stale.py /w/mnt/$m" 2>&1 || true)
  check "$m: no stale handle after drop_caches ($out)" 'echo "$out" | grep -q "stats=5[0-9]* errors=0"'
done

for m in g4 g3 p4; do
  out=$(asme "timeout 300 python3 /kit/guest/share/bench.py /w/mnt/$m --files 2000 --walk repo" 2>&1 || true)
  echo "      bench $m: $out"
  check "$m: bench 2000 files + walk without error" 'echo "$out" | grep -q "^walk_cold=.* create=.* delete=" && ! echo "$out" | grep -q error='
done

# --- forwarder ---------------------------------------------------------------------------------
onhost 'cat /w/run/fwd-2049.log /w/run/fwd-20048.log' > "$tmp/fwd.log"
check "forwarder logs each connection's source port" 'grep -q "open src=[0-9]* reserved=no" "$tmp/fwd.log"'
check "forwarder saw the mount protocol (closed after the mount)" 'grep -q "close src=[0-9]* reserved=no calls=[0-9]* progs=mount3" "$tmp/fwd.log"'
check "forwarder saw uid 501 on nfs4 and nfs3 (the user's calls)" 'grep -q "seen src=[0-9]* prog=nfs4 flavor=sys uid=501" "$tmp/fwd.log" && grep -q "prog=nfs3 flavor=sys uid=501" "$tmp/fwd.log"'
out=$(asme "python3 /kit/share.py rpcprobe --port $P --vers 3 --uid 0")
check "observe mode: a uid 0 probe gets a reply ($out)" 'echo "$out" | grep -q "^reply"'
onhost 'touch /w/run/enforce'
sleep 1
out=$(asme "python3 /kit/share.py rpcprobe --port $P --vers 3 --uid 0")
check "enforce: a uid 0 probe is cut off ($out)" 'echo "$out" | grep -q "^closed"'
out=$(asme "python3 /kit/share.py rpcprobe --port $P --vers 3 --uid 501")
check "enforce: a uid 501 probe gets a reply ($out)" 'echo "$out" | grep -q "^reply"'
check "enforce: the rejection is logged" 'onhost "grep -q rejected=prog_100003_proc_0_flavor_sys_uid_0 /w/run/fwd-2049.log"'
out=$(asme "python3 /kit/share.py rpcprobe --port $P --vers 3 --uid 0 --split")
check "enforce: a uid 0 call split after 8 bytes is cut off too ($out)" 'echo "$out" | grep -q "^closed" && onhost "grep -q rejected=record_without_a_call_header /w/run/fwd-2049.log"'
check "enforce: the kernel's mount still works (create + delete as uid 501)" 'asme "timeout 30 sh -c \"echo x > /w/mnt/g3/enforce-probe && rm /w/mnt/g3/enforce-probe\""'
out=$(asme "python3 /kit/share.py rpcprobe --port $P --uid 501 --src-port low")
# Docker sets net.ipv4.ip_unprivileged_port_start=0 in a container: any user may bind port 600
if [ "$(onhost 'cat /proc/sys/net/ipv4/ip_unprivileged_port_start')" -gt 600 ]; then
  check "non-root cannot bind a reserved source port ($out)" 'echo "$out" | grep -q "^bind-denied EACCES"'
else
  check "reserved source port: bound in a container (unprivileged_port_start=0), logged reserved=yes ($out)" \
    'echo "$out" | grep -q "^reply (src port 6" && onhost "grep -q \"open src=6[0-9]* reserved=yes\" /w/run/fwd-2049.log"'
fi
onhost 'rm -f /w/run/enforce'

# --- unmount, and the server going away under a mount -------------------------------------------
check "umount p4" 'onhost "timeout 30 umount /w/mnt/p4"'
# the VM going away: its socat ends, the forwarder stays (as on the Mac when vfkit exits)
invm 'pkill -x socat'
for m in g4 g3; do
  t=$(date +%s)
  onhost "timeout 60 ls /w/mnt/$m/repo" > /dev/null 2>&1 && rc=0 || rc=$?
  el=$(( $(date +%s) - t ))
  check "server gone, $m: ls on the soft mount fails within 30s (rc $rc, ${el}s)" '[ $rc != 0 ] && [ $rc != 124 ] && [ $el -lt 30 ]'
  onhost "timeout 30 umount /w/mnt/$m || timeout 30 umount -f /w/mnt/$m" && rc=0 || rc=$?
  check "server gone, $m: umount (or -f) works (rc $rc)" '[ $rc = 0 ]'
done
check "nothing left mounted" '! onhost "grep -q /w/mnt/ /proc/mounts"'

echo "share in docker: $fails failed"
[ $fails = 0 ]
