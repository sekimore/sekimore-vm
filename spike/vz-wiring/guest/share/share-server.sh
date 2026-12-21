#!/bin/bash
# app VM (SHARE=1): serve the work folder /srv/work to the host over NFS (kernel nfsd, v3 and v4)
# as two exports of the same folder:
#   /srv/export/plain    the folder itself: what any server shows, and what a hostile VM root
#                        could serve after replacing ours (the baseline)
#   /srv/export/guarded  workfs (workfs.c): regular files and directories only, no setuid bits
# nfsd listens on 127.0.0.1 only; the host reaches it through vsock (2049 nfsd, 20048 mountd),
# relayed by socat. The connections arrive from socat's ephemeral port: hence "insecure".
# Every caller is squashed to SHARE_USER (uid 1000): the host's uid means nothing here.
# Env: SHARE_USER (default debian), SHARE_SOCK_DIR (test stand-in: unix sockets there, no vsock)
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init (SPIKE_VM)
[ -f /etc/spike/env ] && . /etc/spike/env
SHARE_USER=${SHARE_USER:-debian}
U=$(id -u "$SHARE_USER") || { res share.server FAIL "no user $SHARE_USER"; exit 1; }
G=$(id -g "$SHARE_USER")
PORTS="2049 20048"

t=$(up)
# shellcheck disable=SC2046 # pkg-config prints several flags
if ! out=$(gcc -O2 -Wall -o /usr/local/bin/workfs /opt/spike/share/workfs.c $(pkg-config --cflags --libs fuse3) 2>&1); then
  res share.workfs.build FAIL "gcc: $(echo "$out" | grep -m1 error | cut -c1-200)"
  exit 1
fi
[ -z "$out" ] || res share.workfs.warnings INFO "$(echo "$out" | head -n 1 | cut -c1-200)"

grep -q '^user_allow_other' /etc/fuse.conf 2>/dev/null || echo user_allow_other >> /etc/fuse.conf
mkdir -p /srv/work /srv/export/plain /srv/export/guarded
chown "$U:$G" /srv/work /srv/export/guarded
mountpoint -q /srv/export/plain || mount --bind /srv/work /srv/export/plain
# noforget: nfsd hands out handles for FUSE inodes long after the kernel forgot them
wfopts=allow_other,noforget,fsname=workfs,subtype=workfs
if mountpoint -q /srv/export/guarded; then
  :
elif [ -d /run/systemd/system ]; then
  # a unit of its own (in the foreground), so nothing that cleans up after cloud-init stops it
  systemd-run --unit=spike-workfs --uid="$SHARE_USER" -p Restart=no \
    /usr/local/bin/workfs /srv/work /srv/export/guarded -f -o "$wfopts" >/dev/null 2>&1
else
  runuser -u "$SHARE_USER" -- /usr/local/bin/workfs /srv/work /srv/export/guarded -o "$wfopts"
fi
mounted() { mountpoint -q /srv/export/guarded; }
if wait_for 10 mounted; then res share.workfs PASS "workfs mounted as $SHARE_USER (uid $U)"
else res share.workfs FAIL "workfs did not mount /srv/export/guarded"; exit 1; fi

# fsid: required for a FUSE export, and fixed so a handle survives a server restart. The fsid=0
# root makes the v4 paths /plain and /guarded (v3: /srv/export/plain, /srv/export/guarded).
opts="rw,insecure,no_subtree_check,all_squash,anonuid=$U,anongid=$G"
cat > /etc/exports <<EOF
/srv/export         127.0.0.1(ro,insecure,no_subtree_check,all_squash,fsid=0,crossmnt)
/srv/export/plain   127.0.0.1($opts,fsid=101)
/srv/export/guarded 127.0.0.1($opts,fsid=102)
EOF
mkdir -p /etc/nfs.conf.d
cat > /etc/nfs.conf.d/spike-share.conf <<'EOF'
[nfsd]
host=127.0.0.1
vers3=y
vers4=y
threads=8
# the shortest the kernel takes: a fresh server refuses v4 opens for the whole grace period
grace-time=10
lease-time=10
[mountd]
port=20048
EOF

if [ -d /run/systemd/system ]; then
  modprobe nfsd 2>/dev/null
  systemctl restart nfs-server >/var/log/spike-nfs.log 2>&1
else
  # container stand-in: no systemd
  mountpoint -q /proc/fs/nfsd || mount -t nfsd nfsd /proc/fs/nfsd
  pgrep -x rpcbind >/dev/null || rpcbind -w
  exportfs -ra && rpc.mountd && rpc.nfsd
fi >>/var/log/spike-nfs.log 2>&1
listening() { ss -Hltn "sport = :$1" | grep -q .; }
if wait_for 30 listening 2049 && wait_for 10 listening 20048; then
  res share.server PASS "nfsd v3+v4 on 127.0.0.1:2049, mountd :20048, exports plain + guarded, in $(since "$t")s"
else
  res share.server FAIL "nfsd/mountd not listening: $(tail -n 2 /var/log/spike-nfs.log | tr '\n' ' ' | cut -c1-200)"
  exit 1
fi
res share.exports INFO "$(exportfs -v | tr -s ' \t\n' ' ' | cut -c1-300)"

for p in $PORTS; do
  if [ -n "${SHARE_SOCK_DIR:-}" ]; then
    rm -f "$SHARE_SOCK_DIR/app-a-$p.sock"
    socat "UNIX-LISTEN:$SHARE_SOCK_DIR/app-a-$p.sock,fork,mode=666" "TCP:127.0.0.1:$p" &
  else
    systemd-run --unit="spike-vsock-$p" -p Restart=always socat "VSOCK-LISTEN:$p,fork,reuseaddr" "TCP:127.0.0.1:$p" >/dev/null 2>&1
  fi
done
res share.vsock INFO "socat ${SHARE_SOCK_DIR:+(unix sockets in $SHARE_SOCK_DIR) }$PORTS -> 127.0.0.1"
