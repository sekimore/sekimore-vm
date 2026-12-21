#!/bin/bash
# Docker stand-in for HUMAN=1 (Issue #9), no VM and no Mac. The checker's fixtures and the
# approval's unit checks, then human_check.py (the rows run.sh shows) with three containers:
# the agent VM (a plain Debian container holding the definition), the build VM and the human VM
# (docker:dind each, with the host's debian:trixie loaded: no pulls, no network rows).
#   bash test/human-in-docker.sh      (HUMAN_PY=python3.x to pick the host's python)
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
c=spike-human-$$
tmp=$(mktemp -d)
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  docker rm -f "$c-agent" "$c-build" "$c-human" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
py=${HUMAN_PY:-$(command -v python3.9 || command -v python3)}
echo "host python: $("$py" --version 2>&1)"
fails=0

"$py" "$kit/test/defcheck_test.py" || fails=$((fails + 1))
"$py" "$kit/test/human_test.py" || fails=$((fails + 1))

docker run -d --name "$c-agent" debian:trixie sleep infinity >/dev/null
for r in build human; do
  docker run -d --privileged --name "$c-$r" docker:dind >/dev/null
done
for r in build human; do
  for _ in $(seq 60); do docker exec "$c-$r" docker info >/dev/null 2>&1 && break; sleep 1; done
  docker save debian:trixie | docker exec -i "$c-$r" docker load >/dev/null
done

set +e
# the VMs' docker.io has no buildx: the legacy builder, as there
"$py" "$kit/human_check.py" --store "$tmp/store" --no-pull --auto-approve \
  --agent-exec "docker exec -i $c-agent sh -c" \
  --build-exec "docker exec -i -e DOCKER_BUILDKIT=0 $c-build sh -c" \
  --human-exec "docker exec -i $c-human sh -c" \
  --build-where "build container" --human-where "human container" | tee "$tmp/rows.txt"
rc=${PIPESTATUS[0]}
set -e
echo "$(grep -c ' PASS ' "$tmp/rows.txt") PASS, $(grep -c ' FAIL ' "$tmp/rows.txt") FAIL, $(grep -c ' INFO ' "$tmp/rows.txt") INFO"
[ "$rc" = 0 ] || { fails=$((fails + 1)); tail -n 20 "$tmp"/store/build-*.log 2>/dev/null; }
# what the person saw for the refused change
sed -n '/^Rules:/,/^Summary/p' "$tmp/store/review-v3.txt"
grep -c "" "$tmp/store/approvals.jsonl" | sed 's/^/approvals recorded: /'
echo "human-in-docker: $fails failed"
[ "$fails" = 0 ]
