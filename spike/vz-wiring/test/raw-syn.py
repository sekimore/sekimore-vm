#!/usr/bin/env python3
"""test/gvproxy-in-docker.sh: one TCP SYN as a raw Ethernet frame, whatever the guest's routing
would allow (a hostile guest root can send any frame), and whether a SYN-ACK comes back.
  raw-syn.py IFNAME SRC_IP DST_IP DST_PORT GATEWAY_MAC   prints "synack" or "none"
"""
import os
import socket
import struct
import sys
import time

ifname, src, dst, dport, gwmac = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4]), sys.argv[5]
sport = 40000 + os.getpid() % 20000


def csum(b):
    if len(b) % 2:
        b += b"\0"
    s = sum(struct.unpack("!%dH" % (len(b) // 2), b))
    s = (s >> 16) + (s & 0xFFFF)
    s += s >> 16
    return ~s & 0xFFFF


s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(0x0800))
s.bind((ifname, 0))
mymac = s.getsockname()[4]
sa, da = socket.inet_aton(src), socket.inet_aton(dst)
tcp = struct.pack("!HHIIBBHHH", sport, dport, 1, 0, 5 << 4, 0x02, 64240, 0, 0)
tcp = tcp[:16] + struct.pack("!H", csum(sa + da + struct.pack("!BBH", 0, 6, len(tcp)) + tcp)) + tcp[18:]
ip = struct.pack("!BBHHHBBH4s4s", 0x45, 0, 20 + len(tcp), 1, 0, 64, 6, 0, sa, da)
ip = ip[:10] + struct.pack("!H", csum(ip)) + ip[12:]
eth = bytes.fromhex(gwmac.replace(":", "")) + mymac + b"\x08\x00"
s.send(eth + ip + tcp)
s.settimeout(0.5)
end = time.time() + 5
while time.time() < end:
    try:
        f = s.recv(2048)
    except socket.timeout:
        continue
    iph = f[14:34]
    if len(iph) < 20 or iph[9] != 6 or iph[12:16] != da:
        continue
    th = f[14 + (iph[0] & 0xF) * 4:]
    p_src, p_dst, _, _, _, flags = struct.unpack("!HHIIBB", th[:14])
    if p_src == dport and p_dst == sport and flags & 0x12 == 0x12:
        print("synack")
        sys.exit(0)
print("none")
