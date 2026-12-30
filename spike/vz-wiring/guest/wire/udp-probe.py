#!/usr/bin/env python3
"""CABLE_MTUS (Issue #67): large UDP from sandbox, whose wire MTU may be larger than the gateway's
WAN. Standard library only. Each command prints one line.

  udp-probe.py dns SERVER NAME TYPE   one EDNS0 query over UDP (buffer 65000), no retry over TCP:
      "bytes=N tc=0|1 rcode=R answers=K" or "error ..."
  udp-probe.py send HOST PORT SIZE df|nodf   two datagrams of SIZE bytes to HOST:PORT, 1 s apart,
      DF set (df) or not (nodf): "first=ok|<errno> second=ok|<errno> path_mtu=M"; with df the
      second send fails with EMSGSIZE once an ICMP "fragmentation needed" came back
"""

import errno
import random
import socket
import struct
import sys
import time

# Linux <netinet/in.h>
IP_MTU_DISCOVER, IP_MTU = 10, 14
IP_PMTUDISC_DONT, IP_PMTUDISC_DO = 0, 2
TYPES = {"A": 1, "NS": 2, "TXT": 16, "AAAA": 28, "DNSKEY": 48, "ANY": 255}


def dns(server, name, qtype):
    qid = random.randrange(65536)
    q = struct.pack("!HHHHHH", qid, 0x0100, 1, 0, 0, 1)  # RD, one question, one additional (OPT)
    q += b"".join(bytes([len(p)]) + p.encode() for p in name.strip(".").split(".")) + b"\0"
    q += struct.pack("!HH", TYPES[qtype.upper()], 1)
    q += b"\0" + struct.pack("!HHIH", 41, 65000, 0, 0)  # OPT: buffer 65000
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.settimeout(5)
    try:
        s.sendto(q, (server, 53))
        r, _ = s.recvfrom(65535)
    except OSError as e:
        return "error %s" % e
    finally:
        s.close()
    if len(r) < 12 or struct.unpack("!H", r[:2])[0] != qid:
        return "error bad reply (%d bytes)" % len(r)
    flags, _, an = struct.unpack("!HHH", r[2:8])
    return "bytes=%d tc=%d rcode=%d answers=%d" % (len(r), (flags >> 9) & 1, flags & 0xF, an)


def send(host, port, size, df):
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.IPPROTO_IP, IP_MTU_DISCOVER, IP_PMTUDISC_DO if df else IP_PMTUDISC_DONT)
    s.connect((host, port))
    out = []
    for i in range(2):
        try:
            s.send(b"\0" * size)
            out.append("ok")
        except OSError as e:
            out.append(errno.errorcode.get(e.errno, str(e.errno)))
        if i == 0:
            time.sleep(1)
    try:
        mtu = s.getsockopt(socket.IPPROTO_IP, IP_MTU)
    except OSError:
        mtu = "?"
    s.close()
    return "first=%s second=%s path_mtu=%s" % (out[0], out[1], mtu)


def main(a):
    if len(a) == 4 and a[0] == "dns":
        print(dns(a[1], a[2], a[3]))
    elif len(a) == 5 and a[0] == "send" and a[4] in ("df", "nodf"):
        print(send(socket.gethostbyname(a[1]), int(a[2]), int(a[3]), a[4] == "df"))
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
