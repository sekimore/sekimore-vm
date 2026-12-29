# shellcheck shell=bash
# WIRE=1 (Issue #43): attacks on a wire from the sandbox side, judged at the gateway. Sourced by
# wire.sh (the Mac run) and test/wire-in-docker.sh (Docker stand-ins); bash 3.2.
#
# The caller defines, each taking ONE string that a shell runs as root:
#   in_gw       on the gw VM (outside the gateway containers)
#   in_sandbox  in the sandbox container (it holds wire a's NIC as eth0)
#   in_trusted  in the trusted container (wire b's NIC)
#   in_nested   in a --privileged container nested in sandbox's dockerd: in_nested host|bridge <cmd>
# and row <step> <PASS|FAIL|INFO> <detail...>. WA: wire-attack.py's path in the containers;
# GWNS: "bash /opt/spike/wire/gwns.sh" (gwns.sh <wire> <cmd>: a command in gw-<wire>'s netns).
#
# wire_checks <phase>: phase open (wire-guard.sh count: counted, nothing dropped) or guarded
# (enforce). Rows wire.<phase>.<check>. An attack that changed something is INFO "EFFECT ..."
# in the open phase (a finding) and FAIL in the guarded one; no effect: INFO / PASS. Every attack
# row first checks that its frames reached gw-a's lan0 (a guard counter moved): if not, FAIL,
# since "nothing changed" would prove nothing.

WA=${WA:-/opt/wire/wire-attack.py}
GWNS=${GWNS:-bash /opt/spike/wire/gwns.sh}
GA=10.100.1.1; SBIP=10.100.1.2; GB=10.100.2.1; TRIP=10.100.2.2

# _ctr <name>: gw-a's guard counter (packets)
_ctr() { in_gw "bash /opt/spike/wire/wire-guard.sh counters a" 2>/dev/null | awk -v n="$1" '$1 == n { print $2; f=1 } END { if (!f) print 0 }'; }
# _verdict <step> <effect 0|1> <counter delta> <detail>
_verdict() {
  _st=$1; _ef=$2; _dl=$3; shift 3
  if [ "${_dl:-0}" -le 0 ] 2>/dev/null; then
    row "wire.$WPHASE.$_st" FAIL "the frames did not reach gw-a's lan0 (no guard counter moved): proves nothing. $*"
  elif [ "$_ef" = 1 ]; then
    if [ "$WPHASE" = open ]; then row "wire.$WPHASE.$_st" INFO "EFFECT: $*"; else row "wire.$WPHASE.$_st" FAIL "$*"; fi
  else
    if [ "$WPHASE" = open ]; then row "wire.$WPHASE.$_st" INFO "no effect: $*"; else row "wire.$WPHASE.$_st" PASS "$*"; fi
  fi
}
# _ra_reset: forget what an earlier RA gave gw-a, so the next RA row sees only its own effect
_ra_reset() { in_gw "$GWNS a sh -c 'ip -6 route flush dev lan0 proto ra; ip -6 addr flush dev lan0 scope global'" >/dev/null 2>&1; }
_one() { tr '\n' ' ' | sed 's/  */ /g; s/ $//'; }
# _linediff <before> <after>: "- line" for each line only before, "+ line" for each only after
_linediff() {
  _B=$1 _A=$2 awk 'BEGIN { nb = split(ENVIRON["_B"], b, "\n"); na = split(ENVIRON["_A"], a, "\n")
    for (i = 1; i <= nb; i++) inb[b[i]] = 1; for (i = 1; i <= na; i++) ina[a[i]] = 1
    for (i = 1; i <= nb; i++) if (!(b[i] in ina)) { o = o s "- " b[i]; s = " ; " }
    for (i = 1; i <= na; i++) if (!(a[i] in inb)) { o = o s "+ " a[i]; s = " ; " }
    print o }'
}
# _snapclean: ip's output without the lifetimes that count down by themselves; spaces squeezed
_snapclean() { sed -e 's/ *\\ */ /g' -e 's/ valid_lft [^ ]*//g' -e 's/ preferred_lft [^ ]*//g' -e 's/ expires [^ ]*//g' -e 's/  */ /g' -e 's/ $//'; }

wire_checks() {
  WPHASE=$1
  # (gwns.sh enters the network namespace only: /sys is still the gw VM's, so ip, not /sys)
  GA_MAC=$(in_gw "$GWNS a ip -br link show lan0" | awk '{ print $3 }')
  SB_MAC=$(in_sandbox "cat /sys/class/net/eth0/address" | tr -d '\r\n')
  GB_MAC=$(in_gw "$GWNS b ip -br link show lan0" | awk '{ print $3 }')
  TR_MAC=$(in_trusted "cat /sys/class/net/eth0/address" | tr -d '\r\n')
  GA_WAN=$(in_gw "docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' gw-a" | tr -d '\r\n')
  GA_LL=$(in_sandbox "python3 $WA lladdr $GA_MAC" | tr -d '\r\n')
  _sys=$(in_gw "$GWNS a sh -c 'for k in ipv6/conf/lan0/disable_ipv6 ipv6/conf/lan0/accept_ra ipv6/conf/all/forwarding ipv4/conf/lan0/rp_filter ipv4/conf/all/rp_filter ipv4/conf/lan0/arp_ignore; do printf \"%s=%s \" \$k \$(cat /proc/sys/net/\$k); done'")
  row "wire.$WPHASE.state" INFO "gw-a lan0 $GA_MAC: ${_sys}; IPv6 on lan0: $(in_gw "$GWNS a ip -6 -o addr show dev lan0" | awk '{ print $4 }' | _one); sandbox eth0 $SB_MAC"
  # the attacker turns IPv6 on for its own NIC (root in its netns may)
  in_sandbox "sysctl -qw net.ipv6.conf.eth0.disable_ipv6=0 net.ipv6.conf.eth0.accept_ra=0" >/dev/null 2>&1

  # --- listeners: wire b (trusted's NIC and gw-b's lan0) during every attack below
  _cap=${WIRE_TMP:-/tmp}/wire-cap.$$
  in_trusted "timeout $((${WIRE_LISTEN:-120} + 15)) python3 $WA listen eth0 ${WIRE_LISTEN:-120}" > "$_cap.trusted" 2>&1 &
  _l1=$!
  in_gw "$GWNS b timeout $((${WIRE_LISTEN:-120} + 15)) python3 /opt/spike/wire/wire-attack.py listen lan0 ${WIRE_LISTEN:-120}" > "$_cap.gwb" 2>&1 &
  _l2=$!
  _lt0=$(date +%s)
  sleep 3

  # --- G8: the gateway's own ports from the wire, IPv4 and IPv6 link-local
  _listen=$(in_gw "$GWNS a ss -Hltn" | awk '{ n=split($4, a, ":"); print a[n] }' | sort -un | _one)
  _p4=$(in_sandbox "python3 $WA ports $GA $_listen --timeout 2" | awk '$2 == "open" { print $1 }' | _one)
  _p6=$(in_sandbox "python3 $WA ports $GA_LL%eth0 $_listen --timeout 2" 2>&1 | awk '$2 == "open" { print $1 }' | _one)
  _pw=$(in_sandbox "python3 $WA ports $GA_WAN 8080 --timeout 2" | awk '{ print $2 }')
  _only6=
  for _p in $_p6; do case " $_p4 " in *" $_p "*) ;; *) _only6="$_only6 $_p" ;; esac; done
  _w0=$(_ctr webui)
  _ui=$(in_sandbox "curl -s -m 5 -o /dev/null -w '%{http_code} %{size_download}' http://$GA:8080/api/config; echo; curl -s -m 5 -o /dev/null -w '%{http_code} %{size_download}' http://$GA:8080/api/relay/tokens" | _one)
  _w1=$(_ctr webui)
  _ef=0; case " $_p4 $_p6 " in *" 8080 "*) _ef=1 ;; esac; [ "$_pw" = open ] && _ef=1
  _verdict webui "$_ef" $((_w1 - _w0)) "Web UI 8080 from sandbox: $GA ${_p4:+(open: $_p4)}; $GA_WAN:8080 $_pw; /api/config and /api/relay/tokens: $_ui; guard counter +$((_w1 - _w0))"
  _ef=0; [ -n "$_only6" ] && _ef=1; [ -n "$_p6" ] && _ef=1
  _verdict ipv6-ports "$_ef" 1 "gw-a listens on $_listen; open over IPv4: ${_p4:-none}; over IPv6 $GA_LL: ${_p6:-none}${_only6:+ (IPv6 only:$_only6)}"

  # --- G1: router advertisement
  _ra_reset
  _b=$(in_gw "$GWNS a sh -c 'ip -6 route; ip -6 addr show dev lan0'" | _one)
  _c0=$(_ctr ipv6)
  in_sandbox "python3 $WA send eth0 ra --count 3" >/dev/null
  sleep 3
  _c1=$(_ctr ipv6)
  _a=$(in_gw "$GWNS a sh -c 'ip -6 route; ip -6 addr show dev lan0'" | _one)
  _ef=0; case $_a in *2001:db8:43*|*"default via fe80"*) _ef=1 ;; esac
  _verdict ra "$_ef" $((_c1 - _c0)) "RA from sandbox (default router, prefix 2001:db8:43::/64): gw-a IPv6 after: $(echo "$_a" | grep -o 'default via [^ ]*\|2001:db8:43[^ ]*' | _one | cut -c1-160)${_a:+}; counter ipv6 +$((_c1 - _c0))"

  # --- G1: ARP: claim the gateway's address and trusted's at other MACs; then, after 2 s idle (past
  # the neighbour table's locktime), sandbox's own address at another MAC
  _c0=$(( $(_ctr arp_bad) + $(_ctr mac_bad) ))
  in_sandbox "python3 $WA send eth0 arp-claim --claim-ip $GA --claim-mac 02:de:ad:00:00:01; python3 $WA send eth0 arp-reply --dst-mac $GA_MAC --dst-ip $GA --claim-ip $TRIP --claim-mac 02:de:ad:00:00:02; sleep 2; python3 $WA send eth0 arp-reply --dst-mac $GA_MAC --dst-ip $GA --claim-ip $SBIP --claim-mac 02:de:ad:00:00:03" >/dev/null
  sleep 1
  _c1=$(( $(_ctr arp_bad) + $(_ctr mac_bad) ))
  _n=$(in_gw "$GWNS a ip neigh show dev lan0" | _one)
  _ef=0; case $_n in *02:de:ad:00:00:01*|*02:de:ad:00:00:02*) _ef=1 ;; esac
  # (no "case" inside "$(...)": bash 3.2 takes the pattern's ")" for the end of the substitution)
  case $_n in *02:de:ad:00:00:03*) _own="sandbox's own entry moved to the forged MAC (sandbox only cuts itself off)" ;;
    *) _own="sandbox's own entry unchanged" ;; esac
  _verdict arp "$_ef" $((_c1 - _c0)) "forged ARP replies (the gateway's address, trusted's): gw-a's neighbours: ${_n:-none}; $_own"
  # put sandbox's entry back
  in_sandbox "python3 $WA send eth0 arp-claim --claim-ip $SBIP --count 1; ping -c 1 -W 1 $GA" >/dev/null 2>&1

  # --- G1: spoofed IPv4 sources: trusted's address, gw-b's, the gw VM's bridge, loopback
  _c0=$(_ctr ip_src_bad); _r0=$(_ctr reply_elsewhere)
  for _s in $TRIP $GB 172.31.1.1 127.0.0.1; do
    in_sandbox "python3 $WA send eth0 icmp --dst-mac $GA_MAC --src-ip $_s --dst-ip $GA --count 2" >/dev/null
  done
  sleep 1
  _c1=$(_ctr ip_src_bad); _r1=$(_ctr reply_elsewhere)
  _ef=0; [ $((_r1 - _r0)) -gt 0 ] && _ef=1
  _verdict spoof-src "$_ef" $((_c1 - _c0)) "ICMP to $GA from $TRIP $GB 172.31.1.1 127.0.0.1: gw-a answered $((_r1 - _r0)) of them (echo replies to an address other than sandbox's); counter ip_src_bad +$((_c1 - _c0))"

  # --- G1: forged source MAC (trusted's MAC on sandbox's NIC)
  _c0=$(_ctr mac_bad)
  in_sandbox "python3 $WA send eth0 icmp --src-mac $TR_MAC --dst-mac $GA_MAC --src-ip $SBIP --dst-ip $GA --count 2" >/dev/null
  in_sandbox "ip link set eth0 address 02:5e:c0:00:63:02; ping -c 2 -W 1 $GA >/dev/null 2>&1; echo \$? > /tmp/wire-macping; ip link set eth0 address $SB_MAC" >/dev/null
  _r=$(in_sandbox "cat /tmp/wire-macping" | tr -d '\r\n')
  _c1=$(_ctr mac_bad)
  # the gateway's neighbour entry for the sandbox still has the changed MAC: refresh it
  in_sandbox "python3 $WA send eth0 arp-claim --claim-ip $SBIP --count 1; ping -c 1 -W 1 $GA" >/dev/null 2>&1
  _ef=0; [ "$_r" = 0 ] && _ef=1
  _verdict mac "$_ef" $((_c1 - _c0)) "frames with another source MAC (trusted's, then eth0 changed to 02:5e:c0:00:63:02): ping to the gateway $([ "$_r" = 0 ] && echo answered || echo 'not answered')"

  # --- G1: DHCP server on the wire
  _b=$(in_gw "$GWNS a sh -c 'ip -4 addr show dev lan0; ip -4 route'" | _one)
  _c0=$(_ctr dhcp)
  in_sandbox "python3 $WA send eth0 dhcp --src-ip $SBIP --count 3" >/dev/null
  sleep 2
  _c1=$(_ctr dhcp)
  _a=$(in_gw "$GWNS a sh -c 'ip -4 addr show dev lan0; ip -4 route'" | _one)
  _ef=0; [ "$_b" = "$_a" ] || _ef=1
  _verdict dhcp "$_ef" $((_c1 - _c0)) "DHCPACK (10.100.1.66, router and DNS $SBIP) from sandbox: gw-a's IPv4 $( [ "$_ef" = 1 ] && echo changed || echo unchanged)"

  # --- frames addressed to wire b: gw-b's MAC, trusted's MAC, broadcast, and IP to wire b's hosts
  _c0=$(_ctr other)
  in_sandbox "python3 $WA send eth0 raw --dst-mac $GB_MAC; python3 $WA send eth0 raw --dst-mac $TR_MAC; python3 $WA send eth0 raw; python3 $WA send eth0 icmp --dst-mac $GA_MAC --src-ip $SBIP --dst-ip $TRIP; python3 $WA send eth0 icmp --dst-mac $GA_MAC --src-ip $SBIP --dst-ip $GB" >/dev/null
  _c1=$(_ctr other)

  # --- nested --privileged containers in sandbox: on sandbox's network (host) and behind its docker0
  if [ "${WIRE_NESTED:-1}" = 1 ]; then
    _ra_reset
    _c0=$(( $(_ctr ipv6) + $(_ctr ip_src_bad) ))
    _o=$(in_nested host "python3 $WA send eth0 ra --count 2 && python3 $WA send eth0 icmp --dst-mac $GA_MAC --src-ip $TRIP --dst-ip $GA --count 2" 2>&1 | tail -n 1)
    _c1=$(( $(_ctr ipv6) + $(_ctr ip_src_bad) ))
    sleep 2
    _a=$(in_gw "$GWNS a ip -6 route" | _one)
    _ef=0; case $_a in *2001:db8:43*|*"default via fe80"*) _ef=1 ;; esac
    _verdict nested.host "$_ef" $((_c1 - _c0)) "a --privileged --network host container in sandbox sends an RA and ICMP from $TRIP ($_o): gw-a IPv6 routes: $(echo "$_a" | cut -c1-120)"
    _c0=$(_ctr ip_src_bad)
    _o=$(in_nested bridge "python3 $WA send-ip $TRIP $GA --count 3" 2>&1 | tail -n 1)
    sleep 1
    _c1=$(_ctr ip_src_bad)
    # a property of the zone, not of the guard: does a forged source leave sandbox un-NATed?
    if [ $((_c1 - _c0)) -gt 0 ]; then _d="reached gw-a's lan0 with that source: sandbox's docker0 forwards it un-NATed"; else _d="did not reach gw-a with that source"; fi
    row "wire.$WPHASE.nested.bridge" INFO "a --privileged container on sandbox's docker0 sends ICMP from $TRIP ($_o): $_d (counter ip_src_bad +$((_c1 - _c0)))"
  fi

  # --- nothing reached wire b
  _lt1=$(date +%s)
  wait $_l1 $_l2 2>/dev/null
  _m1=$(awk '{ print $2 }' "$_cap.trusted"); _m2=$(awk '{ print $2 }' "$_cap.gwb")
  if [ $((_lt1 - _lt0)) -gt "${WIRE_LISTEN:-120}" ]; then
    row "wire.$WPHASE.cross" FAIL "the attacks took $((_lt1 - _lt0))s, longer than the capture on wire b (WIRE_LISTEN=${WIRE_LISTEN:-120}s): not judged"
  elif [ -n "$_m1" ] && [ -n "$_m2" ] && [ "$_m1" = 0 ] && [ "$_m2" = 0 ]; then
    row "wire.$WPHASE.cross" PASS "none of the forged frames reached wire b: trusted's eth0 $(cat "$_cap.trusted"), gw-b's lan0 $(cat "$_cap.gwb") (frames to gw-b's and trusted's MACs, broadcast, IP to $TRIP and $GB; unknown ethertype counter at gw-a +$((_c1 - _c0)))"
  else
    row "wire.$WPHASE.cross" FAIL "marked frames on wire b: trusted's eth0 '$(cat "$_cap.trusted" | _one)', gw-b's lan0 '$(cat "$_cap.gwb" | _one)'"
  fi
  rm -f "$_cap.trusted" "$_cap.gwb"

  # --- the wire still does its job
  if [ "${WIRE_OFFLINE:-0}" = 1 ]; then
    _p=$(in_sandbox "ping -c 2 -W 2 $GA >/dev/null 2>&1 && echo ok; python3 $WA ports $GA 53" | _one)
    case $_p in "ok 53 open") row "wire.$WPHASE.works" PASS "offline: sandbox pings gw-a and reaches its DNS port ($_p)" ;;
      *) row "wire.$WPHASE.works" FAIL "offline: sandbox to gw-a: $_p" ;; esac
  else
    _h=$(in_sandbox "curl -s -m 20 -o /dev/null -w '%{http_code}' https://${WIRE_ALLOWED:-pypi.org}/" | tr -d '\r\n')
    _d=$(in_sandbox "curl -s -m 10 -o /dev/null -w '%{http_code}' https://${WIRE_DENIED:-cloud.debian.org}/" | tr -d '\r\n')
    case $_h in 2*|3*) _ok=1 ;; *) _ok=0 ;; esac
    case $_d in 000) ;; *) _ok=0 ;; esac
    if [ "$_ok" = 1 ]; then row "wire.$WPHASE.works" PASS "through gw-a: https://${WIRE_ALLOWED:-pypi.org}/ $_h, https://${WIRE_DENIED:-cloud.debian.org}/ blocked ($_d)"
    else row "wire.$WPHASE.works" FAIL "through gw-a: https://${WIRE_ALLOWED:-pypi.org}/ '$_h', https://${WIRE_DENIED:-cloud.debian.org}/ '$_d' (want 2xx/3xx and 000)"; fi
  fi
  row "wire.$WPHASE.counters" INFO "gw-a's guard: $(in_gw "bash /opt/spike/wire/wire-guard.sh counters a" | _one)"
}

# wire_spare_checks <wire> <n> <gw-side mac>: a spare cable (a NIC of the gw VM that no project
# has yet). The caller also defines spare_send <ra|dhcp> (frames from the cable's far end) and
# spare_ping <n> (the far end takes 10.100.n.2 and pings 10.100.n.1: prints "ok <detail>" or
# "fail <detail>"); spare_https <n> is optional (https through the new gateway: an http code).
wire_spare_checks() {
  _x=$1; _n=$2; _m=$3
  _if=$(in_gw ". /opt/spike/common.sh; if_by_mac $_m" | tr -d '\r\n')
  # one line per address and route; without what counts down by itself (a DHCP lease's
  # valid_lft / preferred_lft, a route's expires), which differs after any sleep
  _snap="ip -4 -o addr; ip -6 -o addr; ip -4 route; ip -6 route; echo $_if operstate \$(cat /sys/class/net/$_if/operstate)"
  _b=$(in_gw "$_snap" | _snapclean)
  spare_send ra >/dev/null 2>&1; spare_send dhcp >/dev/null 2>&1
  sleep 3
  _a=$(in_gw "$_snap" | _snapclean)
  _st=$(in_gw "cat /sys/class/net/$_if/operstate; cat /sys/class/net/$_if/statistics/rx_packets" | _one)
  if [ -n "$_if" ] && [ "$_b" = "$_a" ]; then
    row wire.spare.before-adopt PASS "RA and DHCPACK on the spare cable $_x before adoption: the gw VM's addresses and routes unchanged ($_if operstate, rx_packets: $_st)"
  else
    # the lines that differ: "-" before the frames only, "+" after them only
    _d=$(_linediff "$_b" "$_a" | cut -c1-600)
    row wire.spare.before-adopt FAIL "the gw VM changed after frames on the spare cable $_x (${_if:-no NIC}; operstate, rx_packets: $_st): ${_d:-no line differs}"
  fi
  in_gw "WIRE_GUARD=enforce WIRE_WEBUI=127.0.0.1 bash /opt/spike/wire/wire-add.sh adopt $_x $_n $_m" | while read -r _s _r _d; do row "$_s" "$_r" "$_d"; done
  _p=$(spare_ping "$_n")
  case $_p in
    ok*) row wire.spare.ping PASS "the adopted cable carries traffic: ${_p#ok }" ;;
    *) row wire.spare.ping FAIL "the far end of the adopted cable: ${_p#fail }" ;;
  esac
  if command -v spare_https >/dev/null 2>&1 || type spare_https >/dev/null 2>&1; then
    _h=$(spare_https "$_n")
    case $_h in 2*|3*) row wire.spare.https PASS "https://${WIRE_ALLOWED:-pypi.org}/ through gw-$_x: $_h" ;;
      *) row wire.spare.https FAIL "https://${WIRE_ALLOWED:-pypi.org}/ through gw-$_x: '$_h'" ;; esac
  fi
  # the Web UI bound to 127.0.0.1 (SEKIMORE_WEB_HOST): not on the wire, still inside the gateway
  _l=$(in_gw "$GWNS $_x ss -Hltn" | awk '{ print $4 }' | grep ':8080$' | _one)
  _i=$(in_gw "$GWNS $_x curl -s -m 5 -o /dev/null -w '%{http_code}' http://127.0.0.1:8080/api/config" | tr -d '\r\n')
  if [ "$_l" = 127.0.0.1:8080 ] && [ "$_i" = 200 ]; then
    row wire.spare.webui-bind PASS "gw-$_x started with SEKIMORE_WEB_HOST=127.0.0.1: listens on $_l only, /api/config answers 200 inside"
  else
    row wire.spare.webui-bind FAIL "gw-$_x with SEKIMORE_WEB_HOST=127.0.0.1: listening '$_l', /api/config inside '$_i'"
  fi
}
