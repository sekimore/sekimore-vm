#!/bin/bash
# The app VM is ready when dockerd answers (its store on the data disk). After that: the LAN to
# the gateway, an allowed and a denied https site through it.
# Env (/etc/spike/env): SPIKE_VM GW ALLOWED DENIED
# shellcheck source=/dev/null
. /opt/spike/common.sh
# shellcheck source=/dev/null
. /etc/spike/env
st=ok
if wait_for 120 docker info; then
  res time.dockerd INFO "dockerd ready at $(up)s since boot, store $(docker info -f '{{.DockerRootDir}}')"
else
  res dockerd FAIL "dockerd did not answer within 120s"
  say "$SPIKE_VM.done uptime=$(up) status=failed"
  exit 1
fi
up > /run/sekimore/ready
say "$SPIKE_VM.ready=$(up)"
if wait_for 30 ping -c 1 -W 1 "$GW"; then res lan PASS "the gateway $GW answers at $(up)s"
else res lan FAIL "no answer from $GW"; st=failed; fi
if wait_for 12 curl -sS -m 10 -o /dev/null "https://$ALLOWED/"; then res allow PASS "https://$ALLOWED/ through the gateway at $(up)s"
else res allow FAIL "https://$ALLOWED/ did not work within 120s"; st=failed; fi
if curl -sS -m 10 -o /dev/null "https://$DENIED/" 2>/dev/null; then res deny FAIL "reached https://$DENIED/"; st=failed
else res deny PASS "https://$DENIED/ blocked"; fi
res mem.vm INFO "$(free -m | awk '/^Mem:/ { print "used " $3 " MiB, buff/cache " $6 " MiB, available " $7 " MiB of " $2 }')"
say "$SPIKE_VM.done uptime=$(up) status=$st"
