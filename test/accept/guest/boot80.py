import subprocess, sys, re
def sh(c): return subprocess.run(c, shell=True, capture_output=True, text=True).stdout
def lines(b):
    out = []
    for l in sh(f"journalctl -b {b} -o short-monotonic --no-pager").splitlines():
        m = re.match(r"\[\s*([\d.]+)\] \S+ (.*)", l)
        if m and not re.search(r"dhcp|resolved|DNS|address|held back|Sent message|Got message|SIGCHLD|Child ", m[2], re.I): out.append((float(m[1]), m[2][:150]))
    return out
if sys.argv[1] == "shutdowns":
    for b in range(-1, -1 - int(sys.argv[2]), -1):
        L = lines(b)
        s = next((i for i, (t, x) in enumerate(L) if "powering off" in x.lower() or "power off now" in x.lower() or re.search(r"Stopped target (graphical|multi-user)", x)), None)
        if s is None: print(b, "no shutdown found", len(L)); continue
        L = L[max(0, s - 1):]
        print(f"== {b}: {L[-1][0]-L[0][0]:.2f}s from '{L[0][1]}' to '{L[-1][1]}'")
        starts = {}
        for t, x in L:
            m = re.match(r"systemd\[1\]: (Stopping|Unmounting) (\S+)", x)
            if m: starts[m[2]] = t
            m = re.match(r"systemd\[1\]: (Stopped|Unmounted) (\S+)", x)
            if m and m[2] in starts and t - starts[m[2]] > 0.08: print(f"   {m[2]} took {t-starts[m[2]]:.2f}s")
        for (t, x), (u, y) in zip(L, L[1:]):
            if u - t > 0.08: print(f"   gap {u-t:.2f}s at +{t-L[0][0]:.2f}: '{x}' -> '{y}'")
else:
    rows = []
    for blk in sh("systemctl show '*' --all -p Id,InactiveExitTimestampMonotonic,ActiveEnterTimestampMonotonic").split("\n\n"):
        d = dict(l.split("=", 1) for l in blk.splitlines() if "=" in l)
        a, b = int(d.get("InactiveExitTimestampMonotonic", 0)), int(d.get("ActiveEnterTimestampMonotonic", 0))
        if a or b: rows.append(((b or a) / 1e6, (a or b) / 1e6, d.get("Id", "")))
    for b, a, i in sorted(rows):
        if b < 4 and not i.endswith((".device", ".slice")): print(f"{a:.3f} -> {b:.3f} {i}")
