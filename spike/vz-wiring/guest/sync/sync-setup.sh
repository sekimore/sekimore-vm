#!/bin/bash
# app VM with SYNC=1 (Issue #14), run by app-setup.sh once apt works through the gateway: git, a
# git/git clone in the work folder (with a node_modules/ beside .git/, both never synced), the
# hostile fixtures, and the sync agent on vsock (the host connects; the VM has no route to it).
# Not fatal to app-setup.sh: every step gives a row, "SPIKE <vm>.sync.ready status=ok|failed" last.
# Env (/etc/spike/env): SYNC_PORT SYNC_CANARY SYNC_CANARY_REL SYNC_REPO_URL
# shellcheck source=SCRIPTDIR/../common.sh
. /opt/spike/common.sh
# shellcheck disable=SC1091 # written by cloud-init
. /etc/spike/env
state=failed
trap 'say "$SPIKE_VM.sync.ready status=$state"' EXIT
U=debian

t=$(up)
if apt_install git python3; then res sync.apt PASS "git python3 in $(since "$t")s"
else res sync.apt FAIL "apt-get install failed"; exit 1; fi
mkdir -p /srv/work /srv/sync-trash
chown "$U:" /srv/work /srv/sync-trash

t=$(up)
if timeout 600 runuser -u "$U" -- git clone -q --depth 1 "$SYNC_REPO_URL" /srv/work/repo >/var/log/spike-sync-clone.log 2>&1; then
  res sync.clone PASS "$SYNC_REPO_URL: $(find /srv/work/repo -path /srv/work/repo/.git -prune -o -type f -print | wc -l) files besides .git in $(since "$t")s"
else
  res sync.clone FAIL "git clone $SYNC_REPO_URL: $(tail -n 1 /var/log/spike-sync-clone.log | cut -c1-200)"
fi
runuser -u "$U" -- sh -c 'mkdir -p /srv/work/repo/node_modules/pkg && echo "module.exports = 1" > /srv/work/repo/node_modules/pkg/index.js'

umask 022
if CANARY=$SYNC_CANARY CANARY_REL=$SYNC_CANARY_REL bash /opt/spike/share/hostile.sh setup; then
  res sync.hostile INFO "hostile/: $(find /srv/work/hostile -mindepth 1 -printf '%P(%y) ' | cut -c1-250)"
else
  res sync.hostile FAIL "hostile.sh setup failed"
fi

# G15 (Issue #44): a hostile sandbox against the jailed agent, on this kernel and architecture
# (g15-guest.py; the same as test/g15-in-docker.sh), under /srv/g15, before the real agent starts
t=$(up)
if out=$(timeout 900 python3 /opt/spike/sync/g15-guest.py --sync /opt/spike/sync/sync.py --mode jail \
    --prefix /srv/g15 --secs 2 --bench 2>&1); then g15=PASS; else g15=FAIL; fi
printf '%s\n' "$out" | while read -r _n _st _d; do
  # rows only: the closing tally ("0 FAIL") also has a status word in its second field
  case $_n in g15.*) ;; *) continue ;; esac
  case $_st in PASS|FAIL|INFO) res "sync.$_n" "$_st" "$_d" ;; esac
done
res sync.g15 "$g15" "g15-guest.py --mode jail in $(since "$t")s: $(printf '%s\n' "$out" | tail -n 1 | cut -c1-200)"
rm -rf /srv/g15

# the agent, restarted when killed (the cut checks kill it). SYNC_JAIL=1 (the default): as root,
# as the zone VM's guest agent runs; each link is served by a process jailed to the work folder's
# owner (G15). SYNC_JAIL=0: as the work folder's user, no jail (as before Issue #44).
if [ "${SYNC_JAIL:-1}" = 1 ]; then
  systemd-run --unit=spike-sync-agent -p Restart=always -p RestartSec=1 \
    python3 /opt/spike/sync/sync.py agent --vsock "$SYNC_PORT" --base /srv/work --trash /srv/sync-trash --jail >/dev/null 2>&1
  who="root, each link jailed to $U"
else
  systemd-run --unit=spike-sync-agent --uid="$U" -p Restart=always -p RestartSec=1 \
    python3 /opt/spike/sync/sync.py agent --vsock "$SYNC_PORT" --base /srv/work --trash /srv/sync-trash >/dev/null 2>&1
  who=$U
fi
if wait_for 10 systemctl is-active -q spike-sync-agent; then
  res sync.agent PASS "sync.py agent on vsock $SYNC_PORT as $who, /srv/work ($(python3 --version 2>&1))"
else
  res sync.agent FAIL "spike-sync-agent did not start: $(journalctl -u spike-sync-agent -n 2 --no-pager 2>&1 | tr '\n' ' ' | cut -c1-200)"
  exit 1
fi
state=ok
