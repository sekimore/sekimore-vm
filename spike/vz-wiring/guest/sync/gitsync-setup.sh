#!/bin/bash
# app VM with GITSYNC=1 (Issue #25), run by app-setup.sh once apt works through the gateway.
# app-a is the sandbox VM, app-b the trusted VM (GITSYNC_ROLE). Both: git, python3, the work folder
# /srv/work (the sync trials; run.sh fills it, the guest agent runs over ssh with --stdio) and the
# shared Mac folder over virtio-fs at /work. The sandbox VM also builds the fixture
# (gitsync-fixture.sh) into /srv/pristine.tar; run.sh copies it to the trusted VM and the Mac.
# gitshare-setup.sh, when present, adds what the shared-folder checks need (NFS, levers).
# Not fatal to app-setup.sh: every step gives a row, "SPIKE <vm>.gitsync.ready status=ok|failed" last.
# Env (/etc/spike/env): GITSYNC_ROLE GITSYNC_NFS GITSYNC_FIXTURE
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
state=failed
trap 'say "$SPIKE_VM.gitsync.ready status=$state"' EXIT
U=debian

t=$(up)
pkgs="git python3"
if [ "$GITSYNC_ROLE" = sandbox ]; then pkgs="$pkgs nfs-kernel-server socat"; else pkgs="$pkgs nfs-common socat"; fi
# shellcheck disable=SC2086 # a list of packages
if apt_install $pkgs; then res gitsync.apt PASS "$pkgs in $(since "$t")s"
else res gitsync.apt FAIL "apt-get install $pkgs failed"; exit 1; fi
mkdir -p /srv/work /srv/sync-trash /work
chown "$U:" /srv /srv/work /srv/sync-trash

# the Mac folder both VMs mount (the single-copy candidate), at the same path in both
if timeout 30 mount -t virtiofs spike-gitvfs /work 2>/var/log/spike-gitvfs.log; then
  res gitsync.virtiofs PASS "spike-gitvfs on /work: $(findmnt -no FSTYPE,OPTIONS /work | cut -c1-150)"
else
  res gitsync.virtiofs FAIL "mount -t virtiofs spike-gitvfs /work: $(tail -n 1 /var/log/spike-gitvfs.log | cut -c1-200)"
fi

if [ "$GITSYNC_ROLE" = sandbox ]; then
  t=$(up)
  if out=$(timeout 1800 runuser -u "$U" -- sh -c "bash /opt/spike/sync/gitsync-fixture.sh /srv/work ${GITSYNC_FIXTURE:-real} && tar -C /srv/work -cf /srv/pristine.tar ." 2>&1); then
    res gitsync.fixture PASS "$(echo "$out" | tail -n 1) in $(since "$t")s"
  else
    res gitsync.fixture FAIL "gitsync-fixture.sh: $(echo "$out" | tail -n 1 | cut -c1-200)"
    exit 1
  fi
fi
if [ -f /opt/spike/sync/gitshare-setup.sh ]; then
  bash /opt/spike/sync/gitshare-setup.sh || exit 1
fi
state=ok
