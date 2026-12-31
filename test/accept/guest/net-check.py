#!/usr/bin/env python3
"""Runs in a VM during its provisioning boot: can it fetch from the mirror that apt is told to use?
One line: "ok ..." or "FAIL <what>: ...", what being address, name, connection, certificate or
answer. About a minute at most: no new try starts after ENOUGH seconds. Standard library only (cloud-init brings python3)."""
import re
import socket
import ssl
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

TRIES, TIMEOUT, ENOUGH = 3, 8, 25


def mirror():
    try:
        with open("/etc/apt/mirrors/debian.list") as f:
            found = re.search(r"^\s*(https?://\S+)", f.read(), re.M)
    except OSError:
        found = None
    return (found.group(1) if found else "https://deb.debian.org/debian").rstrip("/")


def look(url, host):
    t = time.monotonic()
    try:
        socket.getaddrinfo(host, None)
    except OSError as e:
        return "FAIL name: %s is not found: %s" % (host, e)
    try:
        with urllib.request.urlopen(url, timeout=TIMEOUT) as r:
            r.read(1000)
    except urllib.error.HTTPError as e:
        return "FAIL answer: %s: HTTP %d" % (url, e.code)
    except OSError as e:
        why = getattr(e, "reason", e)
        what = "certificate" if isinstance(why, ssl.SSLCertVerificationError) else "connection"
        return "FAIL %s: %s: %s" % (what, url, why)
    return "ok %s in %.1fs" % (url, time.monotonic() - t)


def main():
    routes = subprocess.run(["ip", "-4", "route", "show", "default"], stdout=subprocess.PIPE).stdout
    if not routes.strip():
        return "FAIL address: the VM got no address and no default route from DHCP"
    url = mirror() + "/dists/trixie/InRelease"
    said, t = "", time.monotonic()
    for i in range(TRIES):
        if i:
            time.sleep(2)
        said = look(url, urllib.parse.urlsplit(url).hostname)
        if said.startswith("ok") or time.monotonic() - t > ENOUGH:
            break
    return said


if __name__ == "__main__":
    print(main())
