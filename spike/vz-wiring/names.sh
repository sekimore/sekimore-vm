# shellcheck shell=bash
# Host side of NAMES=1 (Issue #5), sourced by run.sh (bash 3.2): open the services in the app VMs
# from the Mac's browser by name, http://<name>.<project>.<domain>:<port>/ (project = the VM's
# name). names.py proxy listens on 127.0.0.1 only and reaches each VM over its own vsock socket
# (port NAMES_VSOCK: names-agent.py in the VM), never over the cable and the gateway.
# Uses run.sh's W R PY HERE APPS MAC_ADDR WAN GV_HOST and hres / note / pid_of / is_ours / rsh.

NAMES_PORTS=${NAMES_PORTS:-web:18480 dev:18482 v6:18483 vmroot:18484 late:18485}
NAMES_PROXY_PORT=${NAMES_PROXY_PORT:-18479}
NAMES_VSOCK=${NAMES_VSOCK:-7100}
NAMES_POLL=${NAMES_POLL:-0.25}
export NAMES_PORTS NAMES_VSOCK NAMES_POLL
NM_CFG=$W/run/names.json

nm_port() { for _p in $NAMES_PORTS; do [ "${_p%%:*}" = "$1" ] && { echo "${_p#*:}"; return 0; }; done; return 1; }

# names_cleanup: the proxy (finish, clean)
names_cleanup() {
  _p=$(pid_of names-proxy)
  if is_ours "$_p" "names.py proxy"; then kill -TERM "$_p" 2>/dev/null; fi
  return 0
}

# names_prepare: the proxy's config, before the app seeds (run.sh step 5)
names_prepare() {
  # shellcheck disable=SC2086 # APPS is a list
  "$PY" "$HERE/names.py" config --work "$W" --projects "$APPS" --ports "$NAMES_PORTS" \
    --proxy-port "$NAMES_PROXY_PORT" --vsock "$NAMES_VSOCK" --domains "${NAMES_DOMAINS:-localhost test}" > "$NM_CFG" \
    || die "names.py config failed"
}

# nm_curl <step> <want text> <curl args...>: a PASS row when the body has the text
nm_curl() {
  _s=$1; _w=$2; shift 2
  _o=$(curl -s -m 10 "$@" 2>&1); _rc=$?
  _o1=$(echo "$_o" | head -n 1 | cut -c1-120)
  if [ $_rc = 0 ] && echo "$_o" | grep -q "$_w"; then hres "$_s" PASS "curl $*: $_o1"
  else hres "$_s" FAIL "curl $*: rc $_rc, want '$_w': $_o1"; fi
}

names_run() {
  note "11. names in the host browser (NAMES=1)"
  pp=$NAMES_PROXY_PORT
  rm -f "$W/run/names-audit.log"
  keep=; [ "${NAMES_KEEP_DOMAIN_COOKIES:-0}" = 1 ] && keep=--keep-domain-cookies
  # shellcheck disable=SC2086 # keep is one flag or nothing
  "$PY" "$HERE/names.py" proxy --config "$NM_CFG" --audit "$W/run/names-audit.log" $keep > "$W/run/names-proxy.log" 2>&1 &
  echo $! > "$W/run/names-proxy.pid"
  i=0; while ! grep -q "listening on" "$W/run/names-proxy.log" 2>/dev/null && alive "$(pid_of names-proxy)" && [ $i -lt 50 ]; do sleep 0.2; i=$((i + 1)); done
  if grep -q "listening on" "$W/run/names-proxy.log"; then
    hres names.proxy.start PASS "$(grep "listening on" "$W/run/names-proxy.log" | sed 's/.*names.py: //')"
  else
    hres names.proxy.start FAIL "$(tail -n 1 "$W/run/names-proxy.log" | cut -c1-200) (NAMES_PROXY_PORT= / NAMES_PORTS= to move it)"
    return
  fi
  for vm in $APPS; do
    if grep -aq "SPIKE $vm.names.ready status=ok" "$W/vm/$vm/serial.log" 2>/dev/null; then hres "names.$vm.ready" PASS "names-agent.py and the services are up in $vm"
    else hres "names.$vm.ready" FAIL "$vm did not finish names-setup.sh (see its names.* rows)"; fi
  done

  # every name of every project: a Host header (no name resolution involved), the name itself
  # (curl's own resolution of *.localhost), and *.test through the PAC proxy
  for vm in $APPS; do
    for np in $NAMES_PORTS; do
      n=${np%%:*}; p=${np#*:}
      case $n in vmroot|late) continue ;; esac
      nm_curl "names.curl.$vm.$n" "$n on $vm" -H "Host: $n.$vm.localhost:$p" "http://127.0.0.1:$p/"
      nm_curl "names.pac.$vm.$n" "$n on $vm" -x "http://127.0.0.1:$pp" "http://$n.$vm.test:$p/"
    done
  done
  for vm in $APPS; do
    p=$(nm_port web) || break
    o=$(curl -s -m 10 "http://web.$vm.localhost:$p/" 2>&1); rc=$?
    hres "names.curl-resolve.$vm" INFO "curl http://web.$vm.localhost:$p/ (curl's own lookup of *.localhost): rc $rc $(echo "$o" | head -n 1 | cut -c1-100)"
  done
  o=$(curl -s -m 5 "http://127.0.0.1:$pp/proxy.pac" | grep -c 'PROXY 127.0.0.1')
  if [ "$o" -ge 1 ]; then hres names.pac.file PASS "http://127.0.0.1:$pp/proxy.pac sends the configured domains to PROXY 127.0.0.1:$pp"
  else hres names.pac.file FAIL "http://127.0.0.1:$pp/proxy.pac has no PROXY line"; fi

  # Set-Cookie's Domain= as the browser gets it (web.conf's /set)
  for vm in $APPS; do
    p=$(nm_port web) || break
    h=$(curl -s -m 10 -D - -o /dev/null -H "Host: web.$vm.localhost:$p" "http://127.0.0.1:$p/set" | tr -d '\r' | grep -i '^set-cookie:')
    if [ "$(echo "$h" | grep -c .)" != 3 ]; then hres "names.cookie-domain.$vm" FAIL "expected 3 Set-Cookie from /set, got: $(echo "$h" | tr '\n' ' ' | cut -c1-200)"
    elif echo "$h" | grep -i "hdr_domain_" | grep -qi "domain *="; then hres "names.cookie-domain.$vm" FAIL "Domain=localhost reached the browser: $(echo "$h" | grep -i hdr_domain_)"
    elif [ "${NAMES_KEEP_DOMAIN_COOKIES:-0}" != 1 ] && echo "$h" | grep -qi "domain *="; then hres "names.cookie-domain.$vm" FAIL "Domain= reached the browser: $(echo "$h" | grep -i "domain *=" | head -n 1)"
    else hres "names.cookie-domain.$vm" PASS "Set-Cookie from /set: $(echo "$h" | sed 's/^[^:]*: *//' | tr '\n' '|' | cut -c1-200)"; fi
  done

  # the refusals, one request per connection, the LAN address
  lan=; [ -n "${MAC_ADDR:-}" ] && [ "$MAC_ADDR" != 127.0.0.1 ] && lan=$MAC_ADDR
  "$PY" "$HERE/names.py" check --config "$NM_CFG" --lan "$lan" > "$W/run/names-check.out" 2>&1
  _n=0
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d"; _n=$((_n + 1)) ;; esac
  done < "$W/run/names-check.out"
  [ $_n -gt 0 ] || hres names.check FAIL "names.py check printed no rows: $(tail -n 1 "$W/run/names-check.out" | cut -c1-200)"
  [ -n "$lan" ] || hres names.lan INFO "not measured: no LAN address of the Mac"
  # gvproxy: the gw VM does not reach the Mac's loopback, where the proxy listens
  # (the control: run.sh's gw80, the gw VM reaches gvproxy's gateway with the same nc)
  if [ "$WAN" = gvproxy ] && p=$(nm_port web); then
    if [ -z "${gw80:-}" ]; then hres names.gw-loopback INFO "not measured: the gw VM did not reach gvproxy's gateway either"
    elif rsh spike-gw "nc -z -w 5 $GV_HOST $p" >/dev/null 2>&1; then hres names.gw-loopback FAIL "the gw VM reaches the Mac's 127.0.0.1:$p via $GV_HOST"
    else hres names.gw-loopback PASS "the gw VM does not reach the proxy on the Mac's 127.0.0.1:$p via $GV_HOST"; fi
  fi
  lp=$(pid_of names-proxy)
  hres names.lsof INFO "$(lsof -nP -a -p "$lp" -iTCP -sTCP:LISTEN 2>&1 | awk 'NR > 1 { print $9 }' | sort -u | tr '\n' ' ')"

  # a new listener in dev, seen from the Mac: start it over ssh, then poll the VM's LIST
  vm1=${APPS%% *}
  if p=$(nm_port late); then
    t0=$("$PY" -c 'import time; print("%.3f" % time.time())')
    if out=$(rsh "spike-$vm1" "sudo bash /opt/spike/names/names-setup.sh late" 2>&1); then
      t1=$("$PY" -c 'import time; print("%.3f" % time.time())')
      seen=
      i=0
      while [ $i -lt 300 ]; do
        case " $("$PY" "$HERE/names.py" list --config "$NM_CFG" --project "$vm1" 2>/dev/null) " in
          *" $p "*) seen=$("$PY" -c 'import time; print("%.3f" % time.time())'); break ;;
        esac
        sleep 0.1; i=$((i + 1))
      done
      if [ -n "$seen" ]; then
        hres names.detect.late PASS "$vm1: a new listener in dev on $p seen from the Mac $(awk -v a="$t1" -v b="$seen" 'BEGIN { printf "%.2f", b - a }')s after ssh returned ($(awk -v a="$t0" -v b="$seen" 'BEGIN { printf "%.2f", b - a }')s with the ssh; poll ${NAMES_POLL}s in the VM, 0.1s on the Mac)"
        nm_curl "names.curl.$vm1.late" "late on $vm1" -H "Host: late.$vm1.localhost:$p" "http://127.0.0.1:$p/"
      else
        hres names.detect.late FAIL "$vm1: a new listener on $p not seen from the Mac within 30s"
      fi
    else
      hres names.detect.late INFO "not measured: $(echo "$out" | tail -n 1 | cut -c1-160)"
    fi
  fi

  # several connections at once through one vsock socket (a browser opens about six)
  if p=$(nm_port web); then
    ok=$(i=0; while [ $i -lt 16 ]; do echo $i; i=$((i + 1)); done \
      | xargs -P 16 -I{} curl -s -m 20 -o /dev/null -w '%{http_code}\n' -H "Host: web.$vm1.localhost:$p" "http://127.0.0.1:$p/?n={}" \
      | grep -c '^200$')
    if [ "$ok" = 16 ]; then hres names.parallel PASS "16 requests at once to web.$vm1: 16 x 200"
    else hres names.parallel FAIL "16 requests at once to web.$vm1: $ok x 200"; fi
    o=$(curl -s -m 60 -o /dev/null -w '%{http_code} %{size_download} %{time_total}' -H "Host: web.$vm1.localhost:$p" "http://127.0.0.1:$p/files/big.bin")
    hres names.throughput INFO "$(echo "$o" | awk '$1 == 200 && $3 > 0 { printf "%.0f Mbit/s (%.1f MB in %.2fs)", $2 * 8 / $3 / 1e6, $2 / 1e6, $3; ok = 1 } END { if (!ok) print "not measured: " $0 }'): web.$vm1 /files/big.bin, Mac -> proxy -> vsock -> dev -> nginx"
  fi
  "$PY" "$HERE/names.py" audit --config "$NM_CFG" --file "$W/run/names-audit.log" > "$W/run/names-audit.out" 2>&1
  while read -r _s _st _d; do
    case $_st in PASS|FAIL|INFO) hres "$_s" "$_st" "$_d" ;; esac
  done < "$W/run/names-audit.out"
  cp "$W/run/names-proxy.log" "$R/names-proxy.log" 2>/dev/null
  names_browser_note > "$R/names-browser.md"
}

# names_browser_note: what to try by hand while the VMs are up (also printed at the end)
names_browser_note() {
  p=$(nm_port web); a=${APPS%% *}; b=$(echo "$APPS" | awk '{ print $2 }'); b=${b:-$a}
  cat <<EOF
## Issue #5: try in the browser while the VMs are up (the proxy stays until you press Enter)

1. Safari, then Chrome: open http://web.$a.localhost:$p/ (and http://dev.$a.localhost:$(nm_port dev)/).
   Does it load? Report the browser and its version, and macOS's.
2. Cookies, in each browser, in a new private window (Safari keeps Domain=localhost cookies from
   an earlier run): open http://web.$a.localhost:$p/set, then http://web.$b.localhost:$p/
   and copy its "cookies received:" line. Any *_$a cookie there crossed from $a to $b.
   The proxy drops Domain= from headers, so Safari is expected to show js_domain_$a only.
3. Optional, .test through the PAC file without changing system settings (Chrome, a throwaway profile):
     open -na "Google Chrome" --args --user-data-dir="\$(mktemp -d)" --proxy-pac-url=http://127.0.0.1:$NAMES_PROXY_PORT/proxy.pac http://web.$a.test:$p/set
   then http://web.$b.test:$p/ in the same window. Safari uses only the system's proxy settings
   (changing them needs an admin password): not part of this run.
Status page: http://127.0.0.1:$NAMES_PROXY_PORT/
EOF
}
