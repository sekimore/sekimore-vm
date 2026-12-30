# ready.sh: waits until both containers of the zone VM can be used. Not part of the image: the
# daemon sends it over the control channel at the end of each `up`, with LIMIT=<seconds> before it.
# Ready: systemd in the container has finished its start (one failed unit does not count) and eth0
# has its default route. Prints "waits <container> <why>" for one that is not after LIMIT.
[ -f /etc/sekivm/disk.env ] || exit 0
end=$(($(date +%s) + LIMIT))
one() { tr '\n' ' ' | cut -c1-160; }
why() {
  s=$(timeout 10 incus exec "$1" -- systemctl is-system-running 2>&1 </dev/null)
  case $s in
  running | degraded) ;;
  *) echo "is not up: $(echo "$s" | one)($(timeout 10 incus list "^$1\$" -c s -f csv 2>&1 </dev/null | one))"; return ;;
  esac
  [ -n "$(timeout 10 incus exec "$1" -- ip -4 route show default 2>/dev/null </dev/null)" ] || echo "has no network"
}
for c in sandbox trusted; do
  while w=$(why "$c"); [ -n "$w" ]; do
    if [ "$(date +%s)" -ge "$end" ]; then echo "waits $c $w"; break; fi
    sleep 0.5
  done
done
exit 0
