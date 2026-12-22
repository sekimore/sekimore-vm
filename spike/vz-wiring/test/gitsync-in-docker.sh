#!/bin/bash
# Docker stand-in for GITSYNC=1 (Issue #25), no VM and no Mac: two containers play the sandbox VM
# and the trusted VM, each runs the guest agent (as uid 1000) over `docker exec -i`, and two
# folders.py processes on this host keep a relay folder here in sync with both (the product's
# topology: sandbox VM <-> host <-> trusted VM). gitsync_check.py runs the trials and prints rows.
#   bash test/gitsync-in-docker.sh               plain and aware, both scenarios
#   GITSYNC_VARIANTS="plain" GITSYNC_TRIALS=20 GITSYNC_FIXTURE=small bash test/gitsync-in-docker.sh
# Knobs: GITSYNC_VARIANTS (plain aware), GITSYNC_SCENARIO (all | both | realistic | branches | worst),
# GITSYNC_TRIALS (10), GITSYNC_SECONDS (60), GITSYNC_ROUNDS (8), GITSYNC_FIXTURE (real | small),
# GITSYNC_OUT (a directory to keep the rows, the trials' records and the logs in), GITSYNC_ARGS
# (more gitsync_check.py arguments, e.g. --no-scale).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
img=spike-gitsync-test
c=spike-gitsync-$$
tmp=$(mktemp -d)
out=${GITSYNC_OUT:-$tmp/out}
mkdir -p "$out"
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  for s in sandbox trusted; do
    docker rm -f "$c-$s" >/dev/null 2>&1 || true
    docker volume rm "$c-$s" >/dev/null 2>&1 || true
  done
  chmod -R u+w "$tmp" 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT
py=${GITSYNC_PY:-$(command -v python3.9 || command -v python3)}

docker build -q -t "$img" - >/dev/null <<'DOCKERFILE'
FROM debian:trixie
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    python3 procps git ca-certificates >/dev/null && rm -rf /var/lib/apt/lists/*
DOCKERFILE
for s in sandbox trusted; do
  docker volume create "$c-$s" >/dev/null
  # the same /srv/work in both: worktrees' .git files hold absolute paths
  docker run -d --name "$c-$s" -v "$c-$s:/srv" -v "$kit/guest:/opt/spike:ro" "$img" sleep infinity >/dev/null
  docker exec "$c-$s" sh -c "useradd -u 1000 -m debian && mkdir -p /srv/work /srv/sync-trash && chown -R debian: /srv"
done
t=$(date +%s)
docker exec -u 1000 "$c-sandbox" sh -c "bash /opt/spike/sync/gitsync-fixture.sh /srv/work ${GITSYNC_FIXTURE:-real} && tar -C /srv/work -cf /srv/pristine.tar ." | tee "$out/fixture.txt"
docker exec "$c-sandbox" cat /srv/pristine.tar > "$tmp/pristine.tar"
docker exec -i -u 1000 "$c-trusted" sh -c "cat > /srv/pristine.tar" < "$tmp/pristine.tar"
echo "fixture built in $(( $(date +%s) - t ))s"
if [ "${GITSYNC_FIXTURE:-real}" = real ]; then
  clones="tools/a,tools/b,services/c,.local/d,.local/e,.cache/f,third_party/big"
  wts=".work/worktrees/w01,.work/worktrees/w17,.work/worktrees/w42"
else
  clones="tools/a,.local/d"; wts=".work/worktrees/w1,.work/worktrees/w2"
fi
agent="python3 /opt/spike/sync/sync.py agent --stdio --base /srv/work --trash /srv/sync-trash"
rc=0
for v in ${GITSYNC_VARIANTS:-plain aware}; do
  set +e
  "$py" "$kit/gitsync_check.py" --variant "$v" --scenario "${GITSYNC_SCENARIO:-all}" \
    --trials "${GITSYNC_TRIALS:-10}" --seconds "${GITSYNC_SECONDS:-60}" --rounds "${GITSYNC_ROUNDS:-8}" \
    --work "$tmp/w-$v" --host-pristine "$tmp/pristine.tar" --jsonl "$out/trials-$v.jsonl" \
    --sandbox-exec "docker exec -i -u 1000 $c-sandbox sh -c" --trusted-exec "docker exec -i -u 1000 $c-trusted sh -c" \
    --sandbox-connect "cmd:docker exec -i -u 1000 $c-sandbox $agent" \
    --trusted-connect "cmd:docker exec -i -u 1000 $c-trusted $agent" \
    --clones "$clones" --worktrees "$wts" ${GITSYNC_ARGS:-} 2> "$out/check-$v.log" | tee -a "$out/rows.txt"
  [ "${PIPESTATUS[0]}" = 0 ] || rc=1
  set -e
  cp "$tmp/w-$v"/folders-*.log "$out/" 2>/dev/null || true
done
echo "$(grep -c ' PASS ' "$out/rows.txt") PASS, $(grep -c ' FAIL ' "$out/rows.txt") FAIL, $(grep -c ' INFO ' "$out/rows.txt") INFO"
exit "$rc"
