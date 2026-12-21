#!/usr/bin/env python3
"""Stands in for vfkit's virtio-net,unixSocketPath= on Linux (test/gvproxy-in-docker.sh): a TAP
device with the given MAC instead of the guest NIC. Like vfkit 0.6.4 (pkg/vf/virtionet.go) it
binds its own unixgram socket next to gvproxy's, connects, sends "VFKT", then carries one
Ethernet frame per datagram both ways.
  vfkit-tap.py GVPROXY_SOCK IFNAME MAC [NETNS]   (moves the TAP into NETNS once it exists)
"""
import fcntl
import os
import select
import socket
import struct
import subprocess
import sys

sock_path, ifname, mac = sys.argv[1:4]
netns = sys.argv[4] if len(sys.argv) > 4 else ""
TUNSETIFF, IFF_TAP, IFF_NO_PI = 0x400454CA, 0x0002, 0x1000
tap = os.open("/dev/net/tun", os.O_RDWR)
fcntl.ioctl(tap, TUNSETIFF, struct.pack("16sH", ifname.encode(), IFF_TAP | IFF_NO_PI))
subprocess.check_call(["ip", "link", "set", ifname, "address", mac])
if netns:
    subprocess.check_call(["ip", "link", "set", ifname, "netns", netns])

local = os.path.join(os.path.dirname(sock_path), "vfkit-%x.sock" % os.getpid())
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(local)
s.connect(sock_path)
s.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1 << 20)
s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4 << 20)
s.send(b"VFKT")
print("vfkit-tap: %s (%s) <-> %s" % (ifname, mac, sock_path), flush=True)
try:
    while True:
        r, _, _ = select.select([tap, s], [], [])
        if tap in r:
            s.send(os.read(tap, 65536))
        if s in r:
            os.write(tap, s.recv(65536))
finally:
    os.unlink(local)
