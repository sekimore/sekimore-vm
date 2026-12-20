# shellcheck shell=bash
# Shared by gw-setup.sh and app-setup.sh (sourced, not run).
# Everything the host reads is a line "SPIKE ..." on the serial console (/dev/hvc0 under vz).

# say <text>: one line to the serial console and to /var/log/spike.log
say() {
  _line="SPIKE $*"
  printf '%s\n' "$_line" >> /var/log/spike.log
  if [ -c /dev/hvc0 ]; then printf '%s\n' "$_line" > /dev/hvc0 2>/dev/null; fi
  return 0
}

# res <step> <PASS|FAIL|INFO> <detail...>: one row of the summary table
res() {
  _step=$1; _st=$2; shift 2
  say "RESULT $SPIKE_VM.$_step $_st $*"
}

# up: seconds since the guest kernel started
up() { cut -d' ' -f1 /proc/uptime; }

# since <uptime>: whole seconds from that uptime to now
since() { awk -v a="$1" -v b="$(up)" 'BEGIN { printf "%d", b - a }'; }

# if_by_mac <mac>: the interface name with that MAC (fixed by vfkit's mac=)
if_by_mac() {
  for _d in /sys/class/net/*; do
    if [ "$(cat "$_d/address" 2>/dev/null)" = "$1" ]; then basename "$_d"; return 0; fi
  done
  return 1
}

# wait_for <seconds> <command...>: retry once a second until the command succeeds
wait_for() {
  _n=$1; shift
  _i=0
  while [ "$_i" -lt "$_n" ]; do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 1
    _i=$((_i + 1))
  done
  return 1
}

APT="apt-get -qq -o DPkg::Lock::Timeout=300 -o Acquire::Retries=3"
export DEBIAN_FRONTEND=noninteractive

# apt_install <pkg...>: update + install, bounded in time (the image runs unattended-upgrades at first boot)
apt_install() {
  # shellcheck disable=SC2086 # APT is a command line
  timeout 900 $APT update && timeout 1200 $APT install -y --no-install-recommends "$@"
}
