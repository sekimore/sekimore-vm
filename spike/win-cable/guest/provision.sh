#!/bin/bash
# First boot of a gw VM or zone VM (OpenVMM's consomme NIC is attached for this boot only):
# install the cable's guest side from the seed, and iperf3 and ping from Debian, then tell the host.
# The host polls /var/lib/sekivm/provisioned over the control channel and powers the VM off.
# The measured boot has no NIC: the forwarder's TAP device (cable0) is the only link.
set -u
mkdir -p /var/lib/sekivm /var/log
exec > >(tee -a /var/log/sekivm-provision.log > /dev/console) 2>&1
log() { echo "sekivm: $*"; }
fail() { log "FAIL $*"; echo "FAIL $*" > /var/lib/sekivm/provisioned; exit 1; }

# shellcheck source=/dev/null
. /etc/sekivm/cable.env
WIRES=${WIRES:-}
log "provisioning $VM (${WIRES:-${ADDR:-} ${MAC:-}}, mtu $MTU), kernel $(uname -r)"

dev=$(blkid -L CIDATA 2>/dev/null || blkid -L cidata 2>/dev/null) || fail "no seed disk (label CIDATA)"
mkdir -p /mnt/seed
mount -o ro "$dev" /mnt/seed || fail "mount $dev"
install -m 0755 /mnt/seed/sekivm-cable /usr/local/bin/sekivm-cable || fail "install sekivm-cable"
# onevm: spike/vz-wiring's guest scripts (gw-setup.sh, onevm/, sync/) for /opt/spike
if [ -f /mnt/seed/spike.tar ]; then
  mkdir -p /opt/spike
  tar -xf /mnt/seed/spike.tar -C /opt/spike --no-same-owner || fail "unpack spike.tar"
fi
umount /mnt/seed

printf 'tun\nvmw_vsock_virtio_transport\n' > /etc/modules-load.d/sekivm.conf
modprobe tun || fail "modprobe tun"
modprobe vmw_vsock_virtio_transport || fail "modprobe vmw_vsock_virtio_transport"

cat > /etc/systemd/system/sekivm-serve.service <<'EOF'
[Unit]
Description=sekimore-vm spike: control channel (vsock 1025)
After=local-fs.target

[Service]
ExecStart=/usr/local/bin/sekivm-cable serve -listen vsock:1025
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF

units=sekivm-serve.service
if [ -z "$WIRES" ]; then
  cat > /etc/systemd/system/sekivm-fwd.service <<'EOF'
[Unit]
Description=sekimore-vm spike: the cable's forwarder (cable0 <-> vsock 1024 on the host)
After=local-fs.target

[Service]
EnvironmentFile=/etc/sekivm/cable.env
RuntimeDirectory=sekivm
ExecStart=/usr/local/bin/sekivm-cable fwd -connect vsock:2:1024 -dev cable0 -mac ${MAC} -addr ${ADDR} -mtu ${MTU} -state /run/sekivm/fwd.state
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF
  units="$units sekivm-fwd.service"
else
  # onevm: one forwarder per cable (TAP wire-<name>, vsock <port>); a TAP that zone-setup.sh or
  # gw-setup.sh moved into a container stays there while its forwarder lives
  cat > /etc/systemd/system/sekivm-fwd@.service <<'EOF'
[Unit]
Description=sekimore-vm spike: the forwarder of wire %i (TAP wire-%i <-> vsock on the host)
After=local-fs.target

[Service]
EnvironmentFile=/etc/sekivm/wire-%i.env
RuntimeDirectory=sekivm
RuntimeDirectoryPreserve=yes
ExecStart=/usr/local/bin/sekivm-cable fwd -connect vsock:2:${PORT} -dev wire-%i -mac ${MAC} -addr=${ADDR} -mtu ${MTU} -state /run/sekivm/fwd-%i.state
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
EOF
  for w in $WIRES; do
    IFS=: read -r name port m1 m2 m3 m4 m5 m6 addr <<EOW
$w
EOW
    printf 'PORT=%s\nMAC=%s:%s:%s:%s:%s:%s\nADDR=%s\nMTU=%s\n' "$port" "$m1" "$m2" "$m3" "$m4" "$m5" "$m6" "$addr" "$MTU" > "/etc/sekivm/wire-$name.env"
    units="$units sekivm-fwd@$name.service"
  done
  # a heartbeat on COM1 every second: the snapshot probe reads it to see where a restored VM is
  install -d /usr/local/lib/sekivm
  cat > /usr/local/lib/sekivm/heartbeat.sh <<'EOF'
#!/bin/sh
# COM1: ttyS0 on x86_64, the PL011 (ttyAMA0) on arm64
tty=/dev/ttyS0
[ "$(uname -m)" = aarch64 ] && tty=/dev/ttyAMA0
while :; do echo "SEKIVM-HB $(cut -d' ' -f1 /proc/uptime) $(date +%s)" > $tty; sleep 1; done
EOF
  chmod 0755 /usr/local/lib/sekivm/heartbeat.sh
  cat > /etc/systemd/system/sekivm-heartbeat.service <<'EOF'
[Unit]
Description=sekimore-vm spike: heartbeat on COM1

[Service]
ExecStart=/usr/local/lib/sekivm/heartbeat.sh
Restart=always

[Install]
WantedBy=multi-user.target
EOF
  units="$units sekivm-heartbeat.service"
  # the folder sync's agent: the host starts it (systemd-run, as /srv/work's owner) once Incus is set up
fi

systemctl daemon-reload
# shellcheck disable=SC2086 # a list of units
systemctl enable $units || fail "systemctl enable"
systemctl start sekivm-serve.service

# Now and then a connection to Debian's mirrors stalls: apt then waits for its timeout, 30 s, and goes on
printf 'Acquire::%s::Timeout "10";\n' http https > /etc/apt/apt.conf.d/90sekivm-timeout
up=$(cut -d. -f1 /proc/uptime); t0=$(date +%s)
# Not for a merge: what apt waits for, and the TCP connections while it does
cat > /root/watch.py <<'EOF'
import re, subprocess, sys, threading, time
seen, end = [], False
def ss():
    while not end:
        o = subprocess.run("ss -tnO state all '( dport = :80 or dport = :443 )'", shell=True, capture_output=True, text=True).stdout
        rows = [r.split() for r in o.splitlines()[1:]]
        seen.append((time.time(), sorted({"%s>%s" % (r[0], r[4]) for r in rows if len(r) > 4})))
        time.sleep(0.3)
threading.Thread(target=ss, daemon=True).start()
p = subprocess.Popen(sys.argv[1], shell=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
last, before, gaps = time.time(), "start", []
for b in p.stdout:
    now, l = time.time(), re.sub(r"\s+", " ", b.decode(errors="replace")).strip()
    print(l, flush=True)
    if now - last > 1.5:
        mid = [s for t, s in seen if last + 1 < t < now]
        gaps.append("%s +%.1fs between [%s] and [%s] with %s" % (time.strftime("%H:%M:%S", time.gmtime(last)), now - last, before[:120], l[:120], " ".join(mid[0]) if mid and mid[0] else "no connection"))
    if l:
        before = l
    last = now
end = True
open("/root/gaps", "a").write(" // ".join(gaps) + " ")
sys.exit(p.wait())
EOF
cat > /usr/local/lib/sekivm-names.py <<'EOF'
"""Not for a merge. How long names take, here and in a VM, and which connections wait.

  measure-names.py watch PID OUT    on this Mac, while the gvproxy PID lives: names and its connections
  measure-names.py guest OUT        in the VM: listens to its DNS, and asks nothing itself: a question
                                    more often than apt's would keep the answer in the Mac's cache
  measure-names.py sum FILE         one line for each kind of lookup, with the slow and failed ones
  measure-names.py public           stdin to stdout without what is not public
"""
import ipaddress, os, re, socket, struct, subprocess, sys, threading, time

NAME, SLOW = "deb.debian.org", 1.0
QUESTIONS = [("A", 1, NAME), ("AAAA", 28, NAME), ("SRV", 33, "_http._tcp." + NAME)]
KNOWN = (".debian.org", ".fastlydns.net", ".fastly.net", ".github.com", ".githubusercontent.com")
lock = threading.Lock()


def utc(t):
    return time.strftime("%H:%M:%S", time.gmtime(t)) + ".%d" % (t % 1 * 10)


def ask(server, qtype, name):
    q = os.urandom(2) + struct.pack("!HHHHH", 0x100, 1, 0, 0, 0)
    q += b"".join(bytes([len(p)]) + p.encode() for p in name.split(".")) + b"\0" + struct.pack("!HH", qtype, 1)
    s = socket.socket(socket.AF_INET6 if ":" in server else socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(6)
    try:
        s.sendto(q, (server, 53))
        r = s.recv(4096)
        return "rcode%d-answers%d" % (r[3] & 15, struct.unpack("!H", r[6:8])[0])
    finally:
        s.close()


def fresh():
    """A name nobody has asked for, so that no cache answers: it does not exist."""
    return "x%s.debian.org" % os.urandom(5).hex()


def system():
    try:
        socket.getaddrinfo(fresh(), 80, socket.AF_UNSPEC, socket.SOCK_STREAM)
    except socket.gaierror as e:
        if e.args[0] != socket.EAI_NONAME:
            raise
    return "noname"


def listen(out):
    """Each question seen in the VM with the time to its answer: stub (a program to systemd-resolved)
    and wire (that to gvproxy)."""
    s = socket.socket(socket.AF_PACKET, socket.SOCK_DGRAM, socket.htons(3))
    s.settimeout(1)
    open_, types = {}, {1: "A", 28: "AAAA", 33: "SRV", 5: "CNAME", 65: "HTTPS", 12: "PTR", 6: "SOA"}

    def say(key, t0, took, result):
        with lock:
            print("name %.2f %.2f %s-%s %s@%s*%d" % (t0, took, key[0], types.get(key[4], key[4]), result, key[3], open_[key][1]), file=out, flush=True)

    while True:
        now = time.time()
        for k in [k for k, v in open_.items() if now - v[0] > 25]:
            say(k, open_[k][0], 25, "error-noanswer")
            del open_[k]
        try:
            b, who = s.recvfrom(65535)
        except socket.timeout:
            continue
        now = time.time()
        try:
            h = (b[0] & 15) * 4
            if b[0] >> 4 != 4 or b[9] != 17:
                continue
            sp, dp = struct.unpack("!HH", b[h:h + 4])
            d = b[h + 8:]
            if 53 not in (sp, dp):
                continue
            i, name = 12, []
            while d[i]:
                name.append(d[i + 1:i + 1 + d[i]].decode("ascii", "replace"))
                i += 1 + d[i]
            qtype = struct.unpack("!H", d[i + 1:i + 3])[0]
            place = "stub" if who[0] == "lo" else "wire"
            key = (place, dp if sp == 53 else sp, d[:2], ".".join(name) or "root", qtype)
            opt = "edns" if struct.unpack("!H", d[10:12])[0] else "plain"
            if d[2] & 128:
                if key in open_:
                    say(key, open_[key][0], now - open_[key][0], "rcode%d-answers%d-asked-%s-got-%s" % (d[3] & 15, struct.unpack("!H", d[6:8])[0], open_[key][2], opt))
                    del open_[key]
            elif key not in open_:
                open_[key] = [now, 1, opt]
            elif now - open_[key][0] > 0.2:
                open_[key][1] += 1
        except (IndexError, struct.error):
            pass


def timed(out, kind, f, *a):
    t = time.time()
    try:
        r = f(*a)
    except socket.gaierror as e:
        r = "error-gai%s" % e.args[0]
    except OSError as e:
        r = "error-%s" % type(e).__name__
    with lock:
        print("name %.2f %.2f %s %s" % (t, time.time() - t, kind, r), file=out, flush=True)


def watch(out, raw, server, alive, each):
    jobs = [("system", system)]
    if server:
        jobs += [("%s-%s" % (raw, t), lambda n: ask(server, n, fresh()), n) for t, n, _ in QUESTIONS[:2]]
    end = time.time() + 1200
    while alive() and time.time() < end:
        for j in jobs:
            # none of them holds up the next
            threading.Thread(target=timed, args=(out, *j), daemon=True).start()
        each(out)
        time.sleep(0.5)


def opening(pid):
    def f(out):
        try:
            o = subprocess.run(["lsof", "-nP", "-a", "-p", pid, "-iTCP", "-sTCP:SYN_SENT", "-Fn"], capture_output=True, text=True, timeout=5).stdout
        except (OSError, subprocess.TimeoutExpired):
            return
        for l in o.splitlines():
            if l.startswith("n") and "->" in l:
                with lock:
                    print("open %.2f %s" % (time.time(), l.split("->")[1]), file=out, flush=True)
    return f


def shapes(pid):
    """What lsof prints of the sockets of gvproxy, without a digit or an address (PR #179's row reads it)."""
    n = [0]

    def f(out):
        n[0] += 1
        if n[0] % 8:
            return
        try:
            p = subprocess.run(["lsof", "-nP", "-p", pid, "-FfnT"], capture_output=True, text=True, timeout=10)
        except (OSError, subprocess.TimeoutExpired):
            return
        for one in re.split(r"^f", p.stdout, flags=re.M):
            if "TST" not in one and "->" not in one:
                continue
            one = re.sub(r"\[[^\]]*\]", "[v6]", one.strip())
            one = re.sub(r"\d+", "0", one).replace("\n", "|").replace(" ", "_")
            with lock:
                print("shape %.2f exit%d:f%s" % (time.time(), p.returncode, one), file=out, flush=True)
    return f


def guest_open(out):
    o = subprocess.run(["ss", "-tnO", "state", "syn-sent"], capture_output=True, text=True).stdout
    for l in o.splitlines()[1:]:
        with lock:
            print("open %.2f %s" % (time.time(), l.split()[3]), file=out, flush=True)


def runs(pid):
    def f():
        try:
            os.kill(int(pid), 0)
            return True
        except OSError:
            return False
    return f


def total(path):
    kinds, opens, last, shape = {}, {}, 0, {}
    for l in open(path):
        w = l.split()
        if w[0] == "name" and len(w) == 5:
            kinds.setdefault(w[3], []).append((float(w[1]), float(w[2]), w[4]))
            last = max(last, float(w[1]))
        elif w[0] == "shape" and len(w) == 3:
            shape[w[2]] = shape.get(w[2], 0) + 1
        elif w[0] == "open" and len(w) == 3:
            opens.setdefault(w[2], []).append(float(w[1]))
    for k, v in sorted(kinds.items()):
        v.sort()
        took = sorted(d for _, d, _ in v)
        bad, eps = [x for x in v if x[1] > SLOW or x[2].startswith("error")], []
        for t, d, r in bad:
            if eps and t - eps[-1][1] < 2:
                e = eps[-1]
                e[1], e[2], e[3] = t, e[2] + 1, max(e[3], d)
                e[4].add(r)
            else:
                eps.append([t, t, 1, d, {r}])
        text = "; ".join("%s to %s: %d, up to %.1fs, %s" % (utc(a), utc(b), n, d, "/".join(sorted(r))) for a, b, n, d, r in eps[:8])
        print("%s: %d from %s to %s, median %.3fs, most %.1fs, usual %s; over %.0f s or failed: %s" % (
            k, len(v), utc(v[0][0]), utc(v[-1][0]), took[len(took) // 2], took[-1],
            max({r.split("@")[0] for *_, r in v}, key=[r.split("@")[0] for *_, r in v].count), SLOW, text or "none"))
    if shape:
        print("lsof: %s" % "; ".join("%d times %s" % (n, k) for k, n in sorted(shape.items(), key=lambda x: -x[1])[:12]))
    waits = ["%s from %s for %.1fs" % (a, utc(t[0]), t[-1] - t[0]) for a, t in sorted(opens.items(), key=lambda x: x[1][0] - x[1][-1]) if t[-1] - t[0] > SLOW]
    print("connecting: %s" % ("; ".join(waits[:8]) or "none waited over 1 s"))


def public(text):
    def address(m):
        a = m.group(0)
        try:
            return a if ipaddress.ip_address(a).is_global else "<private>"
        except ValueError:
            return a
    text = re.sub(r"(?<![\w.])\d{1,3}(?:\.\d{1,3}){3}(?![\w.]*\d\.)", address, text)
    text = re.sub(r"(?<![\w:.])(?:[0-9A-Fa-f]{0,4}:){2,7}[0-9A-Fa-f]{0,4}(?:%\w+)?(?![\w:])",
                  lambda m: address(m) if "::" in m.group(0) or m.group(0).count(":") == 7 or "%" in m.group(0) else m.group(0), text)
    # and names: one of the network here can come with the resolver's settings
    return re.sub(r"\b(?:[A-Za-z0-9_-]+\.)+[A-Za-z][A-Za-z-]+\b\.?",
                  lambda m: m.group(0) if m.group(0).rstrip(".").endswith(KNOWN) or m.group(0).endswith((".go", ".sh", ".py")) else "<name>", text)


if __name__ == "__main__":
    what, a = sys.argv[1], sys.argv[2:]
    if what == "watch":
        ns = [l.split()[1] for l in open("/etc/resolv.conf") if l.startswith("nameserver")] if os.path.exists("/etc/resolv.conf") else []
        both = opening(a[0]), shapes(a[0])
        watch(open(a[1], "w"), "nameserver", ns[0] if ns else None, runs(a[0]), lambda out: [f(out) for f in both])
    elif what == "guest":
        f = open(a[0], "w")

        def opens():
            while True:
                guest_open(f)
                time.sleep(0.3)
        threading.Thread(target=opens, daemon=True).start()
        listen(f)
    elif what == "sum":
        total(a[0])
    elif what == "public":
        sys.stdout.write(public(sys.stdin.read()))
EOF
systemd-run --quiet --collect --unit=sekivm-names python3 /usr/local/lib/sekivm-names.py guest /root/names.txt
d="-o Debug::Acquire::http=1 -o Debug::pkgAcquire::Worker=0"
ok=
for i in 1 2 3 4 5; do
  if python3 /root/watch.py "apt-get -q $d update" && python3 /root/watch.py "DEBIAN_FRONTEND=noninteractive apt-get -q $d install -y --no-install-recommends iperf3 iputils-ping ${WIRES:+socat python3 jq}"; then
    ok=1; break
  fi
  log "apt attempt $i failed"; sleep 5
done
[ -n "$ok" ] || fail "apt-get install iperf3 iputils-ping${WIRES:+ socat python3 jq}"
apt_s=$(($(date +%s) - t0))

# The measured boot has no NIC: do not wait for one, and cloud-init has done its work.
systemctl mask systemd-networkd-wait-online.service 2>/dev/null
touch /etc/cloud/cloud-init.disabled
sync
echo "ok $(iperf3 --version | head -n 1); apt ${apt_s}s, from ${up}s after the boot; waits: $(cat /root/gaps)" > /var/lib/sekivm/provisioned
log "provisioned"
