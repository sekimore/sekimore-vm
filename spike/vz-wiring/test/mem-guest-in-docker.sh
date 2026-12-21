#!/bin/bash
# Linux check of guest/mem-guest.sh (MEM=1, Issue #8) without a VM: runs each command as root in
# a privileged debian:trixie container (the guests' release) and checks its output's shape;
# the balloon's feature bits come from a fixture shaped like sysfs.
#   bash test/mem-guest-in-docker.sh      (IMAGE=debian:trixie, must be local)
# shellcheck disable=SC2016,SC2034 # the checks are eval'd strings
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
IMAGE=${IMAGE:-debian:trixie}
docker image inspect "$IMAGE" >/dev/null 2>&1 || { echo "no local $IMAGE (docker pull $IMAGE)"; exit 1; }
name=spike-mem-guest-test-$$
trap 'docker rm -f "$name" >/dev/null 2>&1' EXIT
docker run -d --name "$name" --privileged -v "$kit/guest:/g:ro" "$IMAGE" sleep infinity >/dev/null
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
g() { docker exec "$name" bash /g/mem-guest.sh "$@" 2>&1; }

# a balloon device (virtio id 5) that negotiated MUST_TELL_HOST and REPORTING (bits 0 and 5)
docker exec "$name" sh -c 'mkdir -p /fx/virtio0 /fx/virtio1 /fx/drivers/virtio_balloon && echo 0x0001 > /fx/virtio0/device &&
  echo 0x0005 > /fx/virtio1/device && echo 1000010000000000000000000000000000000000000000000000000000000000 > /fx/virtio1/features &&
  ln -s /fx/drivers/virtio_balloon /fx/virtio1/driver'
info=$(docker exec -e MEM_VIRTIO_DEVICES=/fx "$name" bash /g/mem-guest.sh info 2>&1)
while IFS= read -r l; do echo "  | $l"; done <<< "$info"
check "info: kernel, config, balloon, page_reporting_order, swap lines" \
  '(for k in kernel config balloon page_reporting_order swap; do echo "$info" | grep -q "^$k: " || exit 1; done)'
check "info: features decoded from bit 0" \
  'echo "$info" | grep -q "^balloon: virtio1 driver virtio_balloon; negotiated: MUST_TELL_HOST REPORTING; not: STATS_VQ DEFLATE_ON_OOM FREE_PAGE_HINT PAGE_POISON$"'
none=$(docker exec -e MEM_VIRTIO_DEVICES=/nonexistent "$name" bash /g/mem-guest.sh info 2>&1)
check "info: no balloon device" 'echo "$none" | grep -q "^balloon: no virtio balloon device$"'
st=$(g state)
echo "  | $st"
check "state: one line, MiB fields mem.sh reads (total, available)" \
  'echo "$st" | grep -Eq "^total [0-9]+, free [0-9]+, cache [0-9]+, available [0-9]+, anon [0-9]+, swap used -?[0-9]+ MiB"'
# mem.sh's own parser of that line
mem_field() { (W=/nonexistent R=/nonexistent HERE=$kit PY=python3; . "$kit/mem.sh"; mem_field "$1"); }
check "state: mem.sh's parse of total, available and balloon" \
  '[ "$(echo "$st" | mem_field total)" -gt 0 ] && [ "$(echo "$st" | mem_field available)" -gt 0 ] && [ "$(echo "$st" | mem_field balloon)" -ge 0 ] && [ -z "$(echo "$st" | mem_field nosuch)" ]'
p=$(g prep 64)
echo "  | $p"
check "prep: timed, 64 MiB file" 'echo "$p" | grep -Eq "^[0-9.]+s to write 64 MiB of random data uncached$" && [ "$(docker exec "$name" stat -c %s /var/tmp/mem-load)" = 67108864 ]'
l=$(g load)
echo "  | $l"
check "load: timed" 'echo "$l" | grep -Eq "^[0-9.]+s to read 64 MiB through the page cache$"'
d=$(g drop)
echo "  | $d"
check "drop: timed (needs root and a writable /proc/sys: privileged)" 'echo "$d" | grep -Eq "^[0-9.]+s for sync and drop_caches$"'
set +e; z=$(g zram 64); zrc=$?; set -e
echo "  | $z (rc $zrc)"
# a container has no modprobe and no swap on overlayfs: the fallback message, not a crash
check "zram: a result line either way" 'echo "$z" | grep -Eq "^(zram: /dev/zram[0-9]+ 64 MiB zstd|no zram \(modprobe zram failed\): swap file|neither zram \(modprobe zram failed\) nor a swap file)"'
docker exec "$name" sh -c 'swapoff /var/swap-mem 2>/dev/null; for d in /dev/zram*; do swapoff "$d" 2>/dev/null; done; true'
set +e; u=$(g bogus); urc=$?; set -e
check "unknown command: usage, rc 2" '[ $urc = 2 ] && echo "$u" | grep -q "^usage:"'
echo "mem-guest in docker: $fails failed"
[ $fails = 0 ]
