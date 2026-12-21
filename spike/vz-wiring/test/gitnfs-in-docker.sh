#!/bin/bash
# Docker stand-in for one shared work folder over NFS (Issue #25), no VM and no Mac. Three containers:
#   sandbox  (privileged) the fixture at /srv/work on a volume (not overlayfs), kernel nfsd exporting
#            it, the inotify watcher for the trusted side's fsmonitor hook
#   trusted  (privileged) mounts the sandbox's folder at the same path /srv/work (levers), or at
#            /mnt/sbx with its own working trees at /srv/work (hybrid); its own volume for local disk
#   hub      a bare repository behind git daemon (the bare-repo variant)
# gitnfs_check.py drives them and prints rows; timings by guest/sync/gitshare-bench.py inside.
# NFS numbers are indicative only: same kernel, no gateway VM, no vz; the Mac decides.
#   bash test/gitnfs-in-docker.sh
#   GITNFS_FIXTURE=small GITNFS_RUNS=3 GITNFS_ARGS="--phases levers --only nfs-default" bash test/gitnfs-in-docker.sh
# Knobs: GITNFS_FIXTURE (real | small), GITNFS_RUNS (5), GITNFS_ARGS (extra gitnfs_check.py
# options: --phases, --only, --rounds, --pingpong, --vis-runs), GITNFS_OUT (keep rows and table.md).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
img=spike-gitnfs-test
c=spike-gitnfs-$$
tmp=$(mktemp -d)
out=${GITNFS_OUT:-$tmp/out}
mkdir -p "$out"
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  # the trusted side first, while the server is up: a process in a call on a hard mount whose
  # server is gone hangs in the kernel and keeps its container from being removed
  docker exec "$c-trusted" sh -c 'pkill -9 -f "gitshare-bench|git |tar |find |cp "; sleep 1
    grep " nfs4 \| /srv/work/" /proc/mounts | cut -d" " -f2 | sort -r | while read -r m; do umount -f "$m" || umount -l "$m"; done' >/dev/null 2>&1 || true
  docker exec "$c-sandbox" sh -c 'echo 1 > /proc/sys/fs/leases-enable' >/dev/null 2>&1 || true
  for s in trusted hub sandbox; do
    docker rm -f "$c-$s" >/dev/null 2>&1 || true
    docker volume rm "$c-$s" >/dev/null 2>&1 || true
  done
  docker network rm "$c-net" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
trap "exit 143" TERM INT
py=${GITNFS_PY:-$(command -v python3.9 || command -v python3)}

docker build -q -t "$img" - >/dev/null <<'DOCKERFILE'
FROM debian:trixie
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    nfs-kernel-server nfs-common git python3 procps rsync kmod iproute2 util-linux >/dev/null \
 && rm -rf /var/lib/apt/lists/*
DOCKERFILE
docker network create "$c-net" >/dev/null
for s in sandbox trusted hub; do
  priv=--privileged; [ $s = hub ] && priv=
  docker volume create "$c-$s" >/dev/null
  # shellcheck disable=SC2086
  docker run -d --name "$c-$s" --hostname "$s" --network "$c-net" $priv -v "$c-$s:/srv" \
    -v "$kit/guest:/opt/spike:ro" "$img" sleep infinity >/dev/null
  docker exec "$c-$s" sh -c "useradd -u 1000 -m debian && mkdir -p /srv/work /srv/local/gen/node_modules /srv/local/gen/target /srv/hub &&
    chown -R debian: /srv && printf '[user]\n name = person\n email = person@example.com\n[gc]\n auto = 0\n[maintenance]\n auto = false\n[protocol \"file\"]\n allow = always\n[advice]\n detachedHead = false\n' > /home/debian/.gitconfig &&
    chown debian: /home/debian/.gitconfig"
done

# nfsd in the sandbox: v4.2, the shortest grace period (a fresh server refuses opens during it)
docker exec "$c-sandbox" bash -c 'echo "/srv/work *(rw,insecure,no_subtree_check,all_squash,anonuid=1000,anongid=1000,fsid=0)" > /etc/exports &&
  mkdir -p /etc/nfs.conf.d && printf "[nfsd]\nvers3=n\ngrace-time=10\nlease-time=15\nthreads=16\n" > /etc/nfs.conf.d/gitnfs.conf &&
  mount -t nfsd nfsd /proc/fs/nfsd && rpcbind -w && exportfs -ra && rpc.mountd && rpc.nfsd' >/dev/null
nfs_up=$(date +%s)

t=$(date +%s)
docker exec -u 1000 "$c-sandbox" bash /opt/spike/sync/gitsync-fixture.sh /srv/work "${GITNFS_FIXTURE:-real}" | tee "$out/fixture.txt"
docker exec "$c-sandbox" python3 /opt/spike/sync/gitshare-bench.py prepare /srv/work >/dev/null
for s in sandbox trusted; do
  docker exec -u 1000 "$c-$s" python3 /opt/spike/sync/gitshare-bench.py mktar /srv/local/npm.tar >/dev/null
done
docker exec "$c-trusted" sh -c "mkdir -p /opt/gitnfs && python3 /opt/spike/sync/gitshare-bench.py write-hook /opt/gitnfs/fsmon-hook $c-sandbox 7999 >/dev/null"
docker exec -d "$c-sandbox" sh -c 'python3 /opt/spike/sync/gitshare-bench.py watcher /srv/work > /tmp/watcher.log 2>&1'
echo "fixture built and prepared in $(( $(date +%s) - t ))s"
while [ $(( $(date +%s) - nfs_up )) -lt 12 ]; do sleep 1; done
wt=.work/worktrees/w01; [ "${GITNFS_FIXTURE:-real}" = small ] && wt=.work/worktrees/w1
set +e
# shellcheck disable=SC2086
"$py" "$kit/gitnfs_check.py" --sandbox "$c-sandbox" --trusted "$c-trusted" --hub "$c-hub" --worktree "$wt" \
  --runs "${GITNFS_RUNS:-5}" --out "$out" ${GITNFS_ARGS:-} 2> "$out/check.log"
rc=$?
set -e
docker exec "$c-sandbox" cat /tmp/watcher.log > "$out/watcher.log" 2>/dev/null || true
echo "--- table"
cat "$out/table.md"
echo "$(grep -c ' PASS ' "$out/rows.txt") PASS, $(grep -c ' FAIL ' "$out/rows.txt") FAIL, $(grep -c ' INFO ' "$out/rows.txt") INFO"
[ "$rc" = 0 ] || tail -n 20 "$out/check.log"
exit "$rc"
