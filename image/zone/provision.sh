#!/bin/bash
# The zone VM image, on top of the guest provisioning (spike/win-cable/guest/provision.sh: the
# forwarders and the control channel). Runs once as root in the provisioning boot, while the VM
# still has its NAT NIC (the zone VM has no NIC afterwards; its only links are the wires).
# Slice 2 so far: curl for the gw rows. Incus with the sandbox and trusted containers comes next
# (sekimore-vm Issue #62).
# Writes "ok <detail>" or "FAIL <why>" to /var/lib/sekivm/zone-image; the log is
# /var/log/sekivm-zone-image.log.
set -u
out=/var/lib/sekivm/zone-image
mkdir -p /var/lib/sekivm
rm -f "$out"
trap '[ -s "$out" ] || echo "FAIL exited early (line $LINENO)" > "$out"' EXIT
exec >> /var/log/sekivm-zone-image.log 2>&1
fail() { echo "zone-image: FAIL $*"; echo "FAIL $*" > "$out"; exit 1; }
pkgs="curl ca-certificates"
ok=
for i in 1 2 3 4 5; do
  # shellcheck disable=SC2086 # a list of packages
  if apt-get -q update && DEBIAN_FRONTEND=noninteractive apt-get -q install -y --no-install-recommends $pkgs; then
    ok=1; break
  fi
  echo "zone-image: apt attempt $i failed"; sleep 5
done
[ -n "$ok" ] || fail "apt-get install $pkgs"
apt-get -q clean
sync
echo "ok $(curl --version | head -n 1 | cut -d' ' -f1-2)" > "$out"
