#!/usr/bin/env python3
"""Runs a command in a guest over its control channel, through vfkit's socket for the control
port (macOS). The stream is the guest port's from the first byte: no handshake (OpenVMM's
CONNECT line is Windows only). The protocol is crates/proto/src/ctl.rs:

  request:  u32 timeout (s) | u32 len | command (sh -c)
  response: 'o' | u32 len | bytes ... then 'x' | u32 4 | i32 exit code   (big-endian)

  ctl.py <socket> <timeout-seconds> <command>

Prints the command's output (stdout and stderr, merged) and exits with its exit code; 255 when
the channel fails (the reason on stderr). Standard library only.
"""
import socket
import struct
import sys
import time

RECORD_MAX = 16 << 20


def main(argv):
    if len(argv) != 4:
        sys.stderr.write("usage: ctl.py <socket> <timeout-seconds> <command>\n")
        return 2
    path, timeout, cmd = argv[1], int(argv[2]), argv[3].encode()
    end = time.monotonic() + timeout + 5
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)

    def recv_exact(n):
        b = b""
        while len(b) < n:
            left = end - time.monotonic()
            if left <= 0:
                raise TimeoutError("deadline passed")
            s.settimeout(left)
            c = s.recv(n - len(b))
            if not c:
                raise EOFError("closed after %d of %d bytes" % (len(b), n))
            b += c
        return b

    try:
        s.settimeout(5)
        s.connect(path)
        s.sendall(struct.pack(">II", max(1, timeout), len(cmd)) + cmd)
        out = sys.stdout.buffer
        while True:
            t, n = struct.unpack(">cI", recv_exact(5))
            if t == b"o":
                if n > RECORD_MAX:
                    raise ValueError("record of %d bytes" % n)
                out.write(recv_exact(n))
            elif t == b"x":
                if n != 4:
                    raise ValueError("exit record of %d bytes" % n)
                out.flush()
                code = struct.unpack(">i", recv_exact(4))[0]
                return code & 0xFF if code >= 0 else 255
            else:
                raise ValueError("record type %r" % t)
    except Exception as e:  # noqa: BLE001 - every failure is the channel's
        sys.stdout.flush()
        sys.stderr.write("ctl.py: %s: %s\n" % (path, e))
        return 255
    finally:
        s.close()


if __name__ == "__main__":
    sys.exit(main(sys.argv))
