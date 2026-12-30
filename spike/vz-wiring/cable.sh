# shellcheck shell=bash
# The cable rows of WIRE=1 (Issues #43, #59), sourced by run.sh (bash 3.2). Two kinds of cable:
#   CABLE=socketpair (the default): one socketpair per wire, a virtio-net NIC in each VM.
#   CABLE=vsock: no NIC for the wires. Each VM's forwarder (guest/cable/cable-up.sh, a TAP per
#     wire) connects to vsock port 1024 (wire a) or 1026 (wire b) on the host; vfkit dials
#     run/cable-<vm>-<wire>.sock, where one relay per wire (spike/win-cable's sekivm-cable relay,
#     built here for macOS) copies frames between the gw VM's end and the zone VM's.
# The same measurements in both modes, so two runs on one Mac compare (cable.compare):
#   idle.cpu, cable.ping.a/b, cable.tcp.* (iperf3 from sandbox/trusted to gw-a/gw-b's lan0);
#   CABLE=vsock also relay.a.link, relay.b.link, relay.bad-frames, relay.restart and
#   relay.restart.reconnect.
# Uses run.sh's W R RESULTS TS PY KIT HERE and hres / note / alive / pid_of / is_ours / die,
# mem.sh's mem_go, wire.sh's in_gw / in_sandbox / in_trusted.
# shellcheck disable=SC2046,SC2086 # set -- $(...): the fields, split on purpose

CABLE_SRC=$HERE/../win-cable
CABLE_IDLE=${CABLE_IDLE:-60}
CABLE_DUR=${CABLE_DUR:-10}
CABLE_PINGS=${CABLE_PINGS:-200}
# relay.restart: the wire must carry traffic again within this many seconds of the new relay
CABLE_RESTART_MAX=${CABLE_RESTART_MAX:-10}
# relay.restart.reconnect: each forwarder on the new relay within this many seconds of its start
# (it saw the dead stream within ~1 s by its keepalive, then backs off at most 1 s)
CABLE_RECONNECT_MAX=${CABLE_RECONNECT_MAX:-3}
# the wires' MTU at boot (kit.py puts it in cable.env; each forwarder sets it on its TAP); 65520 by
# Issue #67: the least CPU per Gbit/s and at a fixed rate, and the gateway handles it
CABLE_MTU=${CABLE_MTU:-65520}
export CABLE_MTU
# CABLE=vsock (Issue #67): wire a measured at each of these MTUs, set on both ends at run time
# ("1500 9000 16384 65520"); empty: no sweep
CABLE_MTUS=${CABLE_MTUS:-}
CABLE_RATE=${CABLE_RATE:-500M}

# cable_build: sekivm-cable for this Mac (the relay) and for the guests (linux/arm64), from
# spike/win-cable with go (on PATH, else the one MEM=1 downloads). CABLE_HOST_BIN and
# CABLE_GUEST_BIN name prebuilt ones instead. Exports CABLE_GUEST_BIN for kit.py seed.
cable_build() {
  # 65521: the largest frame (sekivm-cable's MaxFrame, 65535) less the 14-byte Ethernet header
  for _m in $CABLE_MTU $CABLE_MTUS; do
    case $_m in ''|*[!0-9]*) die "CABLE_MTU and CABLE_MTUS take MTUs from 1280 to 65521: '$_m'" ;; esac
    [ "$_m" -ge 1280 ] && [ "$_m" -le 65521 ] || die "CABLE_MTU and CABLE_MTUS take MTUs from 1280 to 65521: $_m"
  done
  if [ -n "${CABLE_HOST_BIN:-}" ] || [ -n "${CABLE_GUEST_BIN:-}" ]; then
    [ -x "${CABLE_HOST_BIN:-}" ] && [ -f "${CABLE_GUEST_BIN:-}" ] \
      || die "CABLE_HOST_BIN and CABLE_GUEST_BIN must both name a sekivm-cable (this Mac's, executable; linux/arm64)"
    CABLE_BUILT="prebuilt $CABLE_HOST_BIN, $CABLE_GUEST_BIN"
  else
    mkdir -p "$W/bin" || die "cannot create $W/bin"
    _log=$W/bin/cable-build.log
    : > "$_log"
    GO=$(mem_go 2>>"$_log") || die "CABLE=vsock builds sekivm-cable with go 1.25.6+: $(tail -n 1 "$_log") (or set CABLE_HOST_BIN and CABLE_GUEST_BIN)"
    CABLE_HOST_BIN=$W/bin/sekivm-cable-darwin-arm64
    CABLE_GUEST_BIN=$W/bin/sekivm-cable-linux-arm64
    for _t in darwin:"$CABLE_HOST_BIN" linux:"$CABLE_GUEST_BIN"; do
      # standard library only: no module download; Go's caches under $W (clean removes them)
      (cd "$CABLE_SRC" && GOPATH="$W/go" GOMODCACHE="$W/go/mod" GOCACHE="$W/go/cache" GOFLAGS=-modcacherw \
        GOTOOLCHAIN=local CGO_ENABLED=0 GOOS=${_t%%:*} GOARCH=arm64 \
        "$GO" build -trimpath -ldflags=-s -o "${_t#*:}" .) >> "$_log" 2>&1 \
        || die "go build of sekivm-cable for ${_t%%:*}/arm64 failed: $(tail -n 1 "$_log" | cut -c1-160) (log: $_log)"
    done
    CABLE_BUILT="built from spike/win-cable with $("$GO" version 2>/dev/null | awk '{ print $3 }')"
  fi
  export CABLE_GUEST_BIN
  hres prereq.cable INFO "CABLE=vsock: wires a and b over vsock ports 1024 and 1026, a relay per wire on this Mac; sekivm-cable $CABLE_BUILT (guest sha256 $(shasum -a 256 "$CABLE_GUEST_BIN" | cut -c1-12))"
}

# cable_lines: "wire port gw-socket far-socket far-vm" per wire (kit.py cables)
cable_lines() { "$PY" "$KIT" cables --work "$W"; }

# cable_relay_start <wire>: that wire's relay (pid in run/relay-<wire>.pid); 1 when its sockets
# do not appear
cable_relay_start() {
  _l=$(cable_lines | awk -v w="$1" '$1 == w')
  [ -n "$_l" ] || return 1
  set -- $_l
  # a Ctrl-C in the terminal reaches it too (INT: it writes its counters and exits)
  "$CABLE_HOST_BIN" relay -a "$3" -b "$4" -name-a gw -name-b "$5" -stats "$W/run/relay-$1.json" \
    >> "$W/run/relay-$1.log" 2>&1 < /dev/null &
  echo $! > "$W/run/relay-$1.pid"
  _i=0
  while { [ ! -S "$3" ] || [ ! -S "$4" ]; } && alive "$(pid_of "relay-$1")" && [ $_i -lt 50 ]; do sleep 0.1; _i=$((_i + 1)); done
  [ -S "$3" ] && [ -S "$4" ]
}

# cable_start: every wire's relay, before the VMs start (run.sh step 4)
cable_start() {
  _ok=''; _bad=
  for _x in $(cable_lines | awk '{ print $1 }'); do
    if cable_relay_start "$_x"; then _ok="$_ok $_x (pid $(pid_of "relay-$_x"))"
    else _bad="$_bad $_x: $(tail -n 1 "$W/run/relay-$_x.log" 2>/dev/null)"; fi
  done
  if [ -n "$_bad" ]; then hres relay.start FAIL "relays not listening:$_bad"; return 1; fi
  hres relay.start PASS "listening on run/cable-gw-<wire>.sock and run/cable-zone-<wire>.sock: wires$_ok"
}

# cable_stop: every relay (stop_vms, after the vfkits); INT: it writes its counters, then exits
cable_stop() {
  for _f in "$W"/run/relay-*.pid; do
    [ -f "$_f" ] || continue
    _p=$(cat "$_f")
    if is_ours "$_p" "sekivm-cable.* relay"; then
      kill -INT "$_p" 2>/dev/null
      _i=0; while alive "$_p" && [ $_i -lt 10 ]; do sleep 0.5; _i=$((_i + 1)); done
      alive "$_p" && kill -KILL "$_p" 2>/dev/null
    fi
    rm -f "$_f"
  done
  return 0
}

# relay_stat <wire> <field...>: fields of run/relay-<wire>.json, space-separated ("?" if none;
# a list as a/b: connects is gw/zone)
relay_stat() {
  _rf=$W/run/relay-$1.json; shift
  "$PY" -c '
import json, sys
try:
    d = json.load(open(sys.argv[1]))
except (OSError, ValueError):
    d = {}
v = [d.get(k, "?") for k in sys.argv[2:]]
print(" ".join("/".join(map(str, x)) if isinstance(x, list) else str(x).lower() for x in v))' "$_rf" "$@"
}

# cpu_secs <pid>: the process's CPU time (user + system) in seconds; empty if gone. ps prints
# M:SS.ss on macOS, [DD-]HH:MM:SS with procps
cpu_secs() {
  [ -n "$1" ] || return 0
  ps -o time= -p "$1" 2>/dev/null | awk 'NF {
    t = $1; d = 0
    if (index(t, "-")) { d = substr(t, 1, index(t, "-") - 1); t = substr(t, index(t, "-") + 1) }
    n = split(t, a, ":"); s = 0
    for (i = 1; i <= n; i++) s = s * 60 + a[i]
    printf "%.2f\n", s + d * 86400 }'
}

# cable_procs: "name pid" of the processes whose CPU the rows add up: each VM's vfkit (in
# CABLE=vsock it also proxies the vsock streams), each VM's VirtualMachine process (the vz
# devices, virtio-net among them) and the relays
cable_procs() {
  for _v in gw zone; do
    _p=$(pid_of "$_v"); alive "$_p" && echo "vfkit-$_v $_p"
    _p=$(cat "$W/run/$_v.xpc" 2>/dev/null); alive "$_p" && echo "vm-$_v $_p"
  done
  for _f in "$W"/run/relay-*.pid; do
    [ -f "$_f" ] || continue
    _x=${_f##*/relay-}; _x=${_x%.pid}
    _p=$(cat "$_f"); alive "$_p" && echo "relay-$_x $_p"
  done
  return 0
}
# cpu_snap: "name seconds" per process, now
cpu_snap() { cable_procs | while read -r _n _p; do echo "$_n $(cpu_secs "$_p")"; done; }
# cpu_diff <before> <after> <wall seconds>: "name N%, ...; total N%" (% of one CPU)
cpu_diff() {
  printf '%s\n--\n%s\n' "$1" "$2" | awk -v w="$3" '
    $0 == "--" { after = 1; next }
    NF == 2 { if (after) b[$1] = $2; else a[$1] = $2; if (!after) order[++n] = $1 }
    END {
      for (i = 1; i <= n; i++) { k = order[i]; if (!(k in b) || w <= 0) continue
        p = 100 * (b[k] - a[k]) / w; tot += p
        out = out (out == "" ? "" : ", ") sprintf("%s %.1f%%", k, p) }
      if (out == "") { print "not sampled"; exit }
      printf "%s; total %.1f%%\n", out, tot }'
}
now() { "$PY" -c 'import time; print("%.2f" % time.time())'; }

# cable_kv <key> <value...>: one line of $R/cable.tsv, what cable.compare reads back
cable_kv() { _k=$1; shift; printf '%s\t%s\n' "$_k" "$*" >> "$R/cable.tsv"; }

# cable_ping <wire> <n> <hook>: pings from the wire's container to its gateway
cable_ping() {
  _o=$("$3" "ping -c $CABLE_PINGS -i 0.05 -W 1 10.100.$2.1" 2>&1)
  _st=$(echo "$_o" | "$PY" -c '
import re, sys
t = sorted(float(x) for x in re.findall(r"time=([0-9.]+) ms", sys.stdin.read()))
n = int(sys.argv[1])
if not t:
    print("none"); sys.exit()
q = lambda p: t[min(len(t) - 1, int(round(p * (len(t) - 1))))]
print("%d %d %.3f %.3f %.3f %.3f" % (n, len(t), t[0], q(0.5), q(0.99), t[-1]))' "$CABLE_PINGS")
  case $_st in
    none|"") hres "cable.ping.$1" FAIL "no echo reply from 10.100.$2.1: $(echo "$_o" | tail -n 1 | cut -c1-160)"; return ;;
  esac
  set -- "$1" "$2" $_st
  _r=PASS; [ $(( $3 - $4 )) -le 1 ] || _r=FAIL
  hres "cable.ping.$1" $_r "$4 of $3 echo replies from 10.100.$2.1 (every 50 ms): rtt min $5, p50 $6, p99 $7, max $8 ms"
  cable_kv "ping.$1.p50" "$6"; cable_kv "ping.$1.p99" "$7"
}

# cable_iperf <step> <hook> <n> <what> [iperf3 flags]: one iperf3 run from the container to its
# gateway's lan0, with the host processes' CPU meanwhile
cable_iperf() {
  _s=$1 _h=$2 _n=$3 _w=$4; shift 4
  _c0=$(cpu_snap); _t0=$(now)
  _o=$("$_h" "timeout $((CABLE_DUR + 30)) iperf3 -c 10.100.$_n.1 -t $CABLE_DUR -f m --connect-timeout 5000 $*" 2>&1)
  _t1=$(now); _c1=$(cpu_snap)
  _v=$(echo "$_o" | awk '/receiver/ { for (i = 1; i < NF; i++) if ($(i + 1) == "Mbits/sec") v = $i } END { print v }')
  _rt=$(echo "$_o" | awk '/sender/ { for (i = 1; i < NF; i++) if ($i == "Mbits/sec" && $(i + 1) ~ /^[0-9]+$/) r = $(i + 1) } END { print r }')
  if [ -n "$_v" ]; then
    hres "$_s" PASS "$_v Mbit/s $_w, ${CABLE_DUR}s TCP, retransmits ${_rt:-?}; cpu $(cpu_diff "$_c0" "$_c1" "$(awk -v a="$_t0" -v b="$_t1" 'BEGIN { print b - a }')")"
    cable_kv "${_s#cable.}" "$_v"
  else
    hres "$_s" FAIL "not measured ($_w): $(echo "$_o" | tail -n 1 | cut -c1-160)"
  fi
}

# cable_idle: CPU of the host processes with both VMs and the containers idle
cable_idle() {
  [ "$CABLE_IDLE" -gt 0 ] 2>/dev/null || { hres idle.cpu INFO "not measured (CABLE_IDLE=$CABLE_IDLE)"; return; }
  _f0=0; _f1=0
  if [ "$CABLE" = vsock ]; then _f0=$(cable_frames); fi
  _c0=$(cpu_snap); _t0=$(now)
  sleep "$CABLE_IDLE"
  _t1=$(now); _c1=$(cpu_snap)
  if [ "$CABLE" = vsock ]; then _f1=$(cable_frames); fi
  _d=$(cpu_diff "$_c0" "$_c1" "$(awk -v a="$_t0" -v b="$_t1" 'BEGIN { print b - a }')")
  _fr=; [ "$CABLE" = vsock ] && _fr="; $((_f1 - _f0)) frames over the relays meanwhile"
  hres idle.cpu INFO "${CABLE_IDLE}s, both VMs and both containers idle ($CABLE): $_d$_fr"
  cable_kv idle.cpu "$(echo "$_d" | sed -n 's/.*; total \([0-9.]*\)%$/\1/p')"
}
# cable_frames: frames both relays have copied so far
cable_frames() {
  _t=0
  for _x in $(cable_lines | awk '{ print $1 }'); do
    set -- $(relay_stat "$_x" ab_frames ba_frames)
    case "$1$2" in *[!0-9]*) ;; *) _t=$((_t + $1 + $2)) ;; esac
  done
  echo "$_t"
}

# cable_links: each relay has both ends (CABLE=vsock)
cable_links() {
  for _x in $(cable_lines | awk '{ print $1 }'); do
    _i=0
    while [ "$(relay_stat "$_x" a_connected b_connected)" != "true true" ] && [ $_i -lt 30 ]; do sleep 1; _i=$((_i + 1)); done
    set -- $(relay_stat "$_x" a_connected b_connected connects ab_frames ba_frames)
    if [ "$1 $2" = "true true" ]; then hres "relay.$_x.link" PASS "both ends connected: gw and zone (connects $3), frames gw->zone $4, zone->gw $5"
    else hres "relay.$_x.link" FAIL "gw connected $1, zone connected $2 (connects $3): see relay-$_x.log"; fi
  done
}

# cable_bad: frames of a bad length on any relay (a side that sends one is closed)
cable_bad() {
  _d=; _sum=0
  for _x in $(cable_lines | awk '{ print $1 }'); do
    set -- $(relay_stat "$_x" a_bad b_bad ab_dropped ba_dropped)
    _d="$_d relay $_x: bad gw $1 zone $2, dropped (no peer) $3 $4;"
    case "$1$2" in *[!0-9]*) _sum=x ;; *) [ "$_sum" = x ] || _sum=$((_sum + $1 + $2)) ;; esac
  done
  case $_sum in 0) hres relay.bad-frames PASS "no frame of a bad length:$_d" ;; *) hres relay.bad-frames FAIL "frames of a bad length (or no counters):$_d" ;; esac
}

# cable_restart: the relay of wire a killed (as a crash), started again: the forwarders redial
# (on macOS through vfkit, which accepts the guest's connect first) and the wire carries traffic
# again, the TAPs still in place. vfkit closes a guest's stream only when the guest writes to the
# dead relay; the gw VM's wire is quiet here (only sandbox pings), so its forwarder's keepalive
# is what finds the dead stream. relay.restart.reconnect: when each side noticed and came back.
# CABLE_A_DOWN=1 when wire a did not carry traffic again (wire.sh skips the wire a rows).
# shellcheck disable=SC2034 # CABLE_A_DOWN: read by wire.sh
cable_restart() {
  CABLE_A_DOWN=0
  _p=$(pid_of relay-a)
  if ! is_ours "$_p" "sekivm-cable.* relay"; then hres relay.restart FAIL "no relay for wire a to kill"; return; fi
  set -- $(relay_stat a connects)
  _before=$1
  _tk=$(now)
  kill -KILL "$_p" 2>/dev/null
  _i=0; while alive "$_p" && [ $_i -lt 20 ]; do sleep 0.1; _i=$((_i + 1)); done
  if in_sandbox "ping -c 2 -W 1 -q 10.100.1.1" >/dev/null 2>&1; then
    hres relay.restart FAIL "sandbox still reaches gw-a with the relay of wire a killed: the row proves nothing"
    cable_relay_start a; return
  fi
  sleep 2   # the forwarders see the stream end and start backing off
  rm -f "$W/run/relay-a.json"   # the old relay's counters
  _t0=$(now)
  if ! cable_relay_start a; then CABLE_A_DOWN=1; hres relay.restart FAIL "the relay did not listen again: $(tail -n 1 "$W/run/relay-a.log")"; return; fi
  _ok=; _n=0
  while [ "$(awk -v a="$_t0" -v b="$(now)" 'BEGIN { print (b - a < 60) }')" = 1 ]; do
    _n=$((_n + 1))
    in_sandbox "ping -c 1 -W 1 -q 10.100.1.1" >/dev/null 2>&1 && { _ok=1; break; }
  done
  _t1=$(now)
  _dt=$(awk -v a="$_t0" -v b="$_t1" 'BEGIN { printf "%.1f", b - a }')
  _mac=$(in_sandbox "cat /sys/class/net/eth0/address" 2>/dev/null | tr -d '\r\n')
  # both ends on the new relay (the relay writes its counters every second)
  _i=0
  while [ "$(relay_stat a a_connected b_connected)" != "true true" ] && [ $_i -lt 10 ]; do sleep 1; _i=$((_i + 1)); done
  sleep 1.2
  set -- $(relay_stat a a_connected b_connected connects)
  _ga=$1 _za=$2 _cn=$3
  _d="relay of wire a killed (KILL): no ping while it was down; restarted: sandbox reaches gw-a again ${_dt}s after the new relay started ($_n tries over ssh); both ends again: gw $_ga, zone $_za (connects gw/zone: old relay $_before, new $_cn); sandbox eth0 ${_mac:-?}"
  if [ -n "$_ok" ] && [ "$(awk -v d="$_dt" -v m="$CABLE_RESTART_MAX" 'BEGIN { print (d <= m) }')" = 1 ] && [ "$_mac" = 02:5e:c0:00:01:02 ]; then
    hres relay.restart PASS "$_d (limit ${CABLE_RESTART_MAX}s)"
  elif [ -n "$_ok" ]; then
    hres relay.restart FAIL "$_d (limit ${CABLE_RESTART_MAX}s, eth0 want 02:5e:c0:00:01:02)"
  else
    CABLE_A_DOWN=1
    hres relay.restart FAIL "sandbox does not reach gw-a within 60s of the new relay; gw $_ga, zone $_za connected (connects gw/zone: old relay $_before, new $_cn); sandbox eth0 ${_mac:-?}; $(cable_restart_diag)"
  fi
  cable_reconnect
}

# cable_fwd_state <gw|zone>: that VM's forwarder state line for wire a
cable_fwd_state() {
  case $1 in
    gw) in_gw "cat /run/sekivm/fwd-wire-a.state" 2>/dev/null ;;
    *) rsh spike-zone "cat /run/sekivm/fwd-wire-a.state" 2>/dev/null ;;
  esac | head -n 1 | tr -d '\r'
}

# cable_restart_diag: each forwarder's state and last log lines, the new relay's log
cable_restart_diag() {
  for _v in gw zone; do
    case $_v in
      gw) _j=$(in_gw "journalctl -u sekivm-fwd@wire-a -n 4 --no-pager -o cat" 2>&1) ;;
      *) _j=$(rsh spike-zone "sudo journalctl -u sekivm-fwd@wire-a -n 4 --no-pager -o cat" 2>&1) ;;
    esac
    printf '%s forwarder: %s; log: %s; ' "$_v" "$(cable_fwd_state "$_v")" "$(echo "$_j" | tr '\n' '|' | cut -c1-300)"
  done
  printf 'relay-a.log: %s' "$(tail -n 4 "$W/run/relay-a.log" 2>/dev/null | tr '\n' '|' | cut -c1-300)"
}

# cable_reconnect: per side, from the new relay's counters (one clock: ms after it started) and the
# forwarder's last_down_ms (how long it had no stream): when it saw the stream end after the kill,
# and when it was on the new relay. Each must be back within CABLE_RECONNECT_MAX.
cable_reconnect() {
  set -- $(relay_stat a a_connected_ms b_connected_ms)
  _cms_gw=$1 _cms_zone=$2
  _d=; _bad=
  for _v in gw zone; do
    _cms=$_cms_gw; [ "$_v" = zone ] && _cms=$_cms_zone
    _st=$(cable_fwd_state "$_v")
    _down=$(echo "$_st" | sed -n 's/.* last_down_ms=\([0-9]*\).*/\1/p')
    _to=$(echo "$_st" | sed -n 's/.* timeouts=\([0-9]*\).*/\1/p')
    case "$_cms" in ''|*[!0-9]*|0) _d="$_d $_v: not on the new relay ($_st);"; _bad=1; continue ;; esac
    # stream end, in seconds after the kill: (relay start - kill) + connect - outage
    _seen=$(awk -v k="$_tk" -v s="$_t0" -v c="$_cms" -v o="${_down:-x}" 'BEGIN { if (o == "x") print "?"; else printf "%.1f", s - k + c / 1000 - o / 1000 }')
    _back=$(awk -v c="$_cms" 'BEGIN { printf "%.2f", c / 1000 }')
    _d="$_d $_v: saw the stream end ${_seen}s after the kill, on the new relay ${_back}s after it started (no stream for $(awk -v o="${_down:-0}" 'BEGIN { printf "%.1f", o / 1000 }')s, idle timeouts ${_to:-?});"
    [ "$(awk -v c="$_cms" -v m="$CABLE_RECONNECT_MAX" 'BEGIN { print (c / 1000 <= m) }')" = 1 ] || _bad=1
  done
  if [ -z "$_bad" ]; then hres relay.restart.reconnect PASS "${_d# } (limit ${CABLE_RECONNECT_MAX}s)"
  else hres relay.restart.reconnect FAIL "${_d# } (limit ${CABLE_RECONNECT_MAX}s)"; fi
}

# cable_compare: this run's numbers next to a socketpair run's from the same Mac
# (CABLE_COMPARE=<results dir> names one; else the newest results/*/cable.tsv of a socketpair run
# with the same host line)
cable_compare() {
  if [ "$CABLE" != vsock ]; then
    hres cable.compare INFO "socketpair numbers in cable.tsv: CABLE=vsock WIRE=1 ./run.sh on this Mac compares against them"
    return
  fi
  _host=$(sed -n 's/^host	//p' "$R/cable.tsv")
  _base=
  if [ -n "${CABLE_COMPARE:-}" ]; then
    _base=$CABLE_COMPARE/cable.tsv
    [ -f "$_base" ] || { hres cable.compare INFO "no cable.tsv in CABLE_COMPARE=$CABLE_COMPARE"; return; }
  else
    # results/<timestamp>/: in time order, the last match is the newest
    for _f in "$RESULTS"/*/cable.tsv; do
      [ -f "$_f" ] && [ "$_f" != "$R/cable.tsv" ] || continue
      grep -q '^mode	socketpair$' "$_f" && [ "$(sed -n 's/^host	//p' "$_f")" = "$_host" ] && _base=$_f
    done
  fi
  if [ -z "$_base" ]; then
    hres cable.compare INFO "no socketpair run from this Mac in $RESULTS: run WIRE=1 ./run.sh, then CABLE=vsock WIRE=1 ./run.sh (or set CABLE_COMPARE=<results dir>)"
    return
  fi
  _txt=$("$PY" - "$R/cable.tsv" "$_base" <<'EOF'
import sys
def load(p):
    d = {}
    for line in open(p):
        k, _, v = line.rstrip("\n").partition("\t")
        d[k] = v
    return d
v, s = load(sys.argv[1]), load(sys.argv[2])
rows = [("ping.a.p50", "ping a p50", "ms"), ("ping.a.p99", "p99", "ms"), ("ping.b.p50", "ping b p50", "ms"),
        ("tcp.a.up", "tcp a up", "Mbit/s"), ("tcp.a.down", "down", "Mbit/s"), ("tcp.a.up4", "4 streams", "Mbit/s"),
        ("tcp.b.up", "tcp b up", "Mbit/s"), ("idle.cpu", "idle CPU", "%")]
out = []
for k, name, unit in rows:
    a, b = v.get(k, ""), s.get(k, "")
    try:
        r = " (%.0f%%)" % (100 * float(a) / float(b)) if unit == "Mbit/s" and float(b) > 0 else ""
    except ValueError:
        r = ""
    out.append("%s %s vs %s %s%s" % (name, a or "?", b or "?", unit, r))
print("vsock vs socketpair (run %s): %s" % (s.get("run", "?"), "; ".join(out)))
EOF
)
  hres cable.compare INFO "$_txt"
}

# ---- the MTU sweep (CABLE_MTUS, Issue #67) ---------------------------------------------------
# sbx_ns <cmd>: a command as root in sandbox's network namespace (from the zone VM, nsenter: the
# container's own capabilities play no part)
sbx_ns() { rsh spike-zone "sudo sh -c $(_q "nsenter -t \$(incus query /1.0/instances/sandbox/state | jq -r .pid) -n $1")"; }
# gwa_ns <cmd>: a command as root in gw-a's network namespace
gwa_ns() { in_gw "bash /opt/spike/wire/gwns.sh a $1"; }

# mtu_set <mtu>: wire a's MTU on both ends (sandbox's eth0, gw-a's lan0); MTU_GOT is "<sandbox>
# <gw-a>" as read back, MTU_ERR what the two commands said
mtu_set() {
  MTU_ERR=$( { sbx_ns "ip link set dev eth0 mtu $1"; gwa_ns "ip link set dev lan0 mtu $1"; } 2>&1 | tr '\n' ' ' | cut -c1-200)
  # ip, not /sys: nsenter -n keeps the VM's own sysfs, which shows the VM's netns
  MTU_GOT="$(sbx_ns "ip -o link show dev eth0" 2>/dev/null | link_mtu) $(gwa_ns "ip -o link show dev lan0" 2>/dev/null | link_mtu)"
}
# link_mtu: the mtu field of "ip -o link show" ("?" if none)
link_mtu() { awk '{ for (i = 1; i < NF; i++) if ($i == "mtu") m = $(i + 1) } END { print (m == "" ? "?" : m) }'; }

# mtu_iperf <mtu> <key> <what> [iperf3 flags]: one iperf3 run from sandbox to gw-a's lan0; a row
# cable.mtu.<mtu>.<key> with the rate, the retransmits and the host processes' CPU, total and per
# Gbit/s. Sets MI_V (Mbit/s), MI_CPU (total %), MI_PG (% per Gbit/s), MI_RT (retransmits).
mtu_iperf() {
  _m=$1 _k=$2 _w=$3; shift 3
  MI_V=; MI_CPU=; MI_PG=; MI_RT=
  _c0=$(cpu_snap); _t0=$(now)
  _o=$(in_sandbox "timeout $((CABLE_DUR + 30)) iperf3 -c 10.100.1.1 -t $CABLE_DUR -f m --connect-timeout 5000 $*" 2>&1)
  _t1=$(now); _c1=$(cpu_snap)
  MI_V=$(echo "$_o" | awk '/receiver/ { for (i = 1; i < NF; i++) if ($(i + 1) == "Mbits/sec") v = $i } END { print v }')
  MI_RT=$(echo "$_o" | awk '/sender/ { for (i = 1; i < NF; i++) if ($i == "Mbits/sec" && $(i + 1) ~ /^[0-9]+$/) r = $(i + 1) } END { print r }')
  if [ -z "$MI_V" ]; then
    hres "cable.mtu.$_m.$_k" FAIL "not measured ($_w, MTU $_m): $(echo "$_o" | tail -n 1 | cut -c1-160)"
    return 1
  fi
  _d=$(cpu_diff "$_c0" "$_c1" "$(awk -v a="$_t0" -v b="$_t1" 'BEGIN { print b - a }')")
  MI_CPU=$(echo "$_d" | sed -n 's/.*; total \([0-9.]*\)%$/\1/p')
  MI_PG=$(awk -v c="$MI_CPU" -v v="$MI_V" 'BEGIN { if (c != "" && v > 0) printf "%.1f", c / (v / 1000) }')
  hres "cable.mtu.$_m.$_k" PASS "$MI_V Mbit/s $_w, MTU $_m, ${CABLE_DUR}s TCP, retransmits ${MI_RT:-?}; cpu ${MI_PG:-?}% per Gbit/s; $_d"
  cable_kv "mtu.$_m.$_k" "$MI_V"
  cable_kv "mtu.$_m.$_k.cpu" "$MI_CPU"
}

# mtu_gw <mtu>: what the gateway makes of sandbox's larger MTU on the way to the internet: HTTPS
# through gw-a (down and up, more than one frame each way; only the GET decides), and the MSS and path MTU of a
# connection to the allowed domain as sandbox's kernel has them
mtu_gw() {
  _u=https://${WIRE_ALLOWED:-pypi.org}/
  _g=$(in_sandbox "curl -s -m 20 -o /dev/null -w '%{http_code} %{size_download}B %{time_total}s' $_u" | tr -d '\r\n')
  _p=$(in_sandbox "head -c 65536 /dev/zero | curl -s -m 20 -o /dev/null -w '%{http_code} %{size_upload}B' --data-binary @- $_u" | tr -d '\r\n')
  # a slow download keeps one connection open while ss (the zone VM's, in sandbox's netns) reads
  # its MSS and PMTU
  _ss=$(rsh spike-zone "sudo sh -c $(_q "incus exec sandbox -- curl -s -m 6 --limit-rate 20k -o /dev/null ${_u}simple/ < /dev/null & sleep 3
    nsenter -t \$(incus query /1.0/instances/sandbox/state | jq -r .pid) -n ss -tin state established '( dport = :443 )' | grep -o -e 'mss:[0-9]*' -e 'pmtu:[0-9]*' -e 'advmss:[0-9]*' | sort -u | tr '\n' ' '; wait")" 2>/dev/null | tr -d '\r' | tr '\n' ' ' | sed 's/ *$//')
  _r=INFO
  case $_g in 2*|3*) ;; *) _r=FAIL ;; esac
  hres "cable.mtu.$1.gw" $_r "sandbox (MTU $1) through gw-a: GET $_u $_g; POST 64 KiB: ${_p:-no answer}; sandbox's TCP to :443: ${_ss:-not seen}"
}

# gwa_snmp: gw-a's IP and ICMP counters that large UDP moves: "unreach=N frag_ok=N frag_creates=N
# frag_fails=N forwarded=N" (/proc/net/snmp follows the netns nsenter -n entered)
gwa_snmp() {
  gwa_ns "cat /proc/net/snmp" 2>/dev/null | awk '
    $1 == "Ip:" || $1 == "Icmp:" { if (!($1 in h)) { h[$1] = $0; next } n = split(h[$1], k); split($0, v)
      for (i = 2; i <= n; i++) c[$1 k[i]] = v[i] }
    END { printf "unreach=%s frag_ok=%s frag_creates=%s frag_fails=%s forwarded=%s\n", c["Icmp:OutDestUnreachs"],
      c["Ip:FragOKs"], c["Ip:FragCreates"], c["Ip:FragFails"], c["Ip:ForwDatagrams"] }'
}
# snmp_delta <before> <after>: the counters that changed, "name +N, ..." ("none")
snmp_delta() {
  printf '%s\n%s\n' "$1" "$2" | awk '
    NR == 1 { for (i = 1; i <= NF; i++) { split($i, p, "="); a[p[1]] = p[2]; o[i] = p[1] } n = NF; next }
    { for (i = 1; i <= NF; i++) { split($i, p, "="); b[p[1]] = p[2] } }
    END { for (i = 1; i <= n; i++) { k = o[i]; if (b[k] != a[k]) s = s (s == "" ? "" : ", ") k " +" (b[k] - a[k]) }
      print (s == "" ? "none" : s) }'
}

# mtu_udp <mtu>: large UDP from sandbox through gw-a, whose WAN stays at 1500: DNS answers from
# gw-a's resolver (A, and TXT / ANY, which can exceed 1500 bytes); an 8000-byte datagram to the allowed domain's UDP 443 with
# DF (gw-a should answer "fragmentation needed", and sandbox's kernel lower the path MTU) and
# without (gw-a should fragment it); a QUIC GET when sandbox's curl has HTTP/3. Sandbox's route
# cache is flushed first, so each MTU starts with no learned path MTU.
mtu_udp() {
  _uh=${WIRE_ALLOWED:-pypi.org}
  _p=/opt/wire/udp-probe.py
  sbx_ns "ip route flush cache" >/dev/null 2>&1
  _dns=
  for _t in A TXT ANY; do
    _dns="$_dns github.com $_t: $(in_sandbox "python3 $_p dns 10.100.1.1 github.com $_t" 2>&1 | tail -n 1 | tr -d '\r');"
  done
  _c0=$(gwa_snmp)
  _df=$(in_sandbox "python3 $_p send $_uh 443 8000 df" 2>&1 | tail -n 1 | tr -d '\r')
  _c1=$(gwa_snmp)
  sbx_ns "ip route flush cache" >/dev/null 2>&1
  _nd=$(in_sandbox "python3 $_p send $_uh 443 8000 nodf" 2>&1 | tail -n 1 | tr -d '\r')
  _c2=$(gwa_snmp)
  _q=$(in_sandbox "if curl -V 2>/dev/null | grep -q HTTP3; then curl --http3-only -s -m 15 -o /dev/null -w 'HTTP/%{http_version} %{http_code} %{errormsg}' https://$_uh/; else echo 'not tried: no HTTP/3 in curl'; fi" 2>&1 | tail -n 1 | tr -d '\r')
  sbx_ns "ip route flush cache" >/dev/null 2>&1
  _r=INFO
  case $_dns in *" A: bytes="*) ;; *) _r=FAIL ;; esac
  hres "cable.mtu.$1.udp" $_r "sandbox (MTU $1) through gw-a (WAN 1500): DNS from gw-a's resolver (EDNS 65000, UDP only):$_dns 8000 B to $_uh:443 with DF: $_df, gw-a $(snmp_delta "$_c0" "$_c1"); without DF: $_nd, gw-a $(snmp_delta "$_c1" "$_c2"); QUIC GET: $_q"
}

# mtu_gw_rules: how gw-a's ruleset treats sandbox's TCP (MSS clamping, redirects to a proxy) and
# the MTU of its other links
mtu_gw_rules() {
  _x=$(in_gw "docker exec gw-a sh -c 'iptables-save 2>/dev/null; nft list ruleset 2>/dev/null' | grep -i -e TCPMSS -e 'maxseg' -e REDIRECT -e TPROXY -e 'dnat' | sort -u | head -n 8 | tr '\n' '|'" 2>/dev/null | cut -c1-600)
  _l=$(gwa_ns "ip -o link show" 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "mtu") printf "%s %s, ", $2, $(i + 1) }')
  _w=$(in_gw "ip -o route get 1.1.1.1" 2>/dev/null | awk '{ for (i = 1; i < NF; i++) if ($i == "dev") print $(i + 1) }' | head -n 1)
  _wm=; [ -n "$_w" ] && _wm=$(in_gw "cat /sys/class/net/$_w/mtu" 2>/dev/null | tr -d '\r\n')
  hres cable.mtu.gw-rules INFO "gw-a's links: ${_l%, }; the gw VM's WAN ${_w:-?} mtu ${_wm:-?}; MSS / proxy rules in gw-a: ${_x:-none matched}"
}

# cable_mtu_sweep: wire a at each MTU of CABLE_MTUS: a ping with DF of a full frame each way, iperf3
# up and down at full speed and up at CABLE_RATE, the gateway's way out; then wire a back at
# CABLE_MTU. One table row at the end.
cable_mtu_sweep() {
  [ -n "$CABLE_MTUS" ] || return 0
  if [ "$CABLE" != vsock ]; then hres cable.mtu INFO "not measured: CABLE_MTUS needs CABLE=vsock"; return 0; fi
  note "   wire a at MTU $CABLE_MTUS"
  rsh spike-zone "sudo incus file push --create-dirs --mode 0755 /opt/spike/wire/udp-probe.py sandbox/opt/wire/udp-probe.py" \
    || hres cable.mtu.push FAIL "incus file push udp-probe.py into sandbox failed"
  mtu_gw_rules
  _tab=
  for _m in $CABLE_MTUS; do
    mtu_set "$_m"; set -- $MTU_GOT
    if [ "${1:-}" != "$_m" ] || [ "${2:-}" != "$_m" ]; then
      hres "cable.mtu.$_m" FAIL "MTU not set on both ends: sandbox eth0 ${1:-?}, gw-a lan0 ${2:-?}${MTU_ERR:+: $MTU_ERR}"
      _tab="$_tab | $_m: not set"
      continue
    fi
    _s=$((_m - 28))
    _a=$(sbx_ns "ping -c 3 -i 0.2 -W 2 -M do -s $_s -q 10.100.1.1" 2>&1 | grep -o '[0-9]* received' | cut -d' ' -f1)
    _b=$(gwa_ns "ping -c 3 -i 0.2 -W 2 -M do -s $_s -q 10.100.1.2" 2>&1 | grep -o '[0-9]* received' | cut -d' ' -f1)
    _r=PASS; [ "${_a:-0}" -ge 2 ] && [ "${_b:-0}" -ge 2 ] || _r=FAIL
    hres "cable.mtu.$_m.frame" $_r "ping with DF, $_s bytes of payload (frame $((_m + 14))): sandbox -> gw-a ${_a:-0}/3, gw-a -> sandbox ${_b:-0}/3"
    _up='?'; _upg='?'; _dn='?'; _c5='?'; _r5='?'; _rt='?'
    if _o=$(in_gw "bash /opt/spike/gw-iperf.sh start a" 2>&1); then
      mtu_iperf "$_m" tcp.up "sandbox -> gw-a" && { _up=$MI_V; _upg=$MI_PG; _rt=$MI_RT; }
      mtu_iperf "$_m" tcp.down "gw-a -> sandbox" -R && _dn=$MI_V
      mtu_iperf "$_m" cpu500 "sandbox -> gw-a at $CABLE_RATE" -b "$CABLE_RATE" && { _r5=$MI_V; _c5=$MI_CPU; }
    else
      hres "cable.mtu.$_m.tcp" FAIL "not measured: no iperf3 server in gw-a: $(echo "$_o" | tail -n 1 | cut -c1-160)"
    fi
    in_gw "bash /opt/spike/gw-iperf.sh stop a" >/dev/null 2>&1
    mtu_gw "$_m"
    mtu_udp "$_m"
    _tab="$_tab | $_m: up $_up Mbit/s (retr $_rt, cpu $_upg%/Gbit/s), down $_dn, cpu ${_c5}% at ${_r5} Mbit/s"
  done
  mtu_set "$CABLE_MTU"; set -- $MTU_GOT
  _r=INFO; [ "${1:-}" = "$CABLE_MTU" ] && [ "${2:-}" = "$CABLE_MTU" ] || _r=FAIL
  hres cable.mtu.table $_r "wire a (sandbox -> gw-a, CABLE=vsock; cpu: vfkit, VM processes and relays, % of one CPU)${_tab}; back at MTU $CABLE_MTU: sandbox ${1:-?}, gw-a ${2:-?}"
}

# cable_run: the cable rows (wire.sh, before the attacks: the guard is still counting, nothing
# else runs)
cable_run() {
  note "6. the cables ($CABLE): idle CPU, ping, iperf3$([ "$CABLE" = vsock ] && echo ', the relays, a relay restart')"
  : > "$R/cable.tsv"
  cable_kv mode "$CABLE"
  cable_kv host "$(sysctl -n machdep.cpu.brand_string 2>/dev/null), macOS $(sw_vers -productVersion 2>/dev/null)"
  cable_kv run "$TS"
  [ "$CABLE" = vsock ] && cable_links
  cable_idle
  cable_ping a 1 in_sandbox
  cable_ping b 2 in_trusted
  if _s=$(in_gw "bash /opt/spike/gw-iperf.sh start a" 2>&1); then
    cable_iperf cable.tcp.a.up in_sandbox 1 "sandbox -> gw-a"
    cable_iperf cable.tcp.a.down in_sandbox 1 "gw-a -> sandbox" -R
    cable_iperf cable.tcp.a.up4 in_sandbox 1 "sandbox -> gw-a, 4 streams" -P 4
  else
    hres cable.tcp.a INFO "not measured: no iperf3 server in gw-a: $(echo "$_s" | tail -n 1 | cut -c1-160)"
  fi
  in_gw "bash /opt/spike/gw-iperf.sh stop a" >/dev/null 2>&1
  if _s=$(in_gw "bash /opt/spike/gw-iperf.sh start b" 2>&1); then
    cable_iperf cable.tcp.b.up in_trusted 2 "trusted -> gw-b"
  else
    hres cable.tcp.b INFO "not measured: no iperf3 server in gw-b: $(echo "$_s" | tail -n 1 | cut -c1-160)"
  fi
  in_gw "bash /opt/spike/gw-iperf.sh stop b" >/dev/null 2>&1
  cable_mtu_sweep
  if [ "$CABLE" = vsock ]; then
    cable_bad   # before the restart: the new relay's counters start at 0
    cable_restart
  fi
  cable_compare
}
