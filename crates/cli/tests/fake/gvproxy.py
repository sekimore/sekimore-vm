#!/usr/bin/env python3
"""A stand-in for gvproxy in tests/vfkit_fake.rs: reads -config, checks the token file is the
user's only, binds the unixgram socket the config names and waits."""
import json
import os
import socket
import stat
import sys
import threading

cfg = json.load(open(sys.argv[sys.argv.index("-config") + 1]))
tok = cfg["api-token-file"]
if stat.S_IMODE(os.stat(tok).st_mode) != 0o600 or len(open(tok).read()) != 64:
    sys.exit("the token file is not 64 characters, mode 600")
s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind(cfg["interfaces"]["vfkit"][len("unixgram://"):])
threading.Event().wait()
