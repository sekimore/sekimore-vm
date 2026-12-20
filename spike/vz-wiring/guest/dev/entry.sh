#!/bin/sh
# Starts dockerd in the background and sshd in the foreground.
# cgroup v2: move this process out of the root cgroup so dockerd can enable controllers
# (the same step as the official docker:dind entrypoint).
if [ -f /sys/fs/cgroup/cgroup.controllers ]; then
  mkdir -p /sys/fs/cgroup/init
  xargs -rn1 < /sys/fs/cgroup/cgroup.procs > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null || :
  sed -e 's/ / +/g' -e 's/^/+/' < /sys/fs/cgroup/cgroup.controllers > /sys/fs/cgroup/cgroup.subtree_control 2>/dev/null || :
fi
# Ranges unlike the outer docker0 (172.17.0.0/16), which dev itself sits on: the default bridge,
# and the pool for user networks (compose projects), which would otherwise start at 172.17.
dockerd --bip 172.30.0.1/24 --default-address-pool base=172.29.0.0/16,size=24 > /var/log/dockerd.log 2>&1 &
mkdir -p /run/sshd
exec /usr/sbin/sshd -D -e
