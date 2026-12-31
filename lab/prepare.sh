#!/bin/bash
# prepare.sh <new empty folder> <base folder>: the sync rows in an arm64 Linux VM (QEMU, no KVM), from HEAD.
# base folder: r.tar, the zone's root file system, made by base.sh (make.sh: the same) in a privileged
# Debian container with mmdebstrap and qemu-system-arm, with /l as its work folder.
# IMAGE: that container's image. Never outside a throwaway container: lab.sh mounts and chroots.
set -eu
L=$1 B=$2 W=$1/src; here=$(cd "$(dirname "$0")" && pwd); cd "$here/.."
mkdir -p "$W" "$L/bin" "$L/in/agent" "$L/in/sync/crates/sync"; git archive HEAD | tar -x -C "$W"
cp "$here/lab.sh" "$L/"; cp "$here/run.sh" "$L/in/"
cp "$W"/image/zone/{agent,sync,lock-subset}.sh "$L/in/"
cp -r "$W/crates/guest-agent/src" "$L/in/agent/guest-agent"; cp -r "$W/crates/proto/src" "$L/in/agent/proto"
cp "$W/Cargo.toml" "$W/Cargo.lock" "$L/in/sync/"; cp -r "$W/crates/sync/src" "$W/crates/sync/Cargo.toml" "$L/in/sync/crates/sync/"
echo "$L/target" > "$L/dir"; cd "$W"; patch -p0 crates/cli/tests/folders.rs < "$here/lab.patch"
b=$(CARGO_TARGET_DIR=$L/target cargo test -p sekimore-vm --locked --no-run --test folders 2>&1 | grep -oE '/[^ )]*/deps/folders-[0-9a-f]+')
cp "$b" "$L/bin/"
timeout 2400 docker run --rm --privileged -v "$L:/l" -v "$B:/old:ro" --entrypoint bash "$IMAGE" /l/lab.sh 5000 > "$L/lab.txt" 2>&1
grep -aE 'ROW |LAB-ENDED|panicked' "$L/console.txt"
