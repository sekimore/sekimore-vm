#!/bin/bash
# Runs once on an app VM (cloud-init runcmd). The VM's only NIC is the cable to its gateway, so
# apt, Docker Hub and the nested dev containers all go through sekimore-gw. Ends with
# "SPIKE <vm>.done ..." whatever happened.
# Env (/etc/spike/env): SPIKE_VM LAN_MAC GW OTHER_APP OTHER_GW HOSTS MAC_LISTEN_PORT ALLOWED DENIED DEV_VSOCK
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

# The cable: one socketpair between two vfkit processes. Check L2/L3 before blaming the gateway.
lan_if=$(if_by_mac "$LAN_MAC") || fail cable "no NIC with MAC $LAN_MAC"
if wait_for 30 ping -c 1 -W 1 "$GW"; then
  res cable PASS "$lan_if reaches the gateway $GW"
else
  neigh=$(ip neigh show "$GW" dev "$lan_if" | tr '\n' ' ')
  fail cable "$lan_if: no ping reply from $GW (neighbour: ${neigh:-none})"
fi

t=$(up)
if apt_install docker.io docker-cli bind9-dnsutils; then
  res apt PASS "docker.io bind9-dnsutils via the gateway in $(since "$t")s"
else
  fail apt "apt-get through the gateway failed"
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
$(GW=$GW OTHER_APP=$OTHER_APP OTHER_GW=$OTHER_GW HOST=$h ALLOWED=$ALLOWED DENIED=$DENIED sh /opt/spike/wiring-test.sh 2>&1)
EOF
    first=
  done
  # 16 checks for the first host + 5 deny.host checks per further host
  nhosts=$(echo "$HOSTS" | wc -w)
  want=$((16 + 5 * (nhosts - 1)))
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

while read -r name usage; do
  res "mem.$name" INFO "$usage"
done <<EOF
$(docker stats --no-stream --format '{{.Name}} {{.MemUsage}}')
EOF
res mem.vm INFO "$(free -m | awk '/^Mem:/ { print "used " $3 " MiB of " $2 }')"

state=ok
