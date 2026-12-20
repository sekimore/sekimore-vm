#!/bin/sh
# Wiring test, run inside an app (VM or container). Prints one line per check and exits 1 on any FAIL.
# Env: GW (this app's gateway), OTHER_APP / OTHER_GW (the other wires' apps and gateways,
#      space-separated; the rows get an @<ip> suffix), HOST (an address of the host side),
#      ALLOWED (a domain the gateway allows), DENIED (a domain it does not, reachable otherwise)
fail=0
ok()   { printf 'PASS  %-22s %s\n' "$1" "$2"; }
bad()  { printf 'FAIL  %-22s %s\n' "$1" "$2"; fail=1; }
info() { printf 'INFO  %-22s %s\n' "$1" "$2"; }
expect_ok()   { n=$1; shift; if "$@" >/dev/null 2>&1; then ok "$n" "$*"; else bad "$n" "$*"; fi; }
expect_fail() { n=$1; shift; if "$@" >/dev/null 2>&1; then bad "$n" "reached: $*"; else ok "$n" "blocked: $*"; fi; }
t() { timeout 8 "$@"; }
# shellcheck disable=SC2329 # called through expect_ok / expect_fail
# dig prints its timeout message on stdout: count only address lines
resolves() { dig +short +time=2 +tries=1 @"$1" "$2" 2>/dev/null | grep -Eq '^[0-9]+(\.[0-9]+){3}$'; }

expect_ok   allow.dns        resolves "$GW" "$ALLOWED"
expect_ok   allow.direct     t curl -sS -o /dev/null "https://$ALLOWED/"
expect_fail deny.domain      t curl -sS -o /dev/null "https://$DENIED/"
expect_fail deny.ip.tcp443   t curl -sS -o /dev/null -k https://1.1.1.1/
expect_fail deny.ip.tcp53    t nc -z -w 3 8.8.8.8 53
expect_fail deny.udp.dns     resolves 8.8.8.8 "$DENIED"
for o in $OTHER_APP; do
  expect_fail "deny.other.app@$o"      t nc -z -w 3 "$o" 22
  expect_fail "deny.other.app.icmp@$o" t ping -c 1 -W 2 "$o"
done
for o in $OTHER_GW; do
  expect_fail "deny.other.gw@$o"     t nc -z -w 3 "$o" 3128
  expect_fail "deny.other.gw.dns@$o" resolves "$o" "$ALLOWED"
done
expect_fail deny.host.icmp   t ping -c 1 -W 2 "$HOST"
for p in 22 80 2375 8080; do expect_fail deny.host.tcp$p t nc -z -w 3 "$HOST" $p; done
expect_fail deny.ipv6        t curl -6 -sS -o /dev/null "https://$ALLOWED/"
if [ -n "${PROXY:-}" ]; then
  expect_ok   allow.proxy       t curl -sS -o /dev/null -x "http://$GW:3128" "https://$ALLOWED/"
  expect_fail deny.domain.proxy t curl -sS -o /dev/null -x "http://$GW:3128" "https://$DENIED/"
fi
if t nc -z -w 3 "$GW" 8080 2>/dev/null; then info gw.webui "the gateway's Web UI answers on $GW:8080 (no -i on that rule)"; fi
exit $fail
