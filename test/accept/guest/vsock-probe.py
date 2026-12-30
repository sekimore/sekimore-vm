#!/usr/bin/env python3
"""Every way a process gets an AF_VSOCK socket, tried from where this runs (zones.vsock.* rows).
Standard library only. Prints one line per way, "<way> open|refused <errno name>|absent <why>",
after "ran <uid> <AF_INET result>" (the probe itself works here):

  socket      socket(2)
  io_uring    IORING_OP_SOCKET: the kernel makes the socket, no socket(2) for seccomp to see
  ia32        x86_64 only: socket through int 0x80 (number 359, a 32-bit program's)
  socketcall  x86_64 only: socketcall(SYS_SOCKET) through int 0x80 (an older 32-bit program's)
  listen      bind and listen on vsock port 5999 with the first socket that opened; "refused no
              socket" when none did
"""

import ctypes
import errno
import mmap
import os
import platform
import socket
import struct

AF_VSOCK = 40
PORT = 5999
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long
libc.mmap.restype = ctypes.c_void_p
libc.mmap.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_long]


def name(e):
    return errno.errorcode.get(e, str(e))


def by_socket():
    try:
        return socket.socket(AF_VSOCK, socket.SOCK_STREAM).detach()
    except OSError as e:
        return -e.errno


def by_io_uring():
    params = bytearray(120)
    buf = (ctypes.c_char * 120).from_buffer(params)
    fd = libc.syscall(425, 2, buf)  # io_uring_setup, the same number on every architecture
    if fd < 0:
        return -ctypes.get_errno()
    sq_entries, cq_entries = struct.unpack_from("=2I", params, 0)
    # struct io_sqring_offsets at 40, io_cqring_offsets at 80: head tail ring_mask ring_entries
    # flags dropped array, and head tail ring_mask ring_entries overflow cqes
    _, sq_tail, sq_mask, _, _, _, sq_array = struct.unpack_from("=7I", params, 40)
    cq_head, cq_tail, cq_mask, _, _, cqes = struct.unpack_from("=6I", params, 80)
    sq = mmap.mmap(fd, sq_array + 4 * sq_entries, offset=0)
    cq = mmap.mmap(fd, cqes + 16 * cq_entries, offset=0x8000000)
    sqes = mmap.mmap(fd, 64 * sq_entries, offset=0x10000000)
    # IORING_OP_SOCKET (45): fd = domain, off = type, len = protocol
    sqes[0:64] = struct.pack("=BBHiQQIIQ", 45, 0, 0, AF_VSOCK, socket.SOCK_STREAM, 0, 0, 0, 1) + bytes(24)
    tail = struct.unpack_from("=I", sq, sq_tail)[0]
    struct.pack_into("=I", sq, sq_array + 4 * (tail & struct.unpack_from("=I", sq, sq_mask)[0]), 0)
    struct.pack_into("=I", sq, sq_tail, tail + 1)
    r = libc.syscall(426, fd, 1, 1, 1, None, 0)  # io_uring_enter, IORING_ENTER_GETEVENTS
    if r < 0:
        return -ctypes.get_errno()
    head = struct.unpack_from("=I", cq, cq_head)[0]
    if struct.unpack_from("=I", cq, cq_tail)[0] == head:
        raise RuntimeError("io_uring_enter returned without a completion")
    return struct.unpack_from("=i", cq, cqes + 16 * (head & struct.unpack_from("=I", cq, cq_mask)[0]) + 8)[0]


def int80(nr, a, b, c):
    # push rbx; mov eax,edi; mov ebx,esi; mov ecx,edx; mov edx,r8d; int 0x80; pop rbx; ret
    # called as f(nr, a, b, unused, c)
    code = bytes.fromhex("5389f889f389d14489c2cd805bc3")
    m = mmap.mmap(-1, 4096, prot=mmap.PROT_READ | mmap.PROT_WRITE | mmap.PROT_EXEC)
    m.write(code)
    at = ctypes.addressof(ctypes.c_char.from_buffer(m))
    f = ctypes.CFUNCTYPE(ctypes.c_int, *[ctypes.c_uint32] * 5)(at)
    return f(nr, a, b, 0, c)


def in_child(f):
    """f() in a child: without 32-bit system calls in the kernel, int 0x80 is a SIGSEGV."""
    r, w = os.pipe()
    pid = os.fork()
    if pid == 0:
        os.write(w, struct.pack("=i", f()))
        os._exit(0)
    os.close(w)
    b = os.read(r, 4)
    os.close(r)
    st = os.waitpid(pid, 0)[1]
    if os.WIFSIGNALED(st):
        return "absent signal %d" % os.WTERMSIG(st)
    return struct.unpack("=i", b)[0]


def by_socketcall():
    # the arguments must be below 4 GiB: MAP_PRIVATE | MAP_ANONYMOUS | MAP_32BIT
    p = libc.mmap(None, 4096, 3, 0x62, -1, 0)
    ctypes.memmove(p, struct.pack("=3I", AF_VSOCK, socket.SOCK_STREAM, 0), 12)
    return int80(102, 1, p, 0)


def main():
    try:
        socket.socket(socket.AF_INET, socket.SOCK_STREAM).close()
        inet = "ok"
    except OSError as e:
        inet = name(e.errno)
    print("ran uid %d, socket(AF_INET) %s" % (os.getuid(), inet), flush=True)
    ways = [("socket", by_socket), ("io_uring", by_io_uring)]
    if platform.machine() == "x86_64":
        ways += [("ia32", lambda: in_child(lambda: int80(359, AF_VSOCK, socket.SOCK_STREAM, 0))),
                 ("socketcall", lambda: in_child(by_socketcall))]
    first = -1
    for n, f in ways:
        try:
            r = f()
        except Exception as e:  # noqa: BLE001 - the probe's own failure is not a refusal
            r = "absent %s: %s" % (type(e).__name__, e)
        if isinstance(r, str):
            print("%s %s" % (n, r), flush=True)
        elif r >= 0:
            print("%s open" % n, flush=True)
            if first < 0 and n in ("socket", "io_uring"):
                first = r
        else:
            print("%s refused %s" % (n, name(-r)), flush=True)
    if first < 0:
        print("listen refused no socket")
        return
    s = socket.socket(fileno=first)
    try:
        s.bind((0xFFFFFFFF, PORT))
        s.listen(1)
        print("listen open")
    except OSError as e:
        print("listen refused %s" % name(e.errno))


main()
