"""Not for a merge: where the time goes. Lines "<what> <text>"; no address of the host in them."""
import os, re, subprocess, time, concurrent.futures as cf
def sh(c, t=400):
    s = time.monotonic()
    try: p = subprocess.run(c, shell=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=t); rc, o = p.returncode, p.stdout.decode(errors="replace")
    except subprocess.TimeoutExpired: rc, o = "timeout", ""
    return time.monotonic() - s, rc, o
res = []
for t, n in [("A", "deb.debian.org"), ("AAAA", "deb.debian.org"), ("SRV", "_http._tcp.deb.debian.org"), ("SRV", "_https._tcp.deb.debian.org"), ("SRV", "_http._tcp.security.debian.org")]:
    for i in range(2):
        d, rc, o = sh("resolvectl query --cache=no -t %s %s" % (t, n), 60)
        res.append("%s %s: %.1fs rc %s" % (t, n, d, rc))
print("dns", "; ".join(res))
one = "curl -sS -o /dev/null -m 60 -w '%{http_code} %{time_namelookup} %{time_connect} %{time_total}' http://deb.debian.org/debian/dists/trixie/InRelease"
def shot(_): return sh(one, 70)
for name, n in ("one-by-one", 1), ("ten-at-once", 10):
    with cf.ThreadPoolExecutor(n) as x: r = list(x.map(shot, range(30)))
    w = max(r)
    print(name, "30 requests, median %.2fs, slowest %.2fs (code name connect total: %s)" % (sorted(r)[15][0], w[0], w[2][:120].replace("\n", " ")))
os.makedirs("/tmp/m/l/partial", exist_ok=True); os.makedirs("/tmp/m/c/archives/partial", exist_ok=True)
open("/tmp/m/s.list", "w").write("".join("deb http://%s main\n" % x for x in ("deb.debian.org/debian trixie", "deb.debian.org/debian trixie-updates", "security.debian.org/debian-security trixie-security")))
o = "-o Dir::Etc::sourcelist=/tmp/m/s.list -o Dir::Etc::sourceparts=- -o Dir::State::lists=/tmp/m/l -o Dir::Cache=/tmp/m/c -o Acquire::http::Timeout=30 -o Debug::Acquire::http=1 -o Debug::Acquire::SrvRecs=1 -o APT::Sandbox::User=root"
def timed(what, cmd):
    s = time.monotonic(); last, before, gaps = s, "start", []
    p = subprocess.Popen(cmd, shell=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    for b in p.stdout:
        now = time.monotonic(); l = re.sub(r"\s+", " ", b.decode(errors="replace")).strip()
        if now - last > 2: gaps.append("%.1fs between [%s] and [%s]" % (now - last, before[:110], l[:110]))
        if l: before = l
        last = now
    print(what, "%.1fs rc %s; gaps: %s" % (time.monotonic() - s, p.wait(), " // ".join(gaps[:8]) or "none over 2s"))
timed("apt-update-http", "apt-get %s update" % o)
timed("apt-download-http", "apt-get %s install -y --download-only --no-install-recommends --reinstall docker.io git python3 openssh-server systemd perl gcc libc6-dev" % o)
sh("rm -rf /tmp/m")
