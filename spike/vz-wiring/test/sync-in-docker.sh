#!/bin/bash
# Docker stand-in for SYNC=1 (Issue #14), no VM and no Mac: a container plays the VM (its root
# makes the hostile fixtures: links, a device node, a FIFO, a socket, setuid), the agent runs in
# it as uid 1000 and talks to folders.py on this host over `docker exec -i` (stdin/stdout instead of
# vsock). sync_check.py, the same checks run.sh runs on the Mac, under Python 3.9 when there is one.
#   bash test/sync-in-docker.sh       (SYNC_PY=python3.x to pick the host's python)
# The cut checks: `docker pause` freezes the VM side, `pkill -9` kills the agent.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
img=spike-sync-test
c=spike-sync-vm-$$
tmp=$(mktemp -d)
W=$tmp/work
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  docker unpause "$c" >/dev/null 2>&1 || true
  docker rm -f "$c" >/dev/null 2>&1 || true
  docker volume rm "$c-srv" >/dev/null 2>&1 || true
  chmod -R u+w "$tmp" 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT
py=${SYNC_PY:-$(command -v python3.9 || command -v python3)}

docker build -q -t "$img" - >/dev/null <<'DOCKERFILE'
FROM debian:trixie
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    python3 procps >/dev/null && rm -rf /var/lib/apt/lists/*
DOCKERFILE
docker volume create "$c-srv" >/dev/null
docker run -d --name "$c" -v "$c-srv:/srv" -v "$kit/guest:/opt/spike:ro" "$img" sleep infinity >/dev/null
mkdir -p "$W/sync-canary"
# the VM's work folder: a 5,000-file "checkout" with .git, node_modules and links (git/git has
# some), and the hostile fixtures
# (the host folder is $W/sync/app-a, so the canary is ../../../sync-canary from its hostile/)
docker exec "$c" bash -c "useradd -u 1000 -m debian && mkdir -p /srv/work/repo /srv/sync-trash && cd /srv/work/repo &&
  for d in \$(seq 50); do mkdir d\$d; for f in \$(seq 100); do echo \$d.\$f > d\$d/f\$f.c; done; done &&
  chmod 755 d1/f1.c && ln -s d1/f1.c link-file && ln -s d2 link-dir && ln -s nowhere d3/link-dangling && mkdir -p .git/objects node_modules/pkg && echo obj > .git/objects/x && echo 'module.exports=1' > node_modules/pkg/index.js &&
  chown -R debian: /srv/work /srv/sync-trash && mkdir -p /etc/spike &&
  printf '%s\n' \"SYNC_CANARY='$W/sync-canary'\" \"SYNC_CANARY_REL='../../../sync-canary'\" > /etc/spike/env &&
  bash /opt/spike/share/hostile.sh setup"
echo "host python: $("$py" --version 2>&1)"
set +e
"$py" "$kit/sync_check.py" --work "$W" --vm app-a \
  --connect "cmd:docker exec -i -u 1000 $c python3 /opt/spike/sync/sync.py agent --stdio --base /srv/work --trash /srv/sync-trash" \
  --vm-exec "docker exec -u 1000 $c sh -c" --vm-root-exec "docker exec $c sh -c" --no-quote-root \
  --freeze "docker pause $c" --thaw "docker unpause $c" --kill-agent "docker exec $c pkill -9 -f 'sync.py agent'" \
  --evil "docker exec -i $c python3 /opt/spike/sync/evil.py --stdio" \
  --idle "${SYNC_IDLE:-15}" "$@" | tee "$tmp/rows.txt"
rc=${PIPESTATUS[0]}
set -e
echo "$(grep -c ' PASS ' "$tmp/rows.txt") PASS, $(grep -c ' FAIL ' "$tmp/rows.txt") FAIL, $(grep -c ' INFO ' "$tmp/rows.txt") INFO"
if [ "$rc" != 0 ]; then echo "--- folders.log (last 40)"; tail -n 40 "$W/sync-state/folders.log"; fi
exit "$rc"
