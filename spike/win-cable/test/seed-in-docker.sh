#!/bin/bash
# Linux check of "sekivm-cable seed": the ISO it writes mounts (loop, iso9660, default options),
# blkid reads the label CIDATA as cloud-init's NoCloud looks for it, the names are user-data,
# meta-data and sekivm-cable with the right contents, cloud-init's schema accepts the user-data,
# and the embedded guest/provision.sh is the file in the tree and passes bash -n.
# Needs docker with --privileged (loop mount); installs cloud-init from Debian in a container.
#   bash test/seed-in-docker.sh
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "seed-in-docker: $*" >&2; exit 1; }
case $(uname -m) in x86_64) A=amd64 ;; aarch64|arm64) A=arm64 ;; *) die "arch $(uname -m)" ;; esac
bash "$here/test/go.sh" build -trimpath -o "bin/sekivm-cable-linux-$A" . || die "go build"
docker run --rm --privileged --network host -v "$here:/k:ro" -v "$(dirname "$here"):/s:ro" debian:trixie bash -c '
  set -u; fails=0
  check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
  apt-get -qq update >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get -qq install -y --no-install-recommends cloud-init util-linux mount >/dev/null 2>&1 \
    || { echo "FAIL  apt-get"; exit 1; }
  bin=/k/bin/sekivm-cable-linux-'"$A"'
  $bin seed -out /tmp/seed.iso -vm zone -addr 10.9.0.2/24 -mac 02:5e:c0:00:09:02 -mtu 1500 -bin $bin || exit 1
  check "seed rejects a non-ELF binary" "! $bin seed -out /tmp/x.iso -vm zone -addr 10.9.0.2/24 -mac 02:5e:c0:00:09:02 -bin /k/run.ps1 2>/dev/null"
  check "seed rejects a bad vm name" "! $bin seed -out /tmp/x.iso -vm \"a b\" -addr 10.9.0.2/24 -mac 02:5e:c0:00:09:02 -bin $bin 2>/dev/null"
  check "blkid: iso9660, label CIDATA" "[ \"\$(blkid -o value -s TYPE /tmp/seed.iso)\" = iso9660 ] && [ \"\$(blkid -o value -s LABEL /tmp/seed.iso)\" = CIDATA ]"
  mkdir -p /mnt/s; mount -o loop,ro /tmp/seed.iso /mnt/s || { echo "FAIL  mount"; exit 1; }
  check "names as cloud-init reads them" "[ \"\$(ls /mnt/s | tr \"\n\" \" \")\" = \"meta-data sekivm-cable user-data \" ]"
  check "the binary is intact" "cmp -s /mnt/s/sekivm-cable $bin"
  check "meta-data" "grep -q \"^local-hostname: zone\$\" /mnt/s/meta-data && grep -q \"^instance-id: sekivm-zone-\" /mnt/s/meta-data"
  check "cloud-init schema accepts user-data" "cloud-init schema --config-file /mnt/s/user-data >/tmp/schema.log 2>&1 || { cat /tmp/schema.log; false; }"
  python3 -c "import json,base64,sys; d=json.loads(open(\"/mnt/s/user-data\").read().split(\"\n\",1)[1]); f={x[\"path\"]:x for x in d[\"write_files\"]}; open(\"/tmp/p.sh\",\"wb\").write(base64.b64decode(f[\"/opt/sekivm/provision.sh\"][\"content\"])); open(\"/tmp/env\",\"w\").write(f[\"/etc/sekivm/cable.env\"][\"content\"])"
  check "embedded provision.sh is guest/provision.sh" "cmp -s /tmp/p.sh /k/guest/provision.sh"
  check "provision.sh parses" "bash -n /tmp/p.sh"
  check "cable.env" "grep -qx VM=zone /tmp/env && grep -qx ADDR=10.9.0.2/24 /tmp/env && grep -qx MAC=02:5e:c0:00:09:02 /tmp/env && grep -qx MTU=1500 /tmp/env"
  umount /mnt/s
  # onevm: one forwarder per wire, and spike/vz-wiring'"'"'s scripts as spike.tar
  $bin seed -out /tmp/seed2.iso -vm zone -mtu 1500 -bin $bin -wires a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02 \
    -bundle common.sh=/s/vz-wiring/guest/common.sh -bundle onevm/zone-setup.sh=/s/vz-wiring/guest/onevm/zone-setup.sh || exit 1
  check "onevm seed: -addr and -mac are not needed with -wires" true
  mount -o loop,ro /tmp/seed2.iso /mnt/s || { echo "FAIL  mount seed2"; exit 1; }
  check "onevm seed: spike.tar next to user-data" "[ \"\$(ls /mnt/s | tr \"\n\" \" \")\" = \"meta-data sekivm-cable spike.tar user-data \" ]"
  check "spike.tar: the scripts, zone-setup.sh executable and the same bytes" "tar -tvf /mnt/s/spike.tar | grep -q \"^-rwxr-xr-x .* onevm/zone-setup.sh\" && tar -xOf /mnt/s/spike.tar onevm/zone-setup.sh | cmp -s - /s/vz-wiring/guest/onevm/zone-setup.sh"
  python3 -c "import json,sys; d=json.loads(open(\"/mnt/s/user-data\").read().split(\"\n\",1)[1]); f={x[\"path\"]:x for x in d[\"write_files\"]}; open(\"/tmp/env2\",\"w\").write(f[\"/etc/sekivm/cable.env\"][\"content\"])"
  check "cable.env has WIRES" "grep -qx \"WIRES=.a:1024:02:5e:c0:00:01:02:10.100.1.2/24 b:1026:02:5e:c0:00:02:02:.\" /tmp/env2"
  # provision.sh'"'"'s loop over WIRES, run on its own: one env file per wire
  mkdir -p /tmp/w && sed -n "/^  for w in \\\$WIRES; do/,/^  done/p" /tmp/p.sh | sed "s|/etc/sekivm/|/tmp/w/|; /units=/d" > /tmp/loop.sh
  (. /tmp/env2; MTU=1500; . /tmp/loop.sh)
  check "provision.sh: wire-a.env" "printf \"PORT=1024\nMAC=02:5e:c0:00:01:02\nADDR=10.100.1.2/24\nMTU=1500\n\" | cmp -s - /tmp/w/wire-a.env"
  check "provision.sh: wire-b.env (no address)" "printf \"PORT=1026\nMAC=02:5e:c0:00:02:02\nADDR=\nMTU=1500\n\" | cmp -s - /tmp/w/wire-b.env"
  umount /mnt/s
  [ $fails = 0 ] && echo "seed-in-docker: all checks passed" || { echo "seed-in-docker: $fails failed"; exit 1; }
'
