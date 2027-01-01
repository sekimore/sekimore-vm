# ready.sh: waits until both containers of the zone VM can be used. Not part of the image: the
# daemon sends it over the control channel at the end of each `up`, with LIMIT=<seconds> before it.
# Ready: systemd in the container has finished its start (one failed unit does not count) and eth0
# has its default route. Prints "waits <container> <why>" for one that is not after LIMIT.
# The container's root decides what the programs in it print and when they end: little of it is read,
# and each has 10 s. Each container is asked by itself, so that one cannot use up the other's time.
[ -f /etc/sekivm/disk.env ] || exit 0
end=$(($(date +%s) + LIMIT))
some() { timeout -k 1 10 "$@" 2>&1 </dev/null | head -c 200 | tr -c '[:print:]' ' '; }
why() {
  [ ! -e "/run/sekivm/held-$1" ] || { echo "is held: it is built from a Dockerfile and starts once sekimore-vm up says which is approved"; return; }
  s=$(some incus exec "$1" -- systemctl is-system-running)
  case $s in
  'running ' | 'degraded ') ;;
  *) echo "is not up: $s($(some incus list "^$1\$" -c s -f csv))"; return ;;
  esac
  case $(some incus exec "$1" -- ip -4 route show default) in default*) ;; *) echo "has no network" ;; esac
}
for c in sandbox trusted; do
  while w=$(why "$c"); [ -n "$w" ]; do
    if [ "$(date +%s)" -ge "$end" ]; then echo "waits $c $w"; break; fi
    sleep 0.5
  done &
done
wait
exit 0
