#!/bin/bash
# app VM with SHARE=1 (Issue #4), run by app-setup.sh once apt works through the gateway: the NFS
# server (share-server.sh), the hostile fixtures, a mid-size clone in the work folder, and the
# in-VM timings that the host's are compared with. Not fatal to app-setup.sh: every step gives a
# row, and "SPIKE <vm>.share.ready status=ok|failed" comes last.
# Env (/etc/spike/env): SHARE_CANARY SHARE_CANARY_REL SHARE_REPO_URL SHARE_FILES
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
state=failed
trap 'say "$SPIKE_VM.share.ready status=$state"' EXIT
U=debian

t=$(up)
if apt_install nfs-kernel-server fuse3 libfuse3-dev gcc libc6-dev pkg-config git; then
  res share.apt PASS "nfs-kernel-server fuse3 gcc git in $(since "$t")s"
else
  res share.apt FAIL "apt-get install failed"; exit 1
fi
bash /opt/spike/share/share-server.sh || exit 1
umask 022
if CANARY=$SHARE_CANARY CANARY_REL=$SHARE_CANARY_REL bash /opt/spike/share/hostile.sh setup; then
  res share.hostile INFO "hostile/: $(find /srv/work/hostile -mindepth 1 -printf '%P(%y) ' | cut -c1-250)"
else
  res share.hostile FAIL "hostile.sh setup failed"
fi

t=$(up)
if timeout 600 runuser -u "$U" -- git clone -q --depth 1 "$SHARE_REPO_URL" /srv/work/repo >/var/log/spike-share-clone.log 2>&1; then
  res share.clone PASS "$SHARE_REPO_URL: $(find /srv/work/repo | wc -l) entries ($(find /srv/work/repo -type l | wc -l) symlinks) in $(since "$t")s"
else
  res share.clone FAIL "git clone $SHARE_REPO_URL: $(tail -n 1 /var/log/spike-share-clone.log | cut -c1-200)"
fi

now() { date +%s.%N; }
secs() { awk -v a="$1" -v b="$(now)" 'BEGIN { printf "%.2f", b - a }'; }
cold() { sync; echo 3 > /proc/sys/vm/drop_caches; }
# bench <label> <dir> <user>: bench.py with cold caches (the same script runs on the Mac)
bench() {
  cold
  if out=$(timeout 900 runuser -u "$3" -- python3 /opt/spike/share/bench.py "$2" --files "${SHARE_FILES:-2000}" --walk repo 2>&1); then
    res "share.bench.$1" INFO "$out ($2)"
  else
    res "share.bench.$1" INFO "not measured ($2): $(echo "$out" | tail -n 1 | cut -c1-200)"
  fi
}
if [ -d /srv/work/repo/.git ]; then
  bench vm-disk /srv/work "$U"
  bench vm-workfs /srv/export/guarded "$U"
  cold
  t=$(now)
  if timeout 300 runuser -u "$U" -- git -C /srv/work/repo status --porcelain >/dev/null 2>&1; then
    c=$(secs "$t"); t=$(now)
    timeout 300 runuser -u "$U" -- git -C /srv/work/repo status --porcelain >/dev/null 2>&1
    res share.bench.vm-git-status INFO "git status on the VM's disk: cold ${c}s, warm $(secs "$t")s"
  fi
  # virtio-fs: a Mac directory in the VM, for comparison only (this design does not use it)
  mkdir -p /mnt/spike-vfs
  if timeout 30 mount -t virtiofs spike-vfs /mnt/spike-vfs 2>/var/log/spike-vfs.log; then
    t=$(now)
    if timeout 900 cp -a /srv/work/repo /mnt/spike-vfs/repo 2>>/var/log/spike-vfs.log; then
      res share.virtiofs INFO "mounted; copying the clone in took $(secs "$t")s"
      bench vm-virtiofs /mnt/spike-vfs root
    else
      res share.virtiofs INFO "copy into virtio-fs failed: $(tail -n 1 /var/log/spike-vfs.log | cut -c1-200)"
    fi
    timeout 300 rm -rf /mnt/spike-vfs/repo
    timeout 30 umount /mnt/spike-vfs
  else
    res share.virtiofs INFO "not measured: mount -t virtiofs: $(tail -n 1 /var/log/spike-vfs.log | cut -c1-200)"
  fi
fi
state=ok
