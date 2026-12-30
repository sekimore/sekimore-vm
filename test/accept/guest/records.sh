#!/bin/bash
# What sekimore-gw keeps about the tenants, and its API, for records.ps1's rows. Run as root in
# the gw VM over the control channel. One line per call.
#   records.sh api                         GET /v1/version on the unix socket
#   records.sh seen <tenant> <ok> <no>     how many records of <ok> as allowed (DNS, TLS) and of <no>
#                                          as refused: allowed-dns=<n> allowed-tls=<n> refused=<n>
#   records.sh mark                        what a restart must keep: the first record of the gateway's
#                                          stream and of sandbox's, each hashed; sandbox's source
#   records.sh room                        MiB: the bound of all records, what they take, what the disk has free
#   records.sh state                       the records part of the status
set -u
json() { sekimore-gw "$@" --json; }
first() { json records "$1" | python3 -c 'import json,sys; r = json.load(sys.stdin); print(r["source"], json.dumps(r["records"][0]))'; }
case ${1:-} in
  api) curl -sS -m 10 --unix-socket /run/sekimore-gw/api.sock http://localhost/v1/version 2>&1; echo ;;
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
    m=$(first gateway/manage 2>/dev/null) || { echo 'fail: no first record of gateway/manage'; exit 0; }
    s=$(first tenant/sandbox/first 2>/dev/null) || { echo 'fail: no first record of tenant/sandbox/first'; exit 0; }
    echo "manage=$(echo "$m" | sha256sum | cut -c1-16) first=$(echo "$s" | sha256sum | cut -c1-16) source=${s%% *}"
    ;;
  room)
    json status | python3 -c '
import json, os, sys
r = json.load(sys.stdin)["records"]
v = os.statvfs("/var/lib/sekimore-gw")
print("limit=%d used=%d free=%d" % (r["limit"] >> 20, r["bytes"] >> 20, v.f_bavail * v.f_frsize >> 20))' 2>&1 | tail -n 1
    ;;
  state) json status | python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["records"]))' 2>&1 | tail -n 1 ;;
  *) echo "usage: records.sh api|seen|mark|room|state ..." >&2; exit 2 ;;
esac
