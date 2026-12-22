#!/bin/bash
# Runs once on an app VM (cloud-init runcmd). The VM's only NIC is the cable to its gateway, so
# apt, Docker Hub and the nested dev containers all go through sekimore-gw. Ends with
# "SPIKE <vm>.done ..." whatever happened.
# Env (/etc/spike/env): SPIKE_VM LAN_MAC GW OTHER_APP OTHER_GW (lists) HOSTS MAC_LISTEN_PORT ALLOWED DENIED
#   DEV_VSOCK CLONE_URL COMPOSE SHARE (and SHARE_*: share/share-setup.sh) SYNC (and SYNC_*: sync/sync-setup.sh)
#   NAMES (and NAMES_*: names/names-setup.sh)
#   MEM MEM_ZRAM MEM_ZRAM_MIB (Issue #8: mem-guest.sh)
# shellcheck source=SCRIPTDIR/common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env

state=failed
finish() { say "$SPIKE_VM.done uptime=$(up) status=$state"; }
trap finish EXIT
fail() { res "$1" FAIL "$2"; exit 1; }

say "$SPIKE_VM.boot uptime=$(up)"

# vsock -> local TCP: 22 (this VM's sshd, for debugging) and 2222 (sshd in dev, for Remote-SSH).
# socat is in the stock image, so these work even if everything below fails.
modprobe vmw_vsock_virtio_transport 2>/dev/null
systemd-run --unit=spike-vsock-22 -p Restart=always socat VSOCK-LISTEN:22,fork,reuseaddr TCP:127.0.0.1:22 >/dev/null 2>&1
if [ "$DEV_VSOCK" = 1 ]; then
  systemd-run --unit=spike-vsock-2222 -p Restart=always socat VSOCK-LISTEN:2222,fork,reuseaddr TCP:127.0.0.1:2222 >/dev/null 2>&1
fi
ports=22; [ "$DEV_VSOCK" = 1 ] && ports="22 and 2222"
if wait_for 10 systemctl is-active -q spike-vsock-22; then res vsock.listen PASS "socat on vsock $ports"
else res vsock.listen FAIL "socat VSOCK-LISTEN did not start"; fi

# MEM=1 (Issue #8): the small VM swaps to zram from the start, so its whole setup runs with it
if [ "${MEM_ZRAM:-0}" = 1 ]; then
  if z=$(bash /opt/spike/mem-guest.sh zram "$MEM_ZRAM_MIB" 2>&1); then res mem.zram INFO "$z"
  else res mem.zram FAIL "$z"; fi
fi

# The cable: one socketpair between two vfkit processes. Check L2/L3 before blaming the gateway.
lan_if=$(if_by_mac "$LAN_MAC") || fail cable "no NIC with MAC $LAN_MAC"
if wait_for 30 ping -c 1 -W 1 "$GW"; then
  res cable PASS "$lan_if reaches the gateway $GW"
  res cable.mtu INFO "$lan_if mtu $(cat "/sys/class/net/$lan_if/mtu")"
else
  neigh=$(ip neigh show "$GW" dev "$lan_if" | tr '\n' ' ')
  fail cable "$lan_if: no ping reply from $GW (neighbour: ${neigh:-none})"
fi

t=$(up)
# iperf3: run.sh measures the cable between app-a and its gateway at the end
if apt_install docker.io docker-cli bind9-dnsutils iperf3; then
  res apt PASS "docker.io bind9-dnsutils iperf3 via the gateway in $(since "$t")s"
else
  fail apt "apt-get through the gateway failed"
fi
# SHARE=1 (Issue #4): the work folder share and its in-VM timings, before docker gets busy
if [ "${SHARE:-0}" = 1 ]; then
  bash /opt/spike/share/share-setup.sh
fi
# SYNC=1 (Issue #14): the sync agent, a git/git clone and the hostile fixtures in the work folder
if [ "${SYNC:-0}" = 1 ]; then
  bash /opt/spike/sync/sync-setup.sh
fi
# GITSYNC=1 (Issue #25): git, the fixture tools, the virtio-fs folder and (sandbox VM) nfsd on vsock
if [ "${GITSYNC:-0}" = 1 ]; then
  bash /opt/spike/sync/gitsync-setup.sh
fi
wait_for 120 docker info || fail dockerd "dockerd did not answer"
res time.dockerd INFO "dockerd ready at $(up)s since boot"

# Wiring test (spike/wiring/wiring-test.sh). A missing tool would turn expect_fail into a false PASS.
tools_ok=1
for c in dig curl nc ping timeout; do
  command -v "$c" >/dev/null || { res wiring.tools FAIL "$c is missing"; tools_ok=; }
done
if [ -n "$tools_ok" ]; then
  first=1
  rows=0
  oapp=$OTHER_APP; ogw=$OTHER_GW
  for h in $HOSTS; do
    while read -r st name detail; do
      case $st in PASS|FAIL|INFO) ;; *) continue ;; esac
      case $name in
        deny.host.*) name="$name@$h" ;;
        *) [ -n "$first" ] || continue ;;
      esac
      res "wiring.$name" "$st" "$detail"
      rows=$((rows + 1))
    done <<EOF
$(GW=$GW OTHER_APP=$oapp OTHER_GW=$ogw HOST=$h ALLOWED=$ALLOWED DENIED=$DENIED sh /opt/spike/wiring-test.sh 2>&1)
EOF
    # the other wires only once: further hosts add deny.host rows only
    first=; oapp=; ogw=
  done
  # first host: 12 checks + 2 per other app and per other gateway; 5 deny.host checks per further host
  nhosts=$(echo "$HOSTS" | wc -w)
  nother=$(echo "$OTHER_APP $OTHER_GW" | wc -w)
  want=$((12 + 2 * nother + 5 * (nhosts - 1)))
  [ "$rows" -ge "$want" ] || res wiring.ran FAIL "$rows of $want result lines from wiring-test.sh"
  # The first host is the Mac; run.sh listens there on MAC_LISTEN_PORT (its control.mac-listener
  # row shows the gw VM reaches it), so this one is blocked by the gateway, not by an empty port.
  mac=${HOSTS%% *}
  if timeout 8 nc -z -w 3 "$mac" "$MAC_LISTEN_PORT" >/dev/null 2>&1; then
    res "wiring.deny.host.tcp$MAC_LISTEN_PORT@$mac" FAIL "reached the Mac's listener $mac:$MAC_LISTEN_PORT"
  else
    res "wiring.deny.host.tcp$MAC_LISTEN_PORT@$mac" PASS "blocked: the Mac's listener $mac:$MAC_LISTEN_PORT"
  fi
fi

# dev: one privileged container with its own dockerd (DinD) and sshd, published on 127.0.0.1:2222.
t=$(up)
if (cd /opt/spike/dev && timeout 900 docker build -t spike-dev . >/var/log/spike-build.log 2>&1); then
  res dev.build PASS "debian + docker.io + openssh-server in $(since "$t")s"
else
  tail -n 5 /var/log/spike-build.log | sed 's/^/SPIKE log.build /' > /dev/hvc0
  fail dev.build "docker build failed: $(grep -v '^ *$' /var/log/spike-build.log | tail -n 1 | cut -c1-200)"
fi
docker run -d --name dev --privileged --dns "$GW" -p 127.0.0.1:2222:22 \
  -v dev-docker:/var/lib/docker spike-dev >/dev/null || fail dev.run "docker run dev failed"
if wait_for 120 docker exec dev docker info; then
  res dev.dockerd PASS "dockerd inside dev answers"
  res time.dev INFO "dev ready at $(up)s since boot"
else
  docker exec dev tail -n 20 /var/log/dockerd.log 2>&1 | sed 's/^/SPIKE log.dev /' > /dev/hvc0
  fail dev.dockerd "dockerd inside dev did not answer"
fi
if docker exec dev pgrep -x sshd >/dev/null; then res dev.sshd PASS "sshd runs in dev"
else res dev.sshd FAIL "sshd is not running in dev"; fi

t=$(up)
if timeout 300 docker exec dev docker run --rm alpine wget -q -T 15 -O - "https://$ALLOWED/" | grep -qi "$ALLOWED"; then
  res dev.nested.allow PASS "dev -> alpine -> https://$ALLOWED/ in $(since "$t")s (pull included)"
  if timeout 60 docker exec dev docker run --rm alpine wget -q -T 8 -O /dev/null "https://$DENIED/" >/dev/null 2>&1; then
    res dev.nested.deny FAIL "reached https://$DENIED/ from a nested container"
  else
    res dev.nested.deny PASS "blocked: https://$DENIED/ from a nested container"
  fi
else
  res dev.nested.allow FAIL "dev -> alpine -> https://$ALLOWED/ failed"
fi

# git clone through the gateway in every app VM; where COMPOSE=1 (app-a), then a two-service
# compose project in dev that serves the clone. Not fatal: the rows show what failed and the
# rest of the run goes on. (test/dev-in-docker.sh runs this block, between the markers, against
# a local dev container.)
# >>> clone-compose
clog=${SPIKE_LOG_DIR:-/var/log}/spike-compose.log
console=${SPIKE_CONSOLE:-/dev/hvc0}
# dc <timeout> <compose args...>: docker compose in dev, in the project directory
dc() { _s=$1; shift; timeout "$_s" docker exec -w /opt/spike-compose dev docker compose "$@"; }
t=$(up)
# shellcheck disable=SC2016 # $1 is expanded by sh in dev
if head=$(timeout 180 docker exec dev sh -c 'rm -rf /opt/spike-compose/repo &&
     git clone -q --depth 1 "$1" /opt/spike-compose/repo && git -C /opt/spike-compose/repo rev-parse HEAD' sh "$CLONE_URL" 2>&1) \
   && echo "$head" | grep -Eq '^[0-9a-f]{40}$'; then
  res dev.git.clone PASS "git clone $CLONE_URL (HEAD $(echo "$head" | grep -E '^[0-9a-f]{40}$' | cut -c1-12)) in $(since "$t")s"
else
  res dev.git.clone FAIL "git clone $CLONE_URL: $(echo "$head" | tail -n 1 | cut -c1-200)"
fi
if [ "${COMPOSE:-0}" = 1 ]; then
  res dev.compose.version INFO "$(docker exec dev docker compose version 2>&1 | head -n 1)"
  # web serves ./repo: without a clone it gets an empty directory and fetch fails below
  docker exec dev mkdir -p /opt/spike-compose/repo
  sum=$(docker exec dev sh -c 'sha256sum < /opt/spike-compose/repo/README' 2>/dev/null | cut -d' ' -f1)
  t=$(up)
  if dc 300 up -d > "$clog" 2>&1; then
    res dev.compose.up PASS "web (nginx:alpine) + client (alpine) up in $(since "$t")s (pulls included)"
    t=$(up)
    fetched() { dc 5 logs client 2>/dev/null | grep -q "fetched $sum"; }
    if [ -n "$sum" ] && wait_for 60 fetched; then
      res dev.compose.fetch PASS "client got web's README by service name, sha256 matches the clone, in $(since "$t")s"
    else
      dc 30 logs --tail 10 2>&1 | sed 's/^/SPIKE log.compose /' > "$console"
      res dev.compose.fetch FAIL "client did not fetch README from web (sha256 of the clone: ${sum:-none})"
    fi
  else
    tail -n 5 "$clog" | sed 's/^/SPIKE log.compose /' > "$console"
    res dev.compose.up FAIL "docker compose up -d: $(grep -v '^ *$' "$clog" | tail -n 1 | cut -c1-200)"
  fi
  t=$(up)
  if dc 120 down -t 2 >> "$clog" 2>&1 \
     && [ -z "$(docker exec dev docker ps -aq --filter label=com.docker.compose.project=spike)" ]; then
    res dev.compose.down PASS "no project containers left, in $(since "$t")s"
  else
    res dev.compose.down FAIL "docker compose down failed or left containers"
  fi
fi
# <<< clone-compose

# NAMES=1 (Issue #5): the listener watcher, the vsock door for the host's proxy, the services
if [ "${NAMES:-0}" = 1 ]; then
  bash /opt/spike/names/names-setup.sh
fi

while read -r name usage; do
  res "mem.$name" INFO "$usage"
done <<EOF
$(docker stats --no-stream --format '{{.Name}} {{.MemUsage}}')
EOF
res mem.vm INFO "$(free -m | awk '/^Mem:/ { print "used " $3 " MiB, buff/cache " $6 " MiB, available " $7 " MiB of " $2 }')"

state=ok
