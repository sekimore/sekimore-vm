#!/bin/bash
# What sekimore-gw keeps about the tenants, and its API, for records.ps1's rows. Run as root in
# the gw VM over the control channel. One line per call.
#   records.sh api                         GET /v1/version on the unix socket
#   records.sh seen <tenant> <ok> <no>     how many records of <ok> as allowed (DNS, TLS) and of <no>
#                                          as refused: allowed-dns=<n> allowed-tls=<n> refused=<n>
#   records.sh newest <tenant>             the number of the newest record of connections
#   records.sh denied <tenant> <ip:port> <after>   the reasons, of the records of connections after that
#                                          number (200 at most), why one to there was refused:
#                                          "<n> x <reason>", or "none"
#   records.sh change                      the code and answer to a change of a tenant that is not there
#   records.sh mark                        what a restart must keep: the first record of the gateway's
#                                          stream and of three of sandbox's, each hashed; sandbox's source
#   records.sh room                        MiB: the bound of all records, what they take, what the disk has free
#   records.sh state                       the records part of the status
set -u
json() { sekimore-gw "$@" --json; }
first() { json records "$1" | python3 -c 'import json,sys; r = json.load(sys.stdin); print(r["source"], json.dumps(r["records"][0]))'; }
case ${1:-} in
  api) curl -sS -m 10 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/version 2>&1; echo ;;
  change)
    curl -sS -m 10 --unix-socket /run/sekimore-gw/api.sock -X PUT -H 'Content-Type: application/json' -d '{}' \
      -w ' %{http_code}' http://localhost/v1/tenants/none 2>&1
    echo
    ;;
  newest)
    sekimore-gw records "tenant/$2/conn" --last 1 --json | python3 -c '
import json, sys
print(json.load(sys.stdin)["records"][-1]["seq"])' 2>&1 | tail -n 1
    ;;
  denied)
    sekimore-gw records "tenant/$2/conn" --last 200 --json | python3 -c '
import collections, json, sys
to, after = sys.argv[1], int(sys.argv[2])
r = json.load(sys.stdin)["records"]
c = collections.Counter(x["reason"] for x in r if x.get("event") == "deny" and x.get("orig") == to and x["seq"] > after)
print("; ".join("%d x %s" % (n, w) for w, n in c.items()) or "none")' "$3" "${4:-}" 2>&1 | tail -n 1
    ;;
  seen)
    json records "tenant/$2/first" | python3 -c '
import json, sys
ok, no = sys.argv[1:]
r = json.load(sys.stdin)["records"]
n = lambda **w: sum(all(x.get(k) == v for k, v in w.items()) for x in r)
print("allowed-dns=%d allowed-tls=%d refused=%d" % (
    n(name=ok, kind="dns", verdict="allowed"), n(name=ok, kind="tls", verdict="allowed"), n(name=no, verdict="refused")))' "$3" "$4" 2>&1 | tail -n 1
    ;;
  mark)
    out='' src=''
    for w in gateway/manage tenant/sandbox/first tenant/sandbox/dns tenant/sandbox/conn; do
      r=$(first "$w" 2>/dev/null) || { echo "fail: no first record of $w"; exit 0; }
      out="$out${w##*/}=$(echo "$r" | sha256sum | cut -c1-16) "
      src=${r%% *}
    done
    echo "${out}source=$src"
    ;;
  room)
    json status | python3 -c '
import json, os, sys
r = json.load(sys.stdin)["records"]
v = os.statvfs("/var/lib/sekimore-gw")
print("limit=%d used=%d free=%d" % (r["limit"] >> 20, r["bytes"] >> 20, v.f_bavail * v.f_frsize >> 20))' 2>&1 | tail -n 1
    ;;
  state) json status | python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["records"]))' 2>&1 | tail -n 1 ;;
  *) echo "usage: records.sh api|change|seen|newest|denied|mark|room|state ..." >&2; exit 2 ;;
esac
