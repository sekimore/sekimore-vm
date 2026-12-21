#!/bin/bash
# NAMES=1 (Issue #5), in an app VM as root, after dev is up (app-setup.sh). Starts the listener
# watcher and the vsock door (names-agent.py), then the services the host opens by name, and
# times how long each new listener takes to show up:
#   web     nginx:alpine with `docker run -p` in dev (DinD): docker-proxy in dev's namespace
#   dev     a process in dev, on 127.0.0.1 only
#   v6      a process in dev, on ::1 only
#   vmroot  a process in the VM itself (not in dev): watched, never served
# Env (/etc/spike/env): SPIKE_VM NAMES_PORTS ("name:port ...") NAMES_VSOCK NAMES_POLL
#   Test knobs: NAMES_UNIX (a unix socket instead of vsock), NAMES_DEV (dev's container name),
#   NAMES_RUN (the state dir), NAMES_HOME (where these files are)
#   names-setup.sh late   start the "late" service now and print its start time (run.sh, over ssh)
# shellcheck source=SCRIPTDIR/../common.sh
. "${NAMES_HOME:-/opt/spike/names}/../common.sh"
# shellcheck disable=SC1091 # written by cloud-init
[ -f /etc/spike/env ] && . /etc/spike/env
H=${NAMES_HOME:-/opt/spike/names}
DEV=${NAMES_DEV:-dev}
RUN=${NAMES_RUN:-/run/spike-names}
POLL=${NAMES_POLL:-0.25}
export NAMES_RUN=$RUN NAMES_DEV=$DEV
r() { res "names.$1" "$2" "$3"; }
port_of() { for _p in $NAMES_PORTS; do [ "${_p%%:*}" = "$1" ] && { echo "${_p#*:}"; return 0; }; done; return 1; }
now() { date +%s.%N | cut -c1-14; }

# unit <name> <command...>: a service that outlives cloud-init (systemd), or a plain background
# process where there is no systemd (the docker test)
unit() {
  _n=$1; shift
  if [ -d /run/systemd/system ] && command -v systemd-run >/dev/null; then
    systemd-run --unit="$_n" -p Restart=always "$@" >/dev/null 2>&1
  else
    mkdir -p "$RUN"
    setsid "$@" >> "$RUN/$_n.log" 2>&1 < /dev/null &
    echo $! > "$RUN/$_n.pid"
  fi
}

# seen_at <ns> <port> <timeout>: the watcher's first-seen time of that listener, after now
seen_at() {
  _end=$(( $(date +%s) + $3 ))
  while [ "$(date +%s)" -le "$_end" ]; do
    _t=$(awk -v ns="$1" -v p="$2" '$1 == "seen" && $2 == ns && $3 == p { t = $4 } END { if (t) print t }' "$RUN/events.log" 2>/dev/null)
    [ -n "$_t" ] && { echo "$_t"; return 0; }
    sleep 0.05
  done
  return 1
}
dt() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.2f", b - a }'; }

# start_dev_server <bind addr> <port> <name>: tiny-http.pl in dev's namespace
start_dev_server() {
  docker exec -d "$DEV" perl /opt/names/tiny-http.pl "$1" "$2" "$3 on $SPIKE_VM $2"
}

if [ "${1:-}" = late ]; then
  p=$(port_of late) || { echo "no late port in NAMES_PORTS"; exit 1; }
  t=$(now)
  start_dev_server 0.0.0.0 "$p" late || exit 1
  echo "started $t"
  exit 0
fi

mkdir -p "$RUN"
modprobe vmw_vsock_virtio_transport 2>/dev/null
unit spike-names-watch python3 "$H/names-agent.py" watch --poll "$POLL"
if [ -n "${NAMES_UNIX:-}" ]; then
  unit spike-names-door python3 "$H/names-agent.py" door --unix "$NAMES_UNIX"
  door="unix socket $NAMES_UNIX"
else
  unit spike-names-door python3 "$H/names-agent.py" door --vsock "${NAMES_VSOCK:-7100}"
  door="vsock ${NAMES_VSOCK:-7100}"
fi
if wait_for 10 test -s "$RUN/state.json"; then r watch PASS "names-agent.py watch polls every ${POLL}s (VM and dev's namespace)"
else r watch FAIL "the watcher wrote no state in 10s"; exit 1; fi
r door INFO "names-agent.py door on $door (a forked child per connection)"

# dev's copy of the files the services use
docker exec "$DEV" mkdir -p /opt/names/www || { r setup FAIL "docker exec $DEV failed"; exit 1; }
docker exec -i "$DEV" sh -c 'cat > /opt/names/tiny-http.pl' < "$H/tiny-http.pl"
sed "s/@VM@/$SPIKE_VM/g" "$H/web.conf" | docker exec -i "$DEV" sh -c 'cat > /opt/names/web.conf'
docker exec -i "$DEV" sh -c 'cat > /opt/names/www/set.html' < "$H/set.html"
docker exec "$DEV" sh -c 'head -c 20971520 /dev/urandom > /opt/names/www/big.bin'

# web: docker run -p in dev (needs nginx:alpine; app-a's compose pulled it already)
if p=$(port_of web); then
  if ! docker exec "$DEV" docker image inspect nginx:alpine >/dev/null 2>&1; then
    timeout 300 docker exec "$DEV" docker pull -q nginx:alpine >/dev/null 2>&1
  fi
  docker exec "$DEV" docker rm -f names-web >/dev/null 2>&1
  t0=$(now)
  if timeout 120 docker exec "$DEV" docker run -d --name names-web -p "$p:80" \
       -v /opt/names/web.conf:/etc/nginx/conf.d/default.conf:ro -v /opt/names/www:/usr/share/nginx/html:ro \
       nginx:alpine >/dev/null 2>"$RUN/web.err"; then
    t1=$(now)
    if s=$(seen_at dev "$p" 30); then
      r detect.web PASS "docker run -p $p:80 in dev: seen in dev's namespace $(dt "$t1" "$s")s after docker run returned ($(dt "$t0" "$s")s after it started; poll ${POLL}s)"
    else
      r detect.web FAIL "docker run -p $p:80 in dev: no listener on $p in dev's namespace within 30s (userland-proxy off? only iptables DNAT then)"
    fi
  else
    r detect.web FAIL "docker run -p $p:80 nginx:alpine in dev: $(tail -n 1 "$RUN/web.err" | cut -c1-160)"
  fi
fi

# dev and v6: a process in dev, bound to loopback only
for n in dev v6; do
  p=$(port_of $n) || continue
  a=127.0.0.1; [ $n = v6 ] && a=::1
  t0=$(now)
  if start_dev_server "$a" "$p" "$n"; then
    if s=$(seen_at dev "$p" 30); then r "detect.$n" PASS "a process in dev on [$a]:$p: seen $(dt "$t0" "$s")s after docker exec -d (poll ${POLL}s)"
    else r "detect.$n" FAIL "a process in dev on [$a]:$p: not seen within 30s"; fi
  else
    r "detect.$n" FAIL "docker exec -d $DEV perl failed"
  fi
done

# vmroot: in the VM itself; the door must not serve it (run.sh: names.deny.vmroot)
if p=$(port_of vmroot); then
  t0=$(now)
  unit spike-names-vmroot python3 -m http.server "$p" --bind 127.0.0.1 --directory "$H"
  if s=$(seen_at vm "$p" 30); then r detect.vmroot INFO "a process in the VM (not dev) on 127.0.0.1:$p: seen in the VM's namespace $(dt "$t0" "$s")s after start; not served"
  else r detect.vmroot INFO "a process in the VM on 127.0.0.1:$p: not seen within 30s"; fi
fi

# what the watcher costs: CPU seconds over its lifetime so far
c=$(python3 -c 'import json,sys,time; s=json.load(open(sys.argv[1])); el=time.time()-s["since"]; print("%.2fs CPU in %.0fs (%.2f%% of one CPU), %d polls" % (s["cpu"], el, 100*s["cpu"]/max(el,1), s["polls"]))' "$RUN/state.json" 2>&1)
r watch.cpu INFO "$c"
r listeners INFO "$(python3 -c 'import json,sys; s=json.load(open(sys.argv[1])); print("dev: %s; vm: %s" % (" ".join(sorted(s["dev"], key=int)), " ".join(sorted(s["vm"], key=int))))' "$RUN/state.json" 2>&1)"
say "$SPIKE_VM.names.ready status=ok"
