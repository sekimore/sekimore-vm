#!/usr/bin/env python3
"""The zone's image script with the containers' image taken from snapshot.debian.org (Issue #240).

  snapshot-zone.py <image/zone/provision.sh> <snapshot id> > <copy>

image/zone/provision.sh gives mmdebstrap the mirrors of today, and the acceptance kit's recipe of a
zone disk hashes that script: changing it would stop every zone whose disk the kit made. So the
build pushes this copy instead: the same script, mmdebstrap given the snapshot, and the image
keeping deb.debian.org for later. Fails unless each line it changes is there exactly once.
"""
import re
import sys

LINES = [
    ("  'deb http://deb.debian.org/debian trixie main' \\\n",
     '  "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/%(id)s trixie main" \\\n'),
    ("  'deb http://deb.debian.org/debian trixie-updates main' \\\n",
     '  "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian/%(id)s trixie-updates main" \\\n'),
    ("  'deb http://security.debian.org/debian-security trixie-security main' > /var/log/sekivm-mmdebstrap.log 2>&1 \\\n",
     '  "deb [check-valid-until=no] http://snapshot.debian.org/archive/debian-security/%(id)s trixie-security main" > /var/log/sekivm-mmdebstrap.log 2>&1 \\\n'),
    # after the check that the three suites are there: the image's sources for later
    ('  trixie "$img/rootfs.tar" \\\n',
     "  --customize-hook='printf \"deb http://deb.debian.org/debian trixie main\\ndeb http://deb.debian.org/debian trixie-updates main\\n"
     "deb http://security.debian.org/debian-security trixie-security main\\n\" > \"$1/etc/apt/sources.list\"' \\\n"
     '  trixie "$img/rootfs.tar" \\\n'),
]


def main(argv):
    if len(argv) != 3 or not re.fullmatch(r"[0-9]{8}T[0-9]{6}Z", argv[2]):
        sys.exit(__doc__)
    s = open(argv[1]).read()
    for old, new in LINES:
        if s.count(old) != 1:
            sys.exit("snapshot-zone.py: %s: not once: %r" % (argv[1], old.strip()))
        s = s.replace(old, new % {"id": argv[2]} if "%(id)s" in new else new)
    sys.stdout.write(s)


if __name__ == "__main__":
    main(sys.argv)
