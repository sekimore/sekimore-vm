#!/bin/bash
# Linux checks of IMAGE=1 (Issue #24) without a Mac (arm64 Linux with docker, and the network):
#   1. test/image_test.py: image.py against fake debs, a snapshot-shaped mirror and a registry
#   2. the real lock (image/lock.json): every input downloaded and checked, the initrds built
#   3. image/build.sh in the builder's own userland (builder.cpio unpacked with GNU cpio) in a
#      privileged debian:trixie container: the two root filesystems, their contents (debugfs),
#      and a second build: the same bytes?
#   4. QEMU (TCG, no KVM needed) in a container: the gw VM and app-a booted from those images
#      the way vz boots them (kernel + boot.cpio, the three disks, hvc0, one cable): ready,
#      and the app VM's allowed and denied sites through the gateway
#   5. IMAGE_QEMU_BUILD=1: the builder VM itself under QEMU (its init, modules, mmdebstrap,
#      dockerd, mke2fs on a virtio disk; about 4 minutes): the same bytes as step 3?
# What only a Mac shows (vz, vfkit's linux boot loader, the timings, idle memory) is run.sh IMAGE=1.
#   bash test/image-in-docker.sh     (IMAGE_TEST_CACHE=dir keeps the ~290 MB of downloads)
# shellcheck disable=SC2016,SC2034 # the checks are eval'd strings
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
DIMG=${DEBIAN_IMAGE:-debian:trixie}
QEMU_IMAGE=${QEMU_IMAGE:-sekimore-vm-test-qemu}
docker image inspect "$DIMG" >/dev/null 2>&1 || { echo "no local $DIMG (docker pull $DIMG)"; exit 1; }
tmp=$(mktemp -d)
cache=${IMAGE_TEST_CACHE:-$tmp/cache}
name=sekimore-image-test-$$
trap 'docker rm -f "$name" >/dev/null 2>&1; docker run --rm -v "$tmp:/t" "$DIMG" rm -rf /t/out /t/out2 /t/qb /t/w >/dev/null 2>&1; rm -rf "$tmp"' EXIT
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

echo "== 1. unit tests"
check "image_test.py" 'python3 "$here/image_test.py" > "$tmp/unit.log" 2>&1 || { tail -n 30 "$tmp/unit.log"; false; }'

echo "== 2. the real lock: download, check, initrds"
mkdir -p "$cache" "$tmp/c"
rc=0
python3 - "$kit" "$cache" "$tmp/c" > "$tmp/fetch.log" 2>&1 <<'PY' || rc=$?
import json, sys
sys.path.insert(0, sys.argv[1])
import image
lock = json.load(open(sys.argv[1] + "/image/lock.json"))
n, got, secs = image.fetch_all(lock, sys.argv[2])
print("fetched %d files, %d bytes in %.0fs" % (n, got, secs))
img, order = image.build_initrds(lock, sys.argv[2], sys.argv[3])
print("modules", " ".join(order))
PY
cat "$tmp/fetch.log"
check "every input fetched and checked, initrds built" '[ $rc = 0 ] && [ -s "$tmp/c/builder.cpio" ] && [ -s "$tmp/c/boot.cpio" ]'
check "boot modules: virtio_blk, ext4 and what ext4 needs" 'grep -q "^modules virtio_blk .*crc32c_generic.* ext4$" "$tmp/fetch.log"'
abi=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["kernel"][len("linux-image-"):])' "$kit/image/lock.json")
ref=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["gateway"]["ref"])' "$kit/image/lock.json")

echo "== 3. image/build.sh in the builder's userland (privileged container)"
cat > "$tmp/build-in-container.sh" <<'EOF'
set -eu
apt-get -qq update >/dev/null && apt-get -qq install -y cpio >/dev/null 2>&1
mkdir /b && cd /b && cpio -idm --quiet --no-absolute-filenames < /c/builder.cpio
mount -t proc proc /b/proc; mount -t sysfs sysfs /b/sys; mount --rbind /dev /b/dev
mkdir -p /b/work /b/out; mount --bind "/t/$1" /b/out
# what image/init does in the VM: a tmpfs for the work, the builder's own PATH
run() { mount -t tmpfs tmpfs /b/work
  chroot /b /usr/bin/env -i PATH=/usr/sbin:/usr/bin HOME=/root IN=/in WORK=/work OUT_APP=/out/app.raw OUT_GW=/out/gw.raw \
    /usr/bin/bash /in/build.sh; rc=$?; umount /b/work; return $rc; }
run
# the images' contents, read with the builder's debugfs
d() { chroot /b debugfs -R "$2" "/out/$1.raw" 2>/dev/null; }
{
  echo "app daemon.json: $(d app 'cat /etc/docker/daemon.json')"
  echo "gw daemon.json: $(d gw 'cat /etc/docker/daemon.json' | wc -c)"
  echo "gw repositories: $(d gw 'cat /var/lib/docker/image/overlay2/repositories.json')"
  for f in /usr/lib/sekimore/config.sh /usr/lib/sekimore/guest-agent.sh /opt/spike/gw-setup.sh \
           "/usr/lib/modules/$2/modules.dep" /etc/systemd/system/sysinit.target.wants/sekimore-config.service \
           /etc/systemd/system/multi-user.target.wants/sekimore-role.service \
           /etc/systemd/system/multi-user.target.wants/systemd-networkd.service \
           /etc/ssh/ssh_host_ed25519_key "/usr/lib/modules/$2/kernel/drivers/gpu" /etc/sudoers.d/90-debian; do
    if d app "stat $f" | grep -q '^Inode:'; then echo "has $f"; else echo "no $f"; fi
  done
  echo "machine-id size: $(d app 'stat /etc/machine-id' | sed -n 's/.*Size: \([0-9]*\).*/\1/p')"
  echo "ssh generator: $(d app 'stat /etc/systemd/system-generators/systemd-ssh-generator' | grep -o 'Fast link dest: .*')"
} > "/t/$1/contents.txt"
sha256sum /b/out/app.raw /b/out/gw.raw | sed 's|/b/out/||' > "/t/$1/sha256.txt"
EOF
mkdir -p "$tmp/out" "$tmp/out2"
for o in out out2; do
  docker run --rm --privileged -v "$tmp/c:/c:ro" -v "$tmp:/t" "$DIMG" bash /t/build-in-container.sh "$o" "$abi" \
    > "$tmp/$o.log" 2>&1 || true
done
grep '^SEKIMORE ROW' "$tmp/out.log" | sed 's/^SEKIMORE ROW /  | /'
check "build: every step PASS, no FAIL" 'grep -q "^SEKIMORE ROW build.mkfs.gw PASS" "$tmp/out.log" && ! grep -q "^SEKIMORE ROW [^ ]* FAIL" "$tmp/out.log"'
C=$tmp/out/contents.txt
check "app: dockerd's store on the data disk" 'grep -q "^app daemon.json: .*\"data-root\": \"/var/lib/sekimore/data/docker\"" "$C"'
check "gw: the gateway image in docker's store, default daemon config" 'grep -q "^gw repositories: .*$ref" "$C" && grep -q "^gw daemon.json: 0$" "$C"'
check "our components, enabled; networkd enabled" '! grep -q "^no /usr/lib/sekimore\|^no /opt/spike\|^no /etc/systemd" "$C"'
check "kernel modules with modules.dep, without the trees a VM never needs" 'grep -q "^has /usr/lib/modules/.*/modules.dep" "$C" && grep -q "^no /usr/lib/modules/.*/drivers/gpu" "$C"'
check "per-VM identity left for the first boot (machine-id empty, no ssh host key)" 'grep -q "^machine-id size: 0$" "$C" && grep -q "^no /etc/ssh/ssh_host_ed25519_key" "$C"'
check "systemd's own vsock sshd off (vsock 22 is ours)" 'grep -q "^ssh generator: Fast link dest: \"/dev/null\"" "$C"'
check "the person's login: debian with sudo" 'grep -q "^has /etc/sudoers.d/90-debian" "$C"'
echo "  build 1: $(tr '\n' ' ' < "$tmp/out/sha256.txt" | cut -c1-200)"
echo "  build 2: $(tr '\n' ' ' < "$tmp/out2/sha256.txt" | cut -c1-200)"
check "app image: the same bytes when built twice" '[ "$(grep app.raw "$tmp/out/sha256.txt")" = "$(grep app.raw "$tmp/out2/sha256.txt")" ]'
if [ "$(grep gw.raw "$tmp/out/sha256.txt")" = "$(grep gw.raw "$tmp/out2/sha256.txt")" ]; then
  echo "info  gw image: the same bytes when built twice"
else
  echo "info  gw image: different bytes when built twice (docker's store has random ids; see README)"
fi

echo "== 4. QEMU: gw VM and app-a from the images, one cable"
if ! docker image inspect "$QEMU_IMAGE" >/dev/null 2>&1; then
  printf 'FROM %s\nRUN apt-get -qq update && apt-get -qq install -y --no-install-recommends qemu-system-arm >/dev/null && rm -rf /var/lib/apt/lists/*\n' "$DIMG" \
    | docker build -q -t "$QEMU_IMAGE" - > /dev/null
fi
w=$tmp/w
ssh-keygen -q -t ed25519 -N '' -C image-test -f "$tmp/key"
for vm in gw app-a; do
  mkdir -p "$w/vm/$vm"
  SPIKE_WIRES=a python3 "$kit/kit.py" image-config --work "$w" --vm "$vm" --pubkey "$tmp/key.pub" --gw-image "$ref"
  truncate -s 2G "$w/vm/$vm/data.raw"
done
cp --sparse=always "$tmp/out/gw.raw" "$w/vm/gw/root.raw"
cp --sparse=always "$tmp/out/app.raw" "$w/vm/app-a/root.raw"
docker run --rm -v "$tmp/c:/c:ro" -v "$w:/w" -v "$here:/h:ro" "$QEMU_IMAGE" bash /h/image-qemu.sh /c/Image /c/boot.cpio /w 900 \
  > "$tmp/qemu.log" 2>&1 || true
cat "$tmp/qemu.log" | grep -v 'terminating on signal' || true
for vm in gw app-a; do
  tr -d '\r' < "$w/vm/$vm/serial.log" | grep -a 'SPIKE \|SEKIMORE ' | sed 's/.*\(SPIKE \|SEKIMORE \)/  | \1/'
done
G=$w/vm/gw/serial.log
A=$w/vm/app-a/serial.log
check "qemu: init mounted root and started systemd in both" 'grep -aq "SEKIMORE init.root" "$G" && grep -aq "SEKIMORE init.root" "$A"'
check "qemu: config disk and data disk (formatted on first boot)" 'grep -aq "SPIKE RESULT gw.config PASS" "$G" && grep -aq "SPIKE RESULT app-a.config PASS .*formatted on this first boot" "$A"'
check "qemu: gw ready from the image's docker store (no pull)" 'grep -aq "SPIKE RESULT gw.image PASS" "$G" && grep -aq "SPIKE gw.ready=" "$G"'
check "qemu: app-a ready (dockerd on the data disk)" 'grep -aq "SPIKE app-a.ready=" "$A" && grep -aq "store /var/lib/sekimore/data/docker" "$A"'
check "qemu: app-a reaches the gateway, an allowed site, not a denied one" 'grep -aq "SPIKE RESULT app-a.lan PASS" "$A" && grep -aq "SPIKE RESULT app-a.allow PASS" "$A" && grep -aq "SPIKE RESULT app-a.deny PASS" "$A"'
check "qemu: no FAIL row in either VM" '! grep -aq "SPIKE RESULT [^ ]* FAIL" "$G" "$A"'

if [ "${IMAGE_QEMU_BUILD:-0}" = 1 ]; then
  echo "== 5. QEMU: the builder VM"
  mkdir -p "$tmp/qb"
  truncate -s "${IMAGE_GW_ROOT_MB:-4096}M" "$tmp/qb/gw.raw"
  truncate -s "${IMAGE_APP_ROOT_MB:-2048}M" "$tmp/qb/app.raw"
  docker run --rm -v "$tmp/c:/c:ro" -v "$tmp/qb:/o" -v "$here:/h:ro" "$QEMU_IMAGE" bash /h/image-qemu.sh build /c/Image /c/builder.cpio /o 2400 \
    > "$tmp/qb.log" 2>&1 || true
  tr -d '\r' < "$tmp/qb/build-serial.log" | grep -a 'SEKIMORE' | sed 's/^/  | /'
  check "builder VM: built and powered off" 'grep -aq "SEKIMORE build exit=0" "$tmp/qb/build-serial.log"'
  check "builder VM: the same app image bytes as the container build" '[ "$(sha256sum < "$tmp/qb/app.raw" | cut -d" " -f1)" = "$(awk "/app.raw/ { print \$1 }" "$tmp/out/sha256.txt")" ]'
  if [ -n "${IMAGE_TEST_KEEP:-}" ]; then   # a dir: both app images, to compare (debugfs, mount)
    mkdir -p "$IMAGE_TEST_KEEP"
    cp --sparse=always "$tmp/qb/app.raw" "$IMAGE_TEST_KEEP/vm-app.raw"
    cp --sparse=always "$tmp/out/app.raw" "$IMAGE_TEST_KEEP/container-app.raw"
  fi
fi

echo "image in docker: $fails failed"
[ $fails = 0 ]
