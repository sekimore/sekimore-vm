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

# the agent as the work folder's user, restarted when killed (the cut checks kill it)
systemd-run --unit=spike-sync-agent --uid="$U" -p Restart=always -p RestartSec=1 \
  python3 /opt/spike/sync/sync.py agent --vsock "$SYNC_PORT" --base /srv/work --trash /srv/sync-trash >/dev/null 2>&1
if wait_for 10 systemctl is-active -q spike-sync-agent; then
  res sync.agent PASS "sync.py agent on vsock $SYNC_PORT as $U, /srv/work ($(python3 --version 2>&1))"
else
  res sync.agent FAIL "spike-sync-agent did not start: $(journalctl -u spike-sync-agent -n 2 --no-pager 2>&1 | tr '\n' ' ' | cut -c1-200)"
  exit 1
fi
state=ok
