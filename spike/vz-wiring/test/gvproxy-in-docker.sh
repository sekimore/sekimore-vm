#!/bin/bash
# Linux check of the gw VM's user-space WAN (Issue #12) without vz: gvproxy for Linux from the
# release run.sh pins for the Mac, started with kit.py's gvproxy-config; test/vfkit-tap.py in place
# of vfkit (a TAP device on gvproxy's unixgram socket, "VFKT" first); a network namespace "vm"
# with that TAP in place of the gw VM. In one privileged container:
#   - DHCP (lease, router, DNS), DNS, https out, one download (Mbit/s)
#   - run.sh's positive controls: a listener on the host's own address, gvproxy's gateway :80
#   - what the config turns off: the host-loopback mapping (GV_HOST -> 127.0.0.1), and the
#     forwarder API on the gateway without the token; raw SYNs (test/raw-syn.py) to 127.0.0.1,
#     0.0.0.0 and GV_HOST, which a hostile guest root can send whatever its routes say
#   - the same with gvproxy's defaults (no config file): both holes open (the controls)
# Needs docker with --privileged. GVPROXY_LINUX=<file> skips the download.
#   bash test/gvproxy-in-docker.sh [clean]
set -u
here=$(cd "$(dirname "$0")/.." && pwd)
C=spike-gvproxy
cleanup() { docker rm -f $C >/dev/null 2>&1; }
cleanup; [ "${1:-}" = clean ] && exit 0
die() { echo "gvproxy-in-docker: $*" >&2; exit 1; }

# the same release as run.sh's GVPROXY_VERSION; sha256 from its sha256sums asset
GV_VER=v0.9.1
case $(uname -m) in
  x86_64) a=amd64; sum=57130c0ca7f7d26e6980a8065afb097b7081bda81f866c87357b3eb614b8b4e3 ;;
  aarch64|arm64) a=arm64; sum=f5aa87a85f24d644b9533db705d874409d4ac4729e3d28e9f3c17928ab816300 ;;
  *) die "no gvproxy build for $(uname -m)" ;;
esac
bin=${GVPROXY_LINUX:-}
if [ -z "$bin" ]; then
  cache=${XDG_CACHE_HOME:-$HOME/.cache}/sekimore-vm-spike
  bin=$cache/gvproxy-linux-$a-$GV_VER
  if [ ! -f "$bin" ]; then
    mkdir -p "$cache"
    curl -fsSL --retry 3 -o "$bin.part" \
      "https://github.com/containers/gvisor-tap-vsock/releases/download/$GV_VER/gvproxy-linux-$a" \
      || die "gvproxy download failed"
    [ "$(sha256sum "$bin.part" | cut -d' ' -f1)" = "$sum" ] || { rm -f "$bin.part"; die "gvproxy sha256 mismatch"; }
    mv "$bin.part" "$bin"
  fi
fi

docker build -q -t spike-gvproxy-test - >/dev/null <<'EOF' || die "build spike-gvproxy-test"
FROM debian:trixie
RUN apt-get -qq update && apt-get -qq install -y --no-install-recommends \
      python3 iproute2 curl ca-certificates netcat-openbsd busybox procps >/dev/null \
    && rm -rf /var/lib/apt/lists/*
EOF
docker run -d --name $C --privileged spike-gvproxy-test sleep infinity >/dev/null || die "docker run"
docker exec $C mkdir -p /kit/test
docker cp "$here/kit.py" $C:/kit/kit.py
docker cp "$here/test/vfkit-tap.py" $C:/kit/test/vfkit-tap.py
docker cp "$here/test/raw-syn.py" $C:/kit/test/raw-syn.py
docker cp "$bin" $C:/usr/local/bin/gvproxy
docker exec $C chmod 755 /usr/local/bin/gvproxy

out=$(docker exec -i -e NET_URL="${NET_URL:-https://deb.debian.org/debian/dists/trixie/main/Contents-all.gz}" $C bash -s <<'EOF'
set -u
exec 2>/tmp/inner.err   # nc -z reports successes on stderr
row() { echo "$1 $2 $3"; }
gv=$(python3 /kit/kit.py gvproxy-addrs); gwip=${gv%% *}; hostip=${gv##* }; vmip=$(echo "$gv" | cut -d' ' -f2)
vm() { ip netns exec vm "$@"; }
[ -e /dev/net/tun ] || { mkdir -p /dev/net; mknod /dev/net/tun c 10 200; }
ip netns add vm; ip -n vm link set lo up
mkdir -p /etc/netns/vm
eip=$(ip -4 -o addr show dev eth0 | awk '{ split($4, a, "/"); print a[1]; exit }')
python3 /kit/kit.py listen "$eip" 18080 > /tmp/listen-addr.log 2>&1 &
python3 /kit/kit.py listen 127.0.0.1 18081 > /tmp/listen-lo.log 2>&1 &
cat > /udhcpc.sh <<'S'
#!/bin/sh
case $1 in bound|renew)
  ip addr flush dev "$interface"; ip addr add "$ip/$subnet" dev "$interface"
  ip route add default via "$router" dev "$interface"
  echo "nameserver ${dns%% *}" > /etc/netns/vm/resolv.conf
  echo "$ip $router ${dns%% *} mtu=$(cat /sys/class/net/$interface/mtu)" > /run/lease ;;
esac
S
chmod 755 /udhcpc.sh
sleep 1

# start <ours|default>: gvproxy, the TAP on its socket, DHCP in the vm netns
start() {
  pkill -f vfkit-tap.py; pkill -x gvproxy; sleep 1
  ip -n vm link del wan0 2>/dev/null
  rm -rf /run/gv /run/lease; mkdir -p /run/gv
  if [ "$1" = ours ]; then
    head -c 32 /dev/urandom | base64 | tr -d '\n' > /run/gv/token; chmod 600 /run/gv/token
    python3 /kit/kit.py gvproxy-config --sock /run/gv/wan.sock --token /run/gv/token --log-file /run/gv/log > /run/gv/config.json
    gvproxy -config /run/gv/config.json > /run/gv/out 2>&1 &
  else
    gvproxy -listen-vfkit unixgram:///run/gv/wan.sock -ssh-port -1 -log-file /run/gv/log > /run/gv/out 2>&1 &
  fi
  for _ in $(seq 50); do [ -S /run/gv/wan.sock ] && break; sleep 0.2; done
  [ -S /run/gv/wan.sock ] || { row FAIL "$1.gvproxy" "no socket: $(tail -n 3 /run/gv/out /run/gv/log | tr '\n' ' ')"; return 1; }
  python3 /kit/test/vfkit-tap.py /run/gv/wan.sock wan0 02:5e:c0:00:00:01 vm > /run/gv/tap.log 2>&1 &
  for _ in $(seq 50); do ip -n vm link show wan0 >/dev/null 2>&1 && break; sleep 0.2; done
  ip -n vm link set wan0 up
  vm busybox udhcpc -i wan0 -n -q -t 5 -s /udhcpc.sh >/dev/null 2>&1
  [ -s /run/lease ] || { row FAIL "$1.dhcp" "no lease: $(tail -n 3 /run/gv/log | tr '\n' ' ')"; return 1; }
}

# ---- kit.py's config ----
start ours || exit 0
row INFO ours.version "$(gvproxy -version)"
read -r lip lrouter ldns lmtu < /run/lease
if [ "$lip $lrouter $ldns" = "$vmip $gwip $gwip" ]; then row PASS ours.dhcp "lease $lip router $lrouter dns $ldns $lmtu (static lease for the WAN MAC)"
else row FAIL ours.dhcp "lease $lip router $lrouter dns $ldns, want $vmip $gwip $gwip"; fi
if a=$(vm getent hosts deb.debian.org); then row PASS ours.dns "deb.debian.org -> $(echo "$a" | awk '{ print $1; exit }') via $ldns"
else row FAIL ours.dns "deb.debian.org did not resolve via $ldns"; fi
c=$(vm curl -sS -m 20 -o /dev/null -w '%{http_code}' https://deb.debian.org/debian/ 2>&1)
if [ "$c" = 200 ]; then row PASS ours.https "https://deb.debian.org/debian/ 200 through gvproxy"; else row FAIL ours.https "$c"; fi
s=$(vm curl -sS -m 60 -o /dev/null -w '%{speed_download} %{size_download}' "$NET_URL" 2>&1)
row INFO ours.download "$(echo "$s" | awk 'NF == 2 { printf "%.0f Mbit/s (%.1f MB)", $1 * 8 / 1e6, $2 / 1e6; exit } { print }')"
if vm nc -z -w 5 "$eip" 18080; then row PASS ours.control.host-listener "the guest reaches a listener on the host's own address $eip:18080"
else row FAIL ours.control.host-listener "the guest cannot reach $eip:18080"; fi
if vm nc -z -w 5 "$gwip" 80; then row PASS ours.control.gateway80 "the guest reaches gvproxy's $gwip:80"
else row FAIL ours.control.gateway80 "the guest cannot reach $gwip:80"; fi
c=$(vm curl -s -m 5 -o /dev/null -w '%{http_code}' "http://$gwip/services/forwarder/all")
if [ "$c" = 401 ]; then row PASS ours.api "GET /services/forwarder/all: 401 without the token"; else row FAIL ours.api "GET /services/forwarder/all: $c"; fi
c=$(vm curl -s -m 5 -o /dev/null -w '%{http_code}' -X POST -d '{"local":"127.0.0.1:18090","remote":":22"}' "http://$gwip/services/forwarder/expose")
if [ "$c" = 401 ] && ! nc -z -w 2 127.0.0.1 18090; then row PASS ours.api.expose "POST expose 127.0.0.1:18090: $c, nothing listens there"
else row FAIL ours.api.expose "POST expose: $c"; fi
nc -z -w 2 127.0.0.1 18081 || row FAIL ours.lo-listener "the loopback listener is not up"
if vm nc -z -w 5 "$hostip" 18081; then row FAIL ours.host-loopback "reached the host's 127.0.0.1:18081 via $hostip"
else row PASS ours.host-loopback "$hostip:18081 not reachable (mapping off; ARP: $(vm ip neigh show "$hostip" | awk '{ print $NF }'))"; fi
# A guest root can send any frame: a raw SYN to the gateway's MAC for 127.0.0.1, 0.0.0.0 (both
# reach loopback listeners when dialled) and GV_HOST (no ARP needed). The first SYN, to the host's
# own address, shows the probe works.
gwmac=$(python3 -c 'import json; print(json.load(open("/run/gv/config.json"))["stack"]["gatewayMacAddress"])')
raw() { vm python3 /kit/test/raw-syn.py wan0 "$vmip" "$1" "$2" "$gwmac"; }
lo_conns() { grep -c 'connection from' /tmp/listen-lo.log; }
if [ "$(raw "$eip" 18080)" = synack ]; then row PASS ours.raw.control "a raw SYN to $eip:18080 gets a SYN-ACK"
else row FAIL ours.raw.control "no SYN-ACK from $eip:18080: the raw probes below prove nothing"; fi
for d in 127.0.0.1 0.0.0.0 "$hostip"; do
  n=$(lo_conns); r=$(raw "$d" 18081); sleep 1
  if [ "$r" = none ] && [ "$(lo_conns)" = "$n" ]; then row PASS "ours.raw.$d" "a raw SYN to $d:18081: no SYN-ACK, the host's 127.0.0.1:18081 saw nothing"
  else row FAIL "ours.raw.$d" "a raw SYN to $d:18081: $r, host loopback connections $n -> $(lo_conns)"; fi
done

# ---- gvproxy's defaults (no config file) ----
start default || exit 0
read -r lip lrouter ldns lmtu < /run/lease
row INFO default.dhcp "lease $lip router $lrouter dns $ldns $lmtu"
# the controls for ours.host-loopback and ours.api.expose: the defaults do open both
if vm nc -z -w 5 "$hostip" 18081; then row PASS default.host-loopback "reached the host's 127.0.0.1:18081 via $hostip"
else row FAIL default.host-loopback "$hostip:18081 not reachable: ours.host-loopback proves nothing"; fi
c=$(vm curl -s -m 5 -o /dev/null -w '%{http_code}' -X POST -d '{"local":"127.0.0.1:18090","remote":":22"}' "http://$gwip/services/forwarder/expose")
if [ "$c" = 200 ] && nc -z -w 2 127.0.0.1 18090; then row PASS default.api.expose "POST expose: $c, and 127.0.0.1:18090 now listens on the host"
else row FAIL default.api.expose "POST expose: $c, nothing listens: ours.api.expose proves nothing"; fi
EOF
)
echo "$out" | awk '{ s = $1; n = $2; $1 = $2 = ""; printf "%-5s %-26s %s\n", s, n, substr($0, 3) }'
f=$(echo "$out" | grep -c '^FAIL')
p=$(echo "$out" | grep -c '^PASS')
cleanup
echo "gvproxy-in-docker: $p PASS, $f FAIL"
[ "$f" = 0 ] && [ "$p" -ge 14 ]
