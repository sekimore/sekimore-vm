#!/usr/bin/env python3
"""sign.sh uses the ssh-agent it starts itself, with a throwaway key, and no other: not the one at
SSH_AUTH_SOCK, and not when its own does not start. The real script with real agents and git; the
CLI and the VMs are stubs. No VM, no network."""
import os
import shutil
import socket
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
COMMENT = "person@private-host"

# The CLI. What it signs, it signs as the daemon would: with the agent and the key it is given
SVM = r"""
echo "$*" >> "$T/calls"
fp=$(cat "$T/fp" 2>/dev/null)
case "$1 $2 $3" in
  "config git_signing.key --unset") rm -f "$T/fp"; exit 0 ;;
  "config git_signing.key "*) echo "$3" > "$T/fp"; exit 0 ;;
  "down  "|"up  ") ssh-add -L >> "$T/keys" 2>&1; exit 0 ;;
  "status  ") echo "signing  on" ;;
  "approve accept --withdraw") : > "$T/rule" ;;
  "approve accept --file")
    grep git_signing "$4" > "$T/rule"
    [ ! -s "$T/rule" ] || echo "  sandbox  git_signing true: your key $fp"
    echo "sekimore-vm approve accept --id $(printf '%064d' 7)" ;;
  "exec sandbox --"|"exec trusted --")
    shift 3
    # the gateway's files: git's settings to sign only where the rules in force have it
    if { [ -s "$T/rule" ] && [ "$ZONE" = sandbox ]; } || [ "$ZONE" = "$(cat "$T/too" 2>/dev/null)" ]; then
      export GIT_CONFIG_COUNT=4 GIT_CONFIG_KEY_0=gpg.format GIT_CONFIG_VALUE_0=ssh \
        GIT_CONFIG_KEY_1=gpg.ssh.program GIT_CONFIG_VALUE_1=ssh-keygen GIT_CONFIG_KEY_2=commit.gpgSign GIT_CONFIG_VALUE_2=true \
        GIT_CONFIG_KEY_3=user.signingKey GIT_CONFIG_VALUE_3="key::$(ssh-add -L | head -n 1)"
      echo "signing: signed sha512:00 at 1" >> "$T/home/log/daemon.log"
    fi
    # the program at its fixed path is not there: git's words for that are taken for the gateway's
    "$@" | sed "s|error: .*|sekimore: ${SAYS-git_signing is not in its approved rules}|" ;;
esac
""".replace("shift 3\n", "ZONE=$2; shift 3\n")

# what accept-gw.sh has when it sources sign.sh
BEFORE = r"""
AP_DIR=$T/approve AP_FILE=$T/approve/config.yml VMHOME=$T/home SVM=$T/bin/sekimore-vm ALLOW=host.example SB=x
row() { echo "ROW $1 $2 $3"; }
svm() { "$SVM" "$@" 2>&1; }
verdict_of() { if [ "$1" = 0 ]; then echo PASS; else echo FAIL; fi; }
oneline() { tr -d '\r' | tr '\n' ',' | sed 's/,$//; s/,/, /g'; }
ap_has() { printf '%s\n' "$1" | grep -qE -- "$2"; }
ap_files() { echo files; }; ap_fine() { [ "$1" = files ]; }
ap_id() { printf '%s\n' "$1" | sed -nE 's/.*--id ([0-9a-f]{64}).*/\1/p' | head -n 1; }
zn() { echo ok; }; gw() { echo ok; }; ex() { echo '{}'; }; https() { echo 'ok 200'; }; ok23() { [ "$1" = 'ok 200' ]; }
sleep() { :; }
set -u
. "$HERE/sign.sh"
echo "AFTER agent=${SSH_AUTH_SOCK-none} settings=${SEKIMORE_VM_CONFIG-none} pid=${SIGN_PID:-none}"
"""


class Sign(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory(dir="/tmp")  # a socket's path has to be short
        self.addCleanup(t.cleanup)
        self.d = Path(t.name).resolve()
        for n in "bin", "approve", "home/log":
            (self.d / n).mkdir(parents=True)
        (self.d / "home/log/daemon.log").touch()
        self.tool("sekimore-vm", SVM)
        self.tool("timeout", 'shift; exec "$@"')  # macOS has none; in the zone it is Debian's
        # the person's agent with another key, and a door before it that counts who comes
        real, self.door = self.d / "real", self.d / "person"
        o = subprocess.run(["ssh-agent", "-s", "-a", real], check=True, capture_output=True, text=True).stdout
        pid = int(o.split("SSH_AGENT_PID=")[1].split(";")[0])
        self.addCleanup(os.kill, pid, 15)
        key = self.d / "person-key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", COMMENT, "-f", key], check=True)
        subprocess.run(["ssh-add", "-q", key], check=True, env=dict(os.environ, SSH_AUTH_SOCK=str(real)), stderr=subprocess.DEVNULL)
        self.blob = (self.d / "person-key.pub").read_text().split()[1]
        self.fp = subprocess.run(["ssh-keygen", "-lf", key], check=True, capture_output=True, text=True).stdout.split()[1]
        self.came = 0
        s = socket.socket(socket.AF_UNIX)
        s.bind(str(self.door))
        s.listen()
        self.addCleanup(s.close)
        threading.Thread(target=self.serve, args=(s, str(real)), daemon=True).start()

    def tool(self, name, body):
        f = self.d / "bin" / name
        f.write_text(f"#!/bin/bash\n{body}\n")
        f.chmod(0o755)

    def serve(self, s, real):
        while True:
            try:
                a = s.accept()[0]
            except OSError:
                return
            self.came += 1
            b = socket.socket(socket.AF_UNIX)
            b.connect(real)
            with a, b:
                back = threading.Thread(target=self.pump, args=(b, a), daemon=True)
                back.start()
                self.pump(a, b)
                back.join()

    @staticmethod
    def pump(x, y):
        try:
            while m := x.recv(4096):
                y.sendall(m)
            y.shutdown(socket.SHUT_WR)
        except OSError:
            pass

    def run_rows(self):
        env = dict(os.environ, T=str(self.d), HERE=str(HERE), SSH_AUTH_SOCK=str(self.door),
                   HOME=str(self.d / "home"), PATH=f"{self.d}/bin:{os.environ['PATH']}")
        env.pop("SEKIMORE_VM_CONFIG", None)
        p = subprocess.run(["/bin/bash", "-c", BEFORE], env=env, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
        out = p.stdout + p.stderr
        rows = {l.split()[1]: l.split()[2] for l in out.splitlines() if l.startswith("ROW ")}
        # nothing of the person's agent anywhere: not asked, not shown, not given to the CLI
        self.assertEqual(self.came, 0, out)
        keys = self.d / "keys"
        for text in out, keys.read_text() if keys.exists() else "":
            for private in COMMENT, self.blob, self.fp:
                self.assertNotIn(private, text)
        self.assertIn("AFTER agent=none settings=none pid=none", out)
        # the key was in the host config while the rows ran, and is not after them
        self.assertFalse((self.d / "fp").exists(), out)
        self.assertIn("config git_signing.key --unset", (self.d / "calls").read_text())
        self.assertFalse((self.d / "approve/sign-key").exists())
        return rows, out

    def test_the_rows_sign_with_the_throwaway_agent_only(self):
        rows, out = self.run_rows()
        self.assertEqual(rows, dict.fromkeys(("sign.sandbox", "sign.trusted", "sign.no-rule", "sign.back"), "PASS"), out)
        self.assertIn("ssh-ed25519", (self.d / "keys").read_text())

    def test_the_gateway_has_to_say_why(self):
        os.environ["SAYS"] = "the gateway ended the connection: commits are not signed in this zone"
        self.addCleanup(os.environ.pop, "SAYS")
        rows, out = self.run_rows()
        self.assertEqual([rows["sign." + k] for k in ("sandbox", "trusted", "no-rule")], ["PASS", "FAIL", "FAIL"], out)

    def test_a_signature_in_trusted_fails_the_rows(self):
        (self.d / "too").write_text("trusted")
        rows, out = self.run_rows()
        self.assertEqual((rows["sign.sandbox"], rows["sign.trusted"]), ("PASS", "FAIL"), out)

    def test_without_its_own_agent_the_rows_fail_and_nothing_is_signed(self):
        real = shutil.which("ssh-agent")
        for body in "exit 1", f"{real} -s -a /nowhere/agent":
            with self.subTest(body):
                (self.d / "calls").write_text("")
                self.tool("ssh-agent", body)
                rows, out = self.run_rows()
                for k in "sandbox", "trusted", "no-rule":
                    self.assertEqual(rows[f"sign.{k}"], "FAIL", out)
                self.assertNotIn("bash -s", (self.d / "calls").read_text())

    def test_the_door_is_seen_when_it_is_used(self):
        """The control: with this agent a use of it is counted, and shows the comment."""
        o = subprocess.run(["ssh-add", "-L"], env=dict(os.environ, SSH_AUTH_SOCK=str(self.door)), capture_output=True, text=True)
        self.assertIn(COMMENT, o.stdout)
        self.assertEqual(self.came, 1)


if __name__ == "__main__":
    unittest.main()
