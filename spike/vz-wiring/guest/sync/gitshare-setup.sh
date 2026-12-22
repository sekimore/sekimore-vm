#!/bin/bash
# app VM with GITSYNC=1 (Issue #25): what the shared-folder checks need (gitshare.sh on the Mac),
# run by gitsync-setup.sh as root after its own steps. app-a is the sandbox VM, app-b the trusted VM.
#   sandbox  kernel nfsd (v4.2 only) exporting /srv/work on 127.0.0.1, reached from the Mac on
#            vsock 2049 (socat VSOCK-LISTEN -> 127.0.0.1:2049); vsock 7999 -> the fsmonitor
#            watcher on 127.0.0.1:7999 (gitshare.sh starts it once the folder is in place)
#   trusted  127.0.0.1:2049 -> vsock CID 2 port 2049 (the Mac relays it to the sandbox VM);
#            127.0.0.1:7999 -> vsock CID 2 port 7999 likewise, if the Mac has that relay;
#            the fsmonitor hook (trusted-side config only) and the local dirs for generated files
# Both: the install stand-in tar. Rows gitsync.share.*; exits non-zero only if nothing can work.
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
BENCH=/opt/spike/sync/gitshare-bench.py
U=debian
mkdir -p /srv/local/gen/node_modules /srv/local/gen/target /opt/gitnfs
chown -R "$U:" /srv/local
if runuser -u "$U" -- python3 "$BENCH" mktar /srv/local/npm.tar >/dev/null 2>&1; then
  res gitsync.share.tar PASS "install stand-in: /srv/local/npm.tar (10,000 small files)"
else
  res gitsync.share.tar FAIL "gitshare-bench.py mktar failed"
fi

if [ "$GITSYNC_ROLE" = sandbox ]; then
  cat > /etc/exports <<'EOF'
/srv/work 127.0.0.1(rw,insecure,no_subtree_check,all_squash,anonuid=1000,anongid=1000,fsid=0)
EOF
  mkdir -p /etc/nfs.conf.d
  printf '[nfsd]\nhost=127.0.0.1\nvers3=n\nthreads=16\ngrace-time=10\nlease-time=15\n' > /etc/nfs.conf.d/gitshare.conf
  modprobe nfsd 2>/dev/null
  systemctl restart nfs-server >/var/log/spike-gitshare-nfs.log 2>&1
  systemd-run --unit=gitshare-vsock-2049 socat VSOCK-LISTEN:2049,fork,reuseaddr TCP:127.0.0.1:2049 >/dev/null 2>&1
  systemd-run --unit=gitshare-vsock-7999 socat VSOCK-LISTEN:7999,fork,reuseaddr TCP:127.0.0.1:7999 >/dev/null 2>&1
  # shellcheck disable=SC2329 # called by wait_for
  listening() { ss -Hltn "sport = :$1" | grep -q .; }
  if wait_for 30 listening 2049; then
    res gitsync.share.nfsd PASS "nfsd v4.2 on 127.0.0.1:2049 exporting /srv/work (all_squash to uid 1000), vsock 2049 -> it"
  else
    res gitsync.share.nfsd FAIL "nfsd not listening: $(tail -n 2 /var/log/spike-gitshare-nfs.log | tr '\n' ' ' | cut -c1-200)"
  fi
else
  systemd-run --unit=gitshare-nfs-2049 socat TCP-LISTEN:2049,bind=127.0.0.1,fork,reuseaddr VSOCK-CONNECT:2:2049 >/dev/null 2>&1
  systemd-run --unit=gitshare-nfs-7999 socat TCP-LISTEN:7999,bind=127.0.0.1,fork,reuseaddr VSOCK-CONNECT:2:7999 >/dev/null 2>&1
  python3 "$BENCH" write-hook /opt/gitnfs/fsmon-hook 127.0.0.1 7999 >/dev/null
  if systemctl is-active -q gitshare-nfs-2049; then
    res gitsync.share.relay PASS "127.0.0.1:2049 and :7999 -> vsock CID 2 (the Mac relays to the sandbox VM)"
  else
    res gitsync.share.relay FAIL "socat TCP-LISTEN:2049 -> VSOCK-CONNECT:2:2049 did not start"
  fi
fi
exit 0
