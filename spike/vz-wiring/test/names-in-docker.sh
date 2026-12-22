#!/bin/bash
# NAMES=1 (Issue #5) with containers in place of the VMs and the Mac, no vz:
#   dev   the real dev image (guest/dev), privileged, its own dockerd (DinD), nginx:alpine loaded
#   vm    privileged, the host's pid and network namespace (as the VM's root sees its own):
#         runs guest/names/names-setup.sh for real (names-agent.py watch, socat in front of
#         names-agent.py serve, on a unix socket instead of vsock), and starts the services in dev
#   mac   names.py proxy and the checks, in a network namespace of its own; it reaches the vm
#         only through the unix socket (a shared directory)
# A second project (app-b) is test/fake-names-agent.py; a third (app-x) is the hostile one.
#   bash test/names-in-docker.sh
# shellcheck disable=SC2016 # the checks are eval'd strings
set -u
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
id=$$
dev=spike-names-dev-$id
vm=spike-names-vm-$id
mac=spike-names-mac-$id
img=spike-names-test
tmp=$(mktemp -d)
chmod 755 "$tmp"
ports="web:38480 dev:38482 v6:38483 vmroot:38484 late:38485"
die() { echo "names-in-docker: $*" >&2; exit 1; }
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
  # --pid host: removing the container does not stop what names-setup.sh started in it
  docker exec "$vm" sh -c 'for f in /run/spike-names-*/*.pid; do kill "$(cat "$f")"; done' >/dev/null 2>&1
  docker rm -f "$dev" "$vm" "$mac" >/dev/null 2>&1
  docker volume rm "$dev-docker" >/dev/null 2>&1
  docker run --rm -v "$tmp:/t" debian:trixie rm -rf /t/run /t/log >/dev/null 2>&1
  rm -rf "$tmp"
}
trap cleanup EXIT
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
docker image inspect nginx:alpine >/dev/null 2>&1 || die "no local nginx:alpine (docker pull nginx:alpine)"

docker build -q -t "$img" - >/dev/null <<'DOCKERFILE' || die "build $img"
FROM debian:trixie
RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
    python3 socat curl docker-cli procps iproute2 >/dev/null && rm -rf /var/lib/apt/lists/*
DOCKERFILE
mkdir -p "$tmp/dev"
cp "$kit/guest/dev/Dockerfile" "$kit/guest/dev/entry.sh" "$kit/guest/dev/compose.yaml" "$tmp/dev/"
echo "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFakeKeyForTest test" > "$tmp/dev/authorized_keys"
docker build -q -t spike-dev-test "$tmp/dev" >/dev/null || die "build dev"
docker run -d --name "$dev" --privileged -v "$dev-docker:/var/lib/docker" spike-dev-test >/dev/null || die "run dev"
for _ in $(seq 60); do docker exec "$dev" docker info >/dev/null 2>&1 && break; sleep 1; done
docker save nginx:alpine | docker exec -i "$dev" docker load -q >/dev/null || die "loading nginx:alpine into dev"

mkdir -p "$tmp/run" "$tmp/log"
chmod 777 "$tmp/run" "$tmp/log"
docker run -d --name "$vm" --privileged --pid host --network host \
  -v /var/run/docker.sock:/var/run/docker.sock -v "$kit:/kit:ro" -v "$tmp:/t" "$img" sleep infinity >/dev/null || die "run vm"
docker run -d --name "$mac" -v "$kit:/kit:ro" -v "$tmp:/t" "$img" sleep infinity >/dev/null || die "run mac"
docker exec "$vm" sh -c 'mkdir -p /opt/spike && cp -r /kit/guest/. /opt/spike/' || die "copy guest"

# the VM side, for real (systemd-less: names-setup.sh starts its units as background processes)
t=$(date +%s)
docker exec -e SPIKE_VM=app-a -e NAMES_PORTS="$ports" -e NAMES_UNIX=/t/run/app-a-7100.sock -e NAMES_DEV="$dev" \
  -e NAMES_RUN="/run/spike-names-$id" "$vm" bash /opt/spike/names/names-setup.sh
echo "names-setup.sh took $(( $(date +%s) - t ))s"
docker exec "$vm" cat /var/log/spike.log | grep 'RESULT app-a.names' | sed 's/.*RESULT //' | tee "$tmp/guest.txt"
g() { grep -q "^app-a.names.$1 $2 " "$tmp/guest.txt"; }
check "guest: watcher up" 'g watch PASS'
check "guest: docker run -p in dev seen in dev's namespace" 'g detect.web PASS'
check "guest: a process in dev on 127.0.0.1 seen" 'g detect.dev PASS'
check "guest: a process in dev on ::1 seen (tcp6)" 'g detect.v6 PASS'
check "guest: a process in the VM seen in the VM's namespace" 'grep -q "^app-a.names.detect.vmroot INFO .*seen in the VM" "$tmp/guest.txt"'
check "guest: ready" 'docker exec "$vm" grep -q "app-a.names.ready status=ok" /var/log/spike.log'
check "guest: docker-proxy of the nested -p is the listener (tcp and tcp6)" 'docker exec "$vm" sh -c "grep \"seen dev 38480 \" /run/spike-names-$id/events.log" | grep -q "0.0.0.0"'
docker exec "$vm" cat "/run/spike-names-$id/events.log" > "$tmp/events.log"

# the other projects: a benign stand-in and a hostile one, beside the real agent
docker exec -d "$mac" python3 /kit/test/fake-names-agent.py --unix /t/run/app-b-7100.sock --vm app-b --ports "$ports"
docker exec -d "$mac" python3 /kit/test/fake-names-agent.py --unix /t/run/app-x-7100.sock --vm app-x --ports "$ports" --evil
docker exec "$mac" sh -c "python3 /kit/names.py config --work /t --projects 'app-a app-b app-x' --ports '$ports' --proxy-port 38479 > /t/names.json"
docker exec -d "$mac" sh -c 'python3 /kit/names.py proxy --config /t/names.json --audit /t/log/audit.log > /t/log/proxy.log 2>&1'
for _ in $(seq 50); do grep -q "listening on" "$tmp/log/proxy.log" 2>/dev/null && break; sleep 0.1; done
mc() { docker exec "$mac" curl -s -m 20 "$@"; }
check "proxy up" 'grep -q "listening on 127.0.0.1:38479" "$tmp/log/proxy.log"'
# docker-proxy listens before nginx in the container answers: wait for the first answer
for _ in $(seq 30); do mc -o /dev/null -H "Host: web.app-a.localhost:38480" http://127.0.0.1:38480/ && break; sleep 0.5; done
check "web (nested -p in dev) by Host header, through the real agent" 'mc -H "Host: web.app-a.localhost:38480" http://127.0.0.1:38480/ | grep -q "^web on app-a host=web.app-a.localhost$"'
check "dev (127.0.0.1 in dev): the agent enters dev's namespace" 'mc -H "Host: dev.app-a.localhost:38482" http://127.0.0.1:38482/ | grep -q "^dev on app-a 38482"'
check "v6 (::1 in dev)" 'mc -H "Host: v6.app-a.localhost:38483" http://127.0.0.1:38483/ | grep -q "^v6 on app-a 38483"'
check ".test through the PAC proxy" 'mc -x http://127.0.0.1:38479 http://web.app-a.test:38480/ | grep -q "^web on app-a host=web.app-a.test$"'
check "same port, other project" 'mc -H "Host: web.app-b.localhost:38480" http://127.0.0.1:38480/ | grep -q "^web on app-b 38480"'
check "a listener in the VM (not dev) is not served: 502" '[ "$(mc -o /dev/null -w "%{http_code}" -H "Host: vmroot.app-a.localhost:38484" http://127.0.0.1:38484/)" = 502 ]'
check "web.conf cookies: three Set-Cookie headers on /set, Domain= dropped by the proxy" 'h=$(mc -D - -o /dev/null -H "Host: web.app-a.localhost:38480" http://127.0.0.1:38480/set); echo "$h" | grep -qi "^set-cookie: hdr_host_only_app-a=1; Path=/" && echo "$h" | grep -qi "^set-cookie: hdr_project_app-a=1; Path=/" && echo "$h" | grep -qi "^set-cookie: hdr_domain_app-a=1; Path=/" && ! echo "$h" | grep -qi "domain *="'
check "web.conf: /set serves set.html, / echoes the Cookie header" 'mc -H "Host: web.app-a.localhost:38480" http://127.0.0.1:38480/set | grep -q "document.cookie" && mc -H "Host: web.app-a.localhost:38480" -H "Cookie: x=1" http://127.0.0.1:38480/ | grep -q "^cookies received: x=1"'
check "20 MiB through the real agent" '[ "$(mc -o /dev/null -w "%{http_code} %{size_download}" -H "Host: web.app-a.localhost:38480" http://127.0.0.1:38480/files/big.bin)" = "200 20971520" ]'
for np in web:38480 dev:38482; do
  t=$(date +%s.%N)
  codes=$(seq 16 | docker exec -i "$mac" xargs -P 16 -I{} curl -s -m 20 -o /dev/null -w "%{http_code}\n" -H "Host: ${np%:*}.app-a.localhost:${np#*:}" "http://127.0.0.1:${np#*:}/?{}" | sort | uniq -c | tr -s " \n" " ")
  check "16 at once to ${np%:*} through one socket:$codes in $(awk -v a="$t" -v b="$(date +%s.%N)" 'BEGIN { printf "%.2f", b - a }')s" '[ "$codes" = " 16 200 " ]'
done
# a late listener: start it as run.sh does, then poll LIST from the mac side
t0=$(date +%s.%N)
docker exec -e SPIKE_VM=app-a -e NAMES_PORTS="$ports" -e NAMES_DEV="$dev" -e NAMES_RUN="/run/spike-names-$id" "$vm" bash /opt/spike/names/names-setup.sh late >/dev/null
seen=
for _ in $(seq 100); do
  docker exec "$mac" python3 /kit/names.py list --config /t/names.json --project app-a | grep -qw 38485 && { seen=$(date +%s.%N); break; }
  sleep 0.1
done
check "a late listener shows in LIST" '[ -n "$seen" ]'
[ -n "$seen" ] && echo "      late listener seen from the mac side $(awk -v a="$t0" -v b="$seen" 'BEGIN { printf "%.2f", b - a }')s after docker exec started it"
check "late by name" 'mc -H "Host: late.app-a.localhost:38485" http://127.0.0.1:38485/ | grep -q "^late on app-a 38485"'
docker exec "$mac" python3 /kit/names.py check --config /t/names.json --lan "$(docker exec "$mac" hostname -I | awk '{ print $1 }')" > "$tmp/check.out" 2>&1
cat "$tmp/check.out"
check "names.py check: no FAIL (LAN address refused too)" '! grep -q " FAIL " "$tmp/check.out" && grep -q "^names.lan.38479 PASS" "$tmp/check.out" && grep -q "^names.deny.vmroot PASS" "$tmp/check.out"'
# the nested container goes away: the watcher sees it, and the door refuses
docker exec "$dev" docker rm -f names-web >/dev/null
for _ in $(seq 40); do docker exec "$vm" grep -q "^gone dev 38480 " "/run/spike-names-$id/events.log" && break; sleep 0.1; done
check "a listener that went away: gone event, 502" 'docker exec "$vm" grep -q "^gone dev 38480 " "/run/spike-names-$id/events.log" && [ "$(mc -o /dev/null -w "%{http_code}" -H "Host: web.app-a.localhost:38480" http://127.0.0.1:38480/)" = 502 ]'
# the door itself, hostile input from the host side: not a port, a port with nothing
check "the door: garbage and out-of-range ports are refused" 'docker exec "$mac" python3 -c "
import socket
for line in (b\"CONNECT 99999\n\", b\"CONNECT ../1\n\", b\"HELLO\n\", b\"CONNECT 1\n\"):
    s = socket.socket(socket.AF_UNIX); s.connect(\"/t/run/app-a-7100.sock\"); s.sendall(line); r = s.recv(200); s.close()
    assert r.startswith(b\"ERR\"), (line, r)
"'

for p in 38480 38482 38483; do
  check "hostile app-x on $p: 502, nothing else" '[ "$(mc -o /dev/null -w "%{http_code}" -H "Host: $(echo "$ports" | tr " " "\n" | grep ":$p$" | cut -d: -f1).app-x.localhost:$p" "http://127.0.0.1:$p/")" = 502 ]'
done
docker exec "$mac" python3 /kit/names.py audit --config /t/names.json --file /t/log/audit.log | tee "$tmp/audit.out"
check "audit: the proxy connected only to the three sockets, bound only 127.0.0.1" 'grep -q "^names.audit.connect PASS" "$tmp/audit.out" && grep -q "^names.audit.bind PASS" "$tmp/audit.out"'
check "watcher CPU row" 'grep -q "^app-a.names.watch.cpu INFO .*% of one CPU" "$tmp/guest.txt"'
[ $fails = 0 ] || { echo "--- proxy.log"; tail -n 30 "$tmp/log/proxy.log"; echo "--- events.log"; cat "$tmp/events.log"; }
echo "names-in-docker: $fails failed"
[ $fails = 0 ]
