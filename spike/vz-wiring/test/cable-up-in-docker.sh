#!/bin/bash
# CABLE=vsock: guest/cable/cable-up.sh in a container standing in for the zone VM, with the files
# kit.py seeds (CABLE=vsock WIRE=1). Shims stand in for blkid/mount (the seed ISO is a directory),
# systemctl (it starts each sekivm-fwd@ unit's forwarder with unix:/s/<dev>.sock in place of
# vsock:2:<port>) and modprobe. The real sekivm-cable (spike/win-cable, built in the golang
# container) runs the forwarders and a relay per wire. Checks: one TAP per wire with its MAC, the
# forwarders connected (the rows), the bootstrap address, route and resolver, the unit and env
# files. Needs docker (debian:trixie, golang).
#   bash test/cable-up-in-docker.sh
# shellcheck disable=SC2016,SC2034 # the checks are eval'd strings
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
P=spike-cable-up
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
die() { echo "cable-up-in-docker: $*" >&2; exit 1; }
tmp=$(mktemp -d); trap 'docker rm -f $P >/dev/null 2>&1; rm -rf "$tmp"' EXIT
docker rm -f $P >/dev/null 2>&1

case $(uname -m) in x86_64) A=amd64 ;; aarch64|arm64) A=arm64 ;; *) die "arch $(uname -m)" ;; esac
bash "$here/../win-cable/test/go.sh" build -trimpath -o "bin/sekivm-cable-linux-$A" . || die "go build"
bin=$here/../win-cable/bin/sekivm-cable-linux-$A

# the zone VM's seed, as run.sh makes it
echo "ssh-ed25519 AAAA test" > "$tmp/k.pub"
CABLE=vsock WIRE=1 ONEVM=1 CABLE_GUEST_BIN=$bin python3 "$here/kit.py" seed --work "$tmp/w" --vm zone \
  --pubkey "$tmp/k.pub" --hosts 192.0.2.1 --listen-port 1 || die "kit.py seed"
mkdir -p "$tmp/root"
python3 - "$tmp/w/vm/zone/seed/user-data" "$tmp/root" <<'EOF' || die "unpack write_files"
import base64, json, os, sys
d = json.loads(open(sys.argv[1]).read().split("\n", 1)[1])
for f in d["write_files"]:
    p = os.path.join(sys.argv[2], f["path"].lstrip("/"))
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "wb") as o:
        o.write(base64.b64decode(f["content"]))
    os.chmod(p, int(f["permissions"], 8))
print(json.dumps(d["runcmd"]))
EOF

mkdir -p "$tmp/shims"
cat > "$tmp/shims/blkid" <<'EOF'
#!/bin/sh
[ "$*" = "-t TYPE=iso9660 -o device" ] && echo /dev/fake-seed
EOF
cat > "$tmp/shims/mount" <<'EOF'
#!/bin/sh
# mount -o ro /dev/fake-seed <dir>: the seed directory's files
[ "$1 $2 $3" = "-o ro /dev/fake-seed" ] || { echo "mount: unexpected $*" >&2; exit 32; }
cp -a /seed/. "$4/"
EOF
printf '#!/bin/sh\nexit 0\n' > "$tmp/shims/umount"
printf '#!/bin/sh\nexit 0\n' > "$tmp/shims/modprobe"
printf '#!/bin/sh\necho "(journal)"\n' > "$tmp/shims/journalctl"
cat > "$tmp/shims/systemctl" <<'EOF'
#!/bin/bash
# enable [-q] --now sekivm-fwd@<dev>.service ...: the unit's forwarder, over unix:/s/<dev>.sock
echo "systemctl $*" >> /s/systemctl.log
case $1 in
  daemon-reload) exit 0 ;;
  is-active) echo active; exit 0 ;;
  enable)
    shift
    for u in "$@"; do
      case $u in sekivm-fwd@*.service) ;; *) continue ;; esac
      dev=${u#sekivm-fwd@}; dev=${dev%.service}
      # shellcheck disable=SC1090
      . "/etc/sekivm/$dev.env"
      grep -q 'ExecStart=/usr/local/bin/sekivm-cable fwd -connect vsock:2:${PORT} -dev %i -mac ${MAC} -addr=${ADDR} -mtu ${MTU} -state /run/sekivm/fwd-%i.state' \
        /etc/systemd/system/sekivm-fwd@.service || { echo "unexpected unit file" >&2; exit 1; }
      echo "$dev port $PORT mac $MAC addr ${ADDR:-none} mtu $MTU" >> /s/units.log
      mkdir -p /run/sekivm
      setsid /usr/local/bin/sekivm-cable fwd -connect "unix:/s/$dev.sock" -dev "$dev" -mac "$MAC" -addr="$ADDR" -mtu "$MTU" \
        -state "/run/sekivm/fwd-$dev.state" >> "/s/fwd-$dev.log" 2>&1 < /dev/null &
    done ;;
esac
exit 0
EOF
chmod 755 "$tmp/shims"/*
mkdir -p "$tmp/s"

mkdir -p "$tmp/ctx"
cat > "$tmp/ctx/Dockerfile" <<'EOF'
FROM debian:trixie
RUN apt-get -qq update && DEBIAN_FRONTEND=noninteractive apt-get -qq install -y --no-install-recommends iproute2 >/dev/null \
 && rm -rf /var/lib/apt/lists/* && mkdir -p /etc/systemd/system /etc/modules-load.d
EOF
docker build --network host -q -t $P "$tmp/ctx" >/dev/null || die "docker build"
docker run -d --name $P --network none --cap-add NET_ADMIN --device /dev/net/tun \
  -v "$tmp/root/opt/spike:/opt/spike:ro" -v "$tmp/root/etc/spike:/etc/spike:ro" \
  -v "$tmp/w/vm/zone/seed:/seed:ro" -v "$tmp/shims:/shims:ro" -v "$tmp/s:/s" \
  $P sleep infinity >/dev/null || die "docker run"
# the Mac's side: a relay per wire (the gw VM's end stays unconnected)
docker exec $P sh -c 'install -m 0755 /seed/sekivm-cable /usr/local/bin/relay-bin && for w in a b; do
  setsid relay-bin relay -a /s/gw-$w.sock -b /s/wire-$w.sock -name-b zone -stats /s/relay-$w.json >> /s/relay-$w.log 2>&1 < /dev/null &
done; sleep 1'

docker exec $P env PATH="/shims:$PATH" bash /opt/spike/cable-up.sh > "$tmp/out.log" 2>&1; rc=$?
rows=$(docker exec $P cat /var/log/spike.log 2>/dev/null)
printf '%s\n' "$rows"
check "cable-up.sh exits 0" '[ $rc = 0 ]'
check "rows: both wires up and connected" 'echo "$rows" | grep -q "^SPIKE RESULT zone.cable.a PASS TAP wire-a (02:5e:c0:00:01:02) <-> vsock 2:1024, connected" && echo "$rows" | grep -q "^SPIKE RESULT zone.cable.b PASS TAP wire-b (02:5e:c0:00:02:02) <-> vsock 2:1026, connected"'
check "sekivm-cable installed from the seed" 'docker exec $P cmp /seed/sekivm-cable /usr/local/bin/sekivm-cable'
check "one unit per wire, with its port and MAC; the bootstrap address on wire a only" 'grep -qx "wire-a port 1024 mac 02:5e:c0:00:01:02 addr 10.100.1.2/24 mtu 65520" "$tmp/s/units.log" && grep -qx "wire-b port 1026 mac 02:5e:c0:00:02:02 addr none mtu 65520" "$tmp/s/units.log"'
check "the TAPs have the wires' MACs (if_by_mac finds them)" 'docker exec $P sh -c ". /opt/spike/common.sh; [ \"\$(if_by_mac 02:5e:c0:00:01:02)\" = wire-a ] && [ \"\$(if_by_mac 02:5e:c0:00:02:02)\" = wire-b ]"'
check "the bootstrap: 10.100.1.2/24 on wire-a, default route via 10.100.1.1, resolver 10.100.1.1" 'docker exec $P sh -c "ip -4 -o addr show dev wire-a | grep -q 10.100.1.2/24 && ip route show default | grep -q \"via 10.100.1.1 dev wire-a\" && grep -qx \"nameserver 10.100.1.1\" /etc/resolv.conf"'
check "the relays see the zone's ends" 'sleep 1.2; grep -q "\"b_connected\":true" "$tmp/s/relay-a.json" && grep -q "\"b_connected\":true" "$tmp/s/relay-b.json"'
check "units enabled (back after a restart), modules listed for boot" 'grep -q "enable -q --now sekivm-fwd@wire-a.service sekivm-fwd@wire-b.service" "$tmp/s/systemctl.log" && docker exec $P grep -qx vmw_vsock_virtio_transport /etc/modules-load.d/spike-cable.conf'
if [ $fails != 0 ]; then echo "--- cable-up.sh output"; cat "$tmp/out.log"; tail -n 5 "$tmp"/s/*.log; fi
echo "cable-up-in-docker: $fails failed"
[ $fails = 0 ]
