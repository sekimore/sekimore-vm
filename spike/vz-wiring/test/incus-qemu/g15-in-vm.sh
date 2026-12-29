#!/bin/bash
# test/g15-incus-qemu.sh, in its VM (aarch64, Debian's cloud kernel): g15-guest.py against the
# jailed agent, then what a zone container's root can mknod in /work (Incus intercepts mknod) and
# what the jailed agent does with it. Rows: "TEST ..." in /root/test.log.
exec > /root/test.log 2>&1 < /dev/null
say() { echo "TEST $*"; }
say "kernel $(uname -r) $(uname -m), $(python3 --version), $(git --version)"
python3 /root/g15-guest.py --sync /root/sync.py --mode jail --prefix /srv/g15 --secs 2 --depth 1500 --bench 2>&1 | sed 's/^/TEST g15 /'
rm -rf /srv/g15

for f in /etc/subuid /etc/subgid; do echo 'root:1000000:1000000000' >> "$f"; done
systemctl start incus.socket incus.service
incus admin waitready --timeout 120
incus storage create default dir >/dev/null
incus profile device add default root disk path=/ pool=default >/dev/null
incus image import /root/meta.tar.gz /root/rootfs.tar --alias t >/dev/null
# the zone container's settings (zone-setup.sh), /srv/work at /work, idmapped
mkdir -p /srv/work /srv/sync-trash && chown 1000:1000 /srv/work /srv/sync-trash
incus init t sandbox -c security.nesting=true -c security.syscalls.intercept.mknod=true \
  -c security.syscalls.intercept.setxattr=true -c security.idmap.isolated=true -c security.guestapi=false >/dev/null
incus config device add sandbox work disk source=/srv/work path=/work shift=true >/dev/null
if incus start sandbox 2>/tmp/err; then
  sleep 10
  incus exec sandbox -- mount -o remount,bind,nosuid,nodev /work 2>/dev/null
  for d in "c 1 3 null" "c 1 5 zero" "c 5 0 tty" "c 5 2 ptmx" "c 4 1 tty1" "c 0 0 whiteout" "b 7 0 loop0" "b 254 0 vda"; do
    # shellcheck disable=SC2086 # split on purpose
    set -- $d
    r=$(incus exec sandbox -- mknod "/work/dev-$4" "$1" "$2" "$3" 2>&1 && echo made)
    say "mknod $1 $2:$3 ($4) as sandbox root in /work: $(echo "$r" | tail -n 1)"
  done
  say "in the zone VM: $(stat -c '%A %u %t,%T %n' /srv/work/dev-* 2>/dev/null | tr '\n' ';')"
  # the jailed agent asked for each: never sent; a scan lists them as "o"
  python3 - <<'PY' 2>&1 | sed 's/^/TEST /'
import json, os, subprocess, sys
sys.path.insert(0, "/root")
import sync as core
p = subprocess.Popen([sys.executable, "/root/sync.py", "agent", "--stdio", "--base", "/srv/work", "--trash", "/srv/sync-trash", "--jail"],
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE)
c = core.Conn(p.stdout.fileno(), p.stdin.fileno(), timeout=60)
c.send({"op": "hello", "v": core.PROTO}); c.recv()
c.send({"op": "scan", "root": "/srv/work"}); e = c.recv()["entries"]
names = sorted(n for n in e if n.startswith("dev-"))
c.send({"op": "get", "root": "/srv/work", "paths": names})
got = []
while True:
    m = c.recv()
    if m.get("end"):
        break
    if "size" in m:
        b"".join(c.stream(m["size"])); got.append(m["path"])
p.stdin.close(); p.wait(30)
print("jailed agent: scan types %s; sent: %s" % (json.dumps({n: e[n][0] for n in names}), got or "none"))
PY
else
  say "sandbox START FAILED $(tail -n 1 /tmp/err)"
fi
say DONE
sync
systemctl poweroff
