#!/usr/bin/env python3
"""console.sh's row with the real script and stand-ins for the CLI and the VM: the VM is made to
write on the port its VMM reads (hvc0, not /dev/console, which is tty0 in the zone VM), and the
row leaves the names of the script that sources it alone. No VM, no network."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent

# The zone VM: what it is told to write to hvc0 reaches the console's file; /dev/console does not
SCRIPT = r"""
set -u
VMHOME=$T; mkdir -p "$T/log"; printf 'boot 1\nboot 2\n' > "$T/log/zone-com1.log"
now() { python3 -c 'import time; print("%.3f" % time.time())'; }
calc() { awk "BEGIN { printf \"%.${2:-1}f\", $1 }"; }
holds() { awk "BEGIN { exit !($1) }"; }
oneline() { tr -d '\r' | tr '\n' ',' | sed 's/,$//; s/,/, /g'; }
status_json() { echo '{}'; }
json_get() { echo $$; }
row() { echo "ROW $1 $2 $3"; }
sleep() { :; }
ex() {
  echo "$2" >> "$T/ex"
  case $2 in
    *systemd-run*) echo started ;;
    *is-active*) printf 'active\nanswers\n' ;;
    *'systemctl stop'*)
      case $2 in *'> /dev/hvc0') echo "$2" | grep -o 'accept-console-[0-9]*-end' >> "$T/log/zone-com1.log" ;; esac ;;
  esac
}
. "$HERE/console.sh"
con_sizes() { echo '2097152 1048576 1048576 0'; }
_mark=records-mark _s=keep _t=keep _o=keep
console_rows
echo "AFTER $_mark $_s $_t $_o"
"""


class ConsoleRow(unittest.TestCase):
    def test_writes_to_hvc0_and_keeps_the_callers_names(self):
        with tempfile.TemporaryDirectory() as t:
            r = subprocess.run(["bash", "-c", SCRIPT], env={"T": t, "HERE": str(HERE), "PATH": os.environ["PATH"]},
                               capture_output=True, text=True, timeout=60)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("ROW console.bound PASS", r.stdout)
            self.assertIn("AFTER records-mark keep keep keep", r.stdout)
            sent = Path(t, "ex").read_text()
            self.assertIn("> /dev/hvc0", sent)
            self.assertNotIn("/dev/console", sent)


if __name__ == "__main__":
    unittest.main()
