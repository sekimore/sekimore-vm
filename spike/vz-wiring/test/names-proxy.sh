#!/bin/bash
# NAMES=1 (Issue #5): names.py proxy against stand-in agents, no VM and no docker. Two benign
# projects (app-a, app-b) and one whose root replaced the agent (app-x, test/fake-names-agent.py
# --evil). Under Python 3.9 when there is one (macOS's python3 is 3.9).
#   bash test/names-proxy.sh          (NAMES_PY=python3.x to pick the python)
# Ports 28479-28485 on 127.0.0.1.
# shellcheck disable=SC2016,SC2034 # the checks are eval'd strings
set -u
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
py=${NAMES_PY:-$(command -v python3.9 || command -v python3)}
tmp=$(mktemp -d)
pids=
# shellcheck disable=SC2329,SC2317 # run by the EXIT trap
cleanup() { for p in $pids; do kill "$p" 2>/dev/null; done; rm -rf "$tmp"; }
trap cleanup EXIT
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }
echo "python: $("$py" --version 2>&1)"

ports="web:28480 dev:28482 v6:28483 vmroot:28484 late:28485"
mkdir -p "$tmp/run"
"$py" "$kit/names.py" config --work "$tmp" --projects "app-a app-b app-x" --ports "$ports" --proxy-port 28479 > "$tmp/names.json"
for vm in app-a app-b; do
  "$py" "$here/fake-names-agent.py" --unix "$tmp/run/$vm-7100.sock" --vm "$vm" --ports "$ports" --late-file "$tmp/late-$vm" --log "$tmp/req-$vm" &
  pids="$pids $!"
done
"$py" "$here/fake-names-agent.py" --unix "$tmp/run/app-x-7100.sock" --vm app-x --ports "$ports" --evil &
pids="$pids $!"
"$py" "$kit/names.py" proxy --config "$tmp/names.json" --audit "$tmp/audit.log" > "$tmp/proxy.log" 2>&1 &
pp=$!; pids="$pids $pp"
for _ in $(seq 50); do grep -q "listening on" "$tmp/proxy.log" 2>/dev/null && break; sleep 0.1; done
check "proxy listening on 127.0.0.1 only" 'grep -q "listening on 127.0.0.1:28479 127.0.0.1:28480 127.0.0.1:28482 127.0.0.1:28483 127.0.0.1:28484 127.0.0.1:28485$" "$tmp/proxy.log"'

# req <port> <request bytes as printf format>: the whole reply
req() { "$py" -c 'import socket,sys
s=socket.create_connection(("127.0.0.1", int(sys.argv[1])), 40); s.sendall(sys.argv[2].encode().decode("unicode_escape").encode("latin-1")); s.shutdown(socket.SHUT_WR); s.settimeout(40); o=b""
while True:
    try: d=s.recv(65536)
    except Exception: break
    if not d: break
    o+=d
sys.stdout.write(o.decode("latin-1"))' "$1" "$2"; }

check "routing: app-a" 'req 28480 "GET / HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\n\r\n" | grep -q "web on app-a 28480"'
check "routing: app-b on the same port" 'req 28480 "GET / HTTP/1.1\r\nHost: web.app-b.localhost:28480\r\n\r\n" | grep -q "web on app-b 28480"'
check "keep-alive from the VM becomes Connection: close" 'r=$(req 28480 "GET / HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\n\r\n"); echo "$r" | grep -qi "^connection: close" && ! echo "$r" | grep -qi "keep-alive"'
check "trailing dot and upper case in Host" 'req 28480 "GET / HTTP/1.1\r\nHost: WEB.App-B.localhost.:28480\r\n\r\n" | grep -q "web on app-b"'
check ".test in absolute form on the proxy port" 'req 28479 "GET http://dev.app-b.test:28482/x HTTP/1.1\r\nHost: dev.app-b.test:28482\r\n\r\n" | grep -q "dev on app-b 28482 host=dev.app-b.test:28482"'
check "status page lists both projects" 'r=$(req 28479 "GET / HTTP/1.1\r\nHost: 127.0.0.1:28479\r\n\r\n"); echo "$r" | grep -q "^app-a *web *28480 listening" && echo "$r" | grep -q "^app-b *late *28485 -"'
check "PAC file" 'req 28479 "GET /proxy.pac HTTP/1.1\r\nHost: localhost:28479\r\n\r\n" | grep -q "dnsDomainIs(h, \".test\")"'
check "a late listener shows in list" 'touch "$tmp/late-app-a"; "$py" "$kit/names.py" list --config "$tmp/names.json" --project app-a | grep -qw 28485'
check "a second request on the connection is not forwarded" 'r=$(req 28479 "GET http://web.app-a.test:28480/first HTTP/1.1\r\nHost: x\r\n\r\nGET http://web.app-b.test:28480/second HTTP/1.1\r\nHost: x\r\n\r\n"); [ $(echo "$r" | grep -c "^HTTP/1.1") = 1 ] && grep -q "^GET /first " "$tmp/req-app-a" && ! grep -q "/second" "$tmp/req-app-a" "$tmp/req-app-b"'
check "WebSocket through the PAC proxy: CONNECT to a configured name, Domain= dropped from the 101" 'r=$(req 28479 "CONNECT web.app-a.test:28480 HTTP/1.1\r\nHost: web.app-a.test:28480\r\n\r\nGET /ws HTTP/1.1\r\nHost: web.app-a.test:28480\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\nping"); echo "$r" | grep -q "^echo:ping" && echo "$r" | grep -q "^Set-Cookie: w=1$(printf "\r")$"'
check "CONNECT: the request inside goes to the CONNECT target, whatever its Host says" 'r=$(req 28479 "CONNECT web.app-a.test:28480 HTTP/1.1\r\nHost: web.app-a.test:28480\r\n\r\nGET /pinned HTTP/1.1\r\nHost: web.app-b.test:28480\r\n\r\n"); echo "$r" | grep -q "web on app-a 28480 host=web.app-a.test:28480" && ! grep -q "/pinned" "$tmp/req-app-b"'
check "CONNECT: Domain= dropped from a plain response inside" 'r=$(req 28479 "CONNECT web.app-a.test:28480 HTTP/1.1\r\nHost: web.app-a.test:28480\r\n\r\nGET /cookie HTTP/1.1\r\nHost: web.app-a.test:28480\r\n\r\n"); [ $(echo "$r" | grep -ci "^set-cookie:") = 3 ] && ! echo "$r" | grep -qi "domain *="'
check "CONNECT as a browser sends it: the upgrade only after the 200" 'r=$("$py" -c "
import socket, sys, time
s = socket.create_connection((\"127.0.0.1\", 28479)); s.settimeout(5)
s.sendall(b\"CONNECT web.app-a.test:28480 HTTP/1.1\\r\\nHost: web.app-a.test:28480\\r\\n\\r\\n\")
b = b\"\"
while b\"\\r\\n\\r\\n\" not in b: b += s.recv(1)
sys.stdout.write(b.decode())
time.sleep(0.3)
s.sendall(b\"GET /ws HTTP/1.1\\r\\nHost: web.app-a.test:28480\\r\\nConnection: Upgrade\\r\\nUpgrade: websocket\\r\\n\\r\\n\")
o = b\"\"
while b\"\\r\\n\\r\\n\" not in o: o += s.recv(4096)
time.sleep(0.3); s.sendall(b\"ping\"); t = time.time() + 3
while b\"echo:ping\" not in o and time.time() < t: o += s.recv(4096)
sys.stdout.write(o.decode())"); echo "$r" | head -n 1 | grep -q "^HTTP/1.1 200" && echo "$r" | grep -q "^HTTP/1.1 101" && echo "$r" | grep -q "^Set-Cookie: w=1$(printf "\r")$" && echo "$r" | grep -q "echo:ping"'
check "CONNECT: one request per tunnel, no CONNECT inside" 'r=$(req 28479 "CONNECT web.app-a.test:28480 HTTP/1.1\r\nHost: x\r\n\r\nGET /t1 HTTP/1.1\r\nHost: x\r\n\r\nGET /t2 HTTP/1.1\r\nHost: x\r\n\r\n"); [ $(echo "$r" | grep -c "^HTTP/1.1 2") = 2 ] && ! grep -q "/t2" "$tmp/req-app-a" && req 28479 "CONNECT web.app-a.test:28480 HTTP/1.1\r\nHost: x\r\n\r\nCONNECT web.app-b.test:28480 HTTP/1.1\r\nHost: x\r\n\r\n" | grep -q "^HTTP/1.1 400"'
check "CONNECT to anything else: refused" '[ "$(req 28479 "CONNECT 127.0.0.1:22 HTTP/1.1\r\nHost: 127.0.0.1:22\r\n\r\n" | head -n 1 | cut -c1-12)" = "HTTP/1.1 404" ]'
check "Content-Length that is a digit to Python only: 400" 'req 28480 "POST / HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\nContent-Length: \xb2\r\n\r\n" | grep -q "^HTTP/1.1 400"'
check "a 407 from a VM becomes 502 (no proxy password prompt)" 'r=$(req 28480 "GET /407 HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\n\r\n"); echo "$r" | grep -q "^HTTP/1.1 502" && ! echo "$r" | grep -qi "proxy-authenticate"'
check "a header that never ends: 408 within the deadline" 'r=$("$py" -c "import socket,time
s=socket.create_connection((\"127.0.0.1\", 28480)); t=time.time()
for i in range(40):
    try: s.sendall(b\"G\")
    except OSError: break
    time.sleep(0.5)
s.settimeout(5); print(s.recv(100).decode(\"latin-1\").split(chr(13))[0], int(time.time()-t))"); echo "$r" | grep -q "^HTTP/1.1 408 Request Timeout 1[5-7]$"'
check "a request body by Content-Length" 'req 28480 "POST / HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\nContent-Length: 5\r\n\r\nhello" | grep -q "web on app-a"'
check "WebSocket: 101, then both ways" 'req 28480 "GET /ws HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\nping" | grep -q "^echo:ping"'
check "Domain= dropped from Set-Cookie by default" 'r=$(req 28480 "GET /cookie HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\n\r\n"); [ $(echo "$r" | grep -ci "^set-cookie:") = 3 ] && ! echo "$r" | grep -qi "domain *=" && echo "$r" | grep -q "^Set-Cookie: b=2; Path=/"'
check "Domain= dropped from a 101 by default" 'r=$(req 28480 "GET /ws HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\nping"); echo "$r" | grep -q "^Set-Cookie: w=1$(printf "\r")$" && echo "$r" | grep -q "^echo:ping"'

# the VM whose root replaced the agent: every answer becomes a 502/504, nothing else happens
check "evil: \"OK 10.0.0.1:22\" is not OK" 'req 28480 "GET / HTTP/1.1\r\nHost: web.app-x.localhost:28480\r\n\r\n" | grep -q "^HTTP/1.1 502 .*" '
check "evil: not HTTP" 'req 28482 "GET / HTTP/1.1\r\nHost: dev.app-x.localhost:28482\r\n\r\n" | grep -q "^HTTP/1.1 502"'
check "evil: a 100 KiB header line" 'req 28483 "GET / HTTP/1.1\r\nHost: v6.app-x.localhost:28483\r\n\r\n" | grep -q "^HTTP/1.1 502 .*" '
check "evil: a response that claims another host stays on its own name" 'req 28484 "GET / HTTP/1.1\r\nHost: vmroot.app-x.localhost:28484\r\n\r\n" | grep -q "from the evil VM"'
check "a VM that drips its answer line gets 10s in all" 'd=$(mktemp -d); "$py" -c "import socket,os,time,sys
p=sys.argv[1]; s=socket.socket(socket.AF_UNIX); s.bind(p); s.listen(1); c,_=s.accept(); c.recv(100)
for i in range(30):
    try: c.sendall(b\"O\")
    except OSError: break
    time.sleep(1)" "$d/drip.sock" & dp=$!; sleep 0.5; t=$(date +%s); "$py" -c "import sys; sys.path.insert(0, sys.argv[1]); import names
try: names.door(sys.argv[2], \"LIST\")
except OSError: pass" "$kit" "$d/drip.sock"; e=$(( $(date +%s) - t )); kill $dp 2>/dev/null; rm -rf "$d"; [ $e -le 12 ]'
check "evil: silence gives up (10s)" 'req 28485 "GET / HTTP/1.1\r\nHost: late.app-x.localhost:28485\r\n\r\n" | grep -q "^HTTP/1.1 502"'
check "evil: lies in LIST are dropped" '[ -z "$("$py" "$kit/names.py" list --config "$tmp/names.json" --project app-x)" ]'
check "evil: status page survives" 'req 28479 "GET / HTTP/1.1\r\nHost: 127.0.0.1:28479\r\n\r\n" | grep -q "^app-x *web *28480 -"'
check "the proxy still serves the others" 'req 28480 "GET / HTTP/1.1\r\nHost: web.app-a.localhost:28480\r\n\r\n" | grep -q "web on app-a"'
check "audit: only the VMs' sockets, only 127.0.0.1" '"$py" "$kit/names.py" audit --config "$tmp/names.json" --file "$tmp/audit.log" > "$tmp/audit.out"; grep -q "^names.audit.connect PASS" "$tmp/audit.out" && grep -q "^names.audit.bind PASS 6 binds" "$tmp/audit.out"'
check "audit: connects went to all three sockets" 'grep -q "app-x-7100.sock" "$tmp/audit.log" && grep -q "app-b-7100.sock" "$tmp/audit.log"'

# names.py check against this proxy (the same rows run.sh shows)
"$py" "$kit/names.py" check --config "$tmp/names.json" > "$tmp/check.out" 2>&1
check "names.py check: no FAIL" '! grep -q " FAIL " "$tmp/check.out" && [ $(grep -c " PASS " "$tmp/check.out") -ge 17 ]'
grep " FAIL " "$tmp/check.out"

# --keep-domain-cookies: a second proxy and agent on other ports
mkdir -p "$tmp/s2/run"
"$py" "$kit/names.py" config --work "$tmp/s2" --projects app-a --ports "web:28580" --proxy-port 28579 > "$tmp/names2.json"
"$py" "$here/fake-names-agent.py" --unix "$tmp/s2/run/app-a-7100.sock" --vm app-a --ports "web:28580" &
pids="$pids $!"
"$py" "$kit/names.py" proxy --config "$tmp/names2.json" --keep-domain-cookies > "$tmp/proxy2.log" 2>&1 &
pids="$pids $!"
for _ in $(seq 50); do grep -q "listening on" "$tmp/proxy2.log" 2>/dev/null && break; sleep 0.1; done
check "--keep-domain-cookies: Domain=<project>.<domain> stays, Domain=localhost does not" 'r=$(req 28580 "GET /cookie HTTP/1.1\r\nHost: web.app-a.localhost:28580\r\n\r\n"); [ $(echo "$r" | grep -ci "^set-cookie:") = 3 ] && [ $(echo "$r" | grep -ci "^set-cookie:.*domain *=") = 1 ] && echo "$r" | grep -q "^Set-Cookie: b=2;Path=/;domain=app-a.localhost"'
check "--keep-domain-cookies: a Domain= that only ends in the project is dropped" 'r=$(req 28580 "GET /comma HTTP/1.1\r\nHost: web.app-a.localhost:28580\r\n\r\n"); echo "$r" | grep -q "^Set-Cookie: a=1$(printf "\r")$"'
check "a bare CR in a response head: 502" 'req 28580 "GET /bare-cr HTTP/1.1\r\nHost: web.app-a.localhost:28580\r\n\r\n" | grep -q "^HTTP/1.1 502"'
check "--keep-domain-cookies: Domain=localhost dropped from a 101 through CONNECT" 'r=$(req 28579 "CONNECT web.app-a.test:28580 HTTP/1.1\r\nHost: x\r\n\r\nGET /ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\nping"); echo "$r" | grep -q "^Set-Cookie: w=1$(printf "\r")$" && echo "$r" | grep -q "^echo:ping"'
# a port in use: a clear message, exit 3
"$py" "$kit/names.py" proxy --config "$tmp/names.json" > "$tmp/proxy3.log" 2>&1; rc=$?
check "a port in use: exit 3 and a message" '[ $rc = 3 ] && grep -q "cannot listen on 127.0.0.1:28479" "$tmp/proxy3.log"'

[ $fails = 0 ] || { echo "--- proxy.log"; tail -n 30 "$tmp/proxy.log"; }
echo "names-proxy: $fails failed"
[ $fails = 0 ]
