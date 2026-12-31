#!/usr/bin/env python3
"""Guest side of the console spike (Issue #160).

  console-guest.py prep   hands the kernel, the initrd and the root's PARTUUID to the host on /dev/vdb
  console-guest.py run    a heartbeat on /dev/vdb twice a second, and a console written without end:
                          spike.flood=user (write(2) to /dev/hvc0) or kmsg (the kernel's own printk)
"""
import gzip, json, mmap, os, subprocess, sys, time

DEV = "/dev/vdb"
HEAD, DATA = 512 << 10, 1 << 20


def prep():
    rel = os.uname().release
    k = open("/boot/vmlinuz-" + rel, "rb").read()
    if k[:2] == b"\x1f\x8b":
        k = gzip.decompress(k)
    i = open("/boot/initrd.img-" + rel, "rb").read()
    root = subprocess.check_output(["findmnt", "-no", "SOURCE", "/"], text=True).strip()
    uuid = subprocess.check_output(["blkid", "-s", "PARTUUID", "-o", "value", root], text=True).strip()
    with open(DEV, "r+b") as f:
        f.seek(DATA)
        f.write(k)
        f.write(i)
        f.flush()
        os.fsync(f.fileno())
        f.seek(HEAD)
        h = {"release": rel, "kernel": len(k), "initrd": len(i), "partuuid": uuid, "magic": k[56:60].hex()}
        f.write(json.dumps(h).encode().ljust(4096, b"\0"))
        f.flush()
        os.fsync(f.fileno())


def beat():
    fd = os.open(DEV, os.O_WRONLY | os.O_DIRECT)
    buf = mmap.mmap(-1, 4096)
    con = open("/proc/consoles").read().split("\n")[0]
    n = 0
    while True:
        n += 1
        buf[:] = json.dumps({"n": n, "up": time.monotonic(), "consoles": con}).encode().ljust(4096, b"\0")
        os.pwrite(fd, buf, 0)
        time.sleep(0.5)
        if time.monotonic() > 300:  # nobody on the host ended this VM
            with open("/proc/sysrq-trigger", "w") as f:
                f.write("o")


def flood(mode):
    time.sleep(5)
    if mode == "user":
        fd = os.open("/dev/hvc0", os.O_WRONLY | os.O_NOCTTY)
        line = (b"the console of a VM that writes without end " * 2)[:79] + b"\n"
        block = line * 800
        while True:
            os.write(fd, block)
    for p, v in (("printk_devkmsg", "on\n"), ("printk", "8 8 8 8\n")):
        with open("/proc/sys/kernel/" + p, "w") as f:
            f.write(v)
    fd = os.open("/dev/kmsg", os.O_WRONLY)
    while True:
        os.write(fd, b"<4>" + b"printk without end " * 40)


if sys.argv[1] == "prep":
    prep()
else:
    mode = [a.split("=")[1] for a in open("/proc/cmdline").read().split() if a.startswith("spike.flood=")]
    if mode:
        if os.fork():
            beat()
        flood(mode[0])
