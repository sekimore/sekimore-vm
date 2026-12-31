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
