#!/bin/bash
# The kit without a KVM machine: QEMU under TCG in a container, as uid 1000 (no root inside).
# Everything the cloud-hypervisor run does except cloud-hypervisor itself: the tuned image's
# boot, relay.py for the cable and the WAN (vhost-user, the same backend cloud-hypervisor talks
# to), passt, hybrid vsock (vhost-device-vsock speaks cloud-hypervisor's convention), ssh over
# vsock, TRIM, free page reporting, pause; QEMU's snapshot is expected to be refused.
#   IMAGE_DIR=<dir with Image boot.cpio gw.raw app.raw> VDV=<vhost-device-vsock> bash test/in-docker.sh
# Without IMAGE_DIR it builds the image in a privileged container (../vz-wiring/image, ~290 MB
# download); without VDV it builds vhost-device-vsock with cargo in a rust container.
# docker run needs --security-opt seccomp=unconfined: passt sandboxes itself in a user namespace,
# which docker's default seccomp profile refuses.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
vz=$kit/../vz-wiring
IMG=${TEST_IMAGE:-sekimore-linux-host-test}
tmp=${TEST_WORK:-$(mktemp -d)}
mkdir -p "$tmp"
if ! docker image inspect "$IMG" >/dev/null 2>&1; then
  printf 'FROM debian:trixie\nRUN apt-get -qq update && apt-get -qq install -y --no-install-recommends qemu-system-arm qemu-system-x86 passt python3 openssh-client ca-certificates curl >/dev/null && rm -rf /var/lib/apt/lists/* && echo "u:x:1000:1000::/tmp:/bin/sh" >> /etc/passwd\n' \
    | docker build -q -t "$IMG" - >/dev/null
fi
if [ -z "${VDV:-}" ]; then
  mkdir -p "$tmp/vdv"
  docker run --rm -v "$tmp/vdv:/out" rust:1-trixie sh -c \
    'cargo install --locked --root /tmp/r vhost-device-vsock@0.4.0 >/dev/null 2>&1 && cp /tmp/r/bin/vhost-device-vsock /out/'
  VDV=$tmp/vdv/vhost-device-vsock
fi
if [ -z "${IMAGE_DIR:-}" ]; then
  o=$tmp/img
  mkdir -p "$o/cache" "$o/c" "$o/out"
  python3 - "$vz" "$o/cache" "$o/c" <<'PY'
import json, sys
sys.path.insert(0, sys.argv[1])
import image
lock = json.load(open(sys.argv[1] + "/image/lock.json"))
image.fetch_all(lock, sys.argv[2])
image.build_initrds(lock, sys.argv[2], sys.argv[3])
PY
  cat > "$o/b.sh" <<'IN'
set -eu
apt-get -qq update >/dev/null && apt-get -qq install -y cpio >/dev/null 2>&1
mkdir /b && cd /b && cpio -idm --quiet --no-absolute-filenames < /c/builder.cpio
mount -t proc proc /b/proc; mount -t sysfs sysfs /b/sys; mount --rbind /dev /b/dev
mkdir -p /b/work /b/out; mount --bind /o /b/out; mount -t tmpfs tmpfs /b/work
chroot /b /usr/bin/env -i PATH=/usr/sbin:/usr/bin HOME=/root IN=/in WORK=/work OUT_APP=/out/app.raw OUT_GW=/out/gw.raw /usr/bin/bash /in/build.sh
chown 1000:1000 /o/*.raw
IN
  docker run --rm --privileged -v "$o/c:/c:ro" -v "$o/out:/o" -v "$o/b.sh:/b.sh:ro" debian:trixie bash /b.sh > "$o/build.log" 2>&1
  cp "$o/c/Image" "$o/c/boot.cpio" "$o/out/"
  IMAGE_DIR=$o/out
fi
mkdir -p "$tmp/work" "$tmp/results"
# shellcheck disable=SC2086
docker run --rm --user 1000:1000 --security-opt seccomp=unconfined --security-opt apparmor=unconfined \
  -e VMM=qemu -e IMAGE_DIR=/img -e VDV=/vdv -e WORK=/w -e RESULTS=/r -e DATA_GB=4 \
  ${TEST_ENV:-} \
  -v "$IMAGE_DIR:/img:ro" -v "$VDV:/vdv:ro" -v "$kit/..:/spike:ro" -v "$tmp/work:/w" -v "$tmp/results:/r" \
  "$IMG" timeout "${TEST_TIMEOUT:-3600}" python3 /spike/linux-host/kit.py run
