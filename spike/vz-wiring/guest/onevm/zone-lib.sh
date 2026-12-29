# shellcheck shell=bash
# ONEVM=1 (Issue #29): how the zone VM reaches into its containers, sourced by zone-setup.sh and
# zone-check.sh. ZONE_RUNTIME is incus (the zone VM) or docker (test/onevm-in-docker.sh, where
# privileged Docker containers stand in for the Incus containers).
ZONE_RUNTIME=${ZONE_RUNTIME:-incus}
DEV_UID=1000
# where the scripts the containers run are copied to, in each container (used by zone-check.sh)
# shellcheck disable=SC2034
IN=/opt/spike-onevm

# cx <container> <command...>: as root in the container (stdin passed through)
cx() {
  _c=$1; shift
  case $ZONE_RUNTIME in
    incus) incus exec "$_c" -- "$@" ;;
    *) docker exec -i "$_c" "$@" ;;
  esac
}

# cu <container> <command...>: as the container's dev user (uid 1000), in its home
cu() {
  _c=$1; shift
  case $ZONE_RUNTIME in
    incus) incus exec "$_c" --user $DEV_UID --group $DEV_UID --cwd /home/dev \
             --env HOME=/home/dev --env USER=dev --env LOGNAME=dev -- "$@" ;;
    *) docker exec -i -u $DEV_UID:$DEV_UID -w /home/dev -e HOME=/home/dev -e USER=dev "$_c" "$@" ;;
  esac
}

# cpush <container> <file> <path in the container>
cpush() {
  case $ZONE_RUNTIME in
    incus) incus file push --create-dirs --mode 0755 "$2" "$1$3" ;;
    *) docker exec "$1" mkdir -p "$(dirname "$3")" && docker cp "$2" "$1:$3" ;;
  esac
}

# cpid <container>: the pid of its init, as the zone VM sees it
cpid() {
  case $ZONE_RUNTIME in
    incus) incus query "/1.0/instances/$1/state" | jq -r .pid ;;
    *) docker inspect -f '{{.State.Pid}}' "$1" ;;
  esac
}

# cprivileged <container>: true or false, as the runtime has it configured
cprivileged() {
  case $ZONE_RUNTIME in
    incus) [ "$(incus config get "$1" security.privileged)" = true ] && echo true || echo false ;;
    *) docker inspect -f '{{.HostConfig.Privileged}}' "$1" ;;
  esac
}

# root_map <pid>: the first line of its uid_map, "inside outside count"
root_map() { awk 'NR == 1 { print $1, $2, $3 }' "/proc/$1/uid_map"; }

# wire_up <container> <n>: eth0 in the container (the wire's NIC, already in its netns) gets
# 10.100.n.2/24, a default route to its gateway 10.100.n.1 and that gateway as DNS. Done from
# the zone VM with nsenter, so the container's own network setup plays no part.
wire_up() {
  _p=$(cpid "$1") || return 1
  nsenter -t "$_p" -n sh -ec "ip link set lo up; ip addr add 10.100.$2.2/24 dev eth0; ip link set eth0 up
    ip route add default via 10.100.$2.1" || return 1
  printf 'nameserver 10.100.%s.1\n' "$2" > "/tmp/spike-resolv-$1"
  # a symlink (systemd-resolved's stub) is replaced by a file; Incus and Docker may bind-mount
  # their own resolv.conf: write through it, else replace it
  cx "$1" sh -c '[ ! -L /etc/resolv.conf ] || rm -f /etc/resolv.conf; cat > /etc/resolv.conf 2>/dev/null || { umount /etc/resolv.conf 2>/dev/null; cat > /etc/resolv.conf; }' \
    < "/tmp/spike-resolv-$1"
  # dockerd started before the address and kept resolving through the image's stub (127.0.0.53):
  # a pull failed until a restart (Mac run 20261229-214941). The product sets DNS before dockerd starts
  cx "$1" sh -c 'if systemctl is-active -q docker; then systemctl restart docker; fi' || true
}


# mark <container>: /etc/spike-container names it (the image has no per-container files, and
# its /etc/hostname is the build VM's); the checks read it to tell whose root they see
mark() { echo "$1" | cx "$1" sh -c 'cat > /etc/spike-container'; }

# limiting_cgroup <pid> <file>: the outermost cgroup directory above the pid whose <file>
# (pids.max, memory.max) is not "max": the container's limit (Incus: lxc.payload.<c>). Not the
# innermost: systemd in the container puts its own, smaller TasksMax on units (init.scope: 614)
limiting_cgroup() {
  _d=/sys/fs/cgroup$(awk -F: '$1 == "0" { print $3 }' "/proc/$1/cgroup"); _l=
  while [ "$_d" != /sys/fs/cgroup ] && [ "$_d" != / ]; do
    [ "$(cat "$_d/$2" 2>/dev/null || echo max)" = max ] || _l=$_d
    _d=$(dirname "$_d")
  done
  [ -n "$_l" ] && echo "$_l"
}

# kill_flood <cgroup dir> <pattern>: kill -9 every process under that cgroup whose command line
# matches (pgrep -f), until none is left (30 s at most); prints how many are left. By each
# process's /proc/<pid>/cgroup: a container's cgroup.procs can refuse reads (threaded subtree)
kill_flood() {
  _rel=${1#/sys/fs/cgroup}; _i=0
  while [ $_i -lt 30 ]; do
    _n=0
    for _p in $(pgrep -f "$2"); do
      case $(awk -F: '$1 == "0" { print $3 }' "/proc/$_p/cgroup" 2>/dev/null) in
        "$_rel"|"$_rel"/*) kill -KILL "$_p" 2>/dev/null; _n=$((_n + 1)) ;;
      esac
    done
    [ "$_n" = 0 ] && break
    sleep 1; _i=$((_i + 1))
  done
  echo "$_n"
}

# work_nosuid <container>: /work without setuid and device files, so a setuid-root file that one
# container's root writes into /work is only a file in the other (adding flags to a mount is
# allowed in a container's own mount namespace). Not kept across a container restart.
work_nosuid() { cx "$1" mount -o remount,bind,nosuid,nodev /work; }
