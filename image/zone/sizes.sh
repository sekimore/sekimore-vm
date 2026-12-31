# sizes.sh: the containers' limits and the disk sizes the host's settings give, applied in the zone
# VM. Not part of the image: the daemon sends it over the control channel after each start, with
# these variables set before it (all MiB, whole numbers):
#   SANDBOX="<memory> <cpus> <processes> <pool>" TRUSTED="…" WORK=<MiB>
# Nothing shrinks. Prints what it is now, "size <sandbox|trusted|work> <MiB>", and "note <why>" for
# a size that could not be reached (the old one stays). Fails when a limit is not in force: a
# container could then take the memory of the other one or of the VM.
lib=/usr/local/lib/sekivm
[ -f /etc/sekivm/disk.env ] || { echo "none"; exit 0; }
incus admin waitready --timeout 90 >/dev/null 2>&1 || { echo "incusd does not answer"; exit 1; }
# the containers start at the boot; Incus changes nothing on one that is just starting
for _ in $(seq 180); do
  case $(systemctl show -P ActiveState sekivm-zones.service) in active | failed) break ;; esac
  sleep 0.5
done
mib() { echo $(($(stat -c %s "$1") / 1048576)); }
one() { tr '\n' ' ' | cut -c1-200; }

# the VM's own filesystem, to the end of a disk that grew on the host
src=$(findmnt -no SOURCE /)
part=${src##*/}
if [ -r "/sys/class/block/$part/partition" ]; then
  disk=$(basename "$(dirname "$(readlink -f "/sys/class/block/$part")")")
  # exit 1: nothing to grow
  o=$(growpart "/dev/$disk" "$(cat "/sys/class/block/$part/partition")" 2>&1) || case $o in NOCHANGE*) ;; *) echo "note the VM's partition did not grow: $(echo "$o" | one)" ;; esac
fi
o=$(resize2fs "$src" 2>&1) || echo "note the VM's filesystem did not grow: $(echo "$o" | one)"
# what ext4 keeps for root alone is a share of the disk, 6 GiB of 160: that much was missing to the
# parts below. 512 MiB do, whatever the size (disk-room.sh leaves the VM its reserve besides)
o=$(tune2fs -r $((536870912 / $(stat -fc %S /))) "$src" 2>&1) || echo "note the VM's filesystem keeps more for root: $(echo "$o" | one)"

# is there room for <MiB> more, with the VM's reserve
room() { o=$("$lib/disk-room.sh" "$1" 2>&1) && return; echo "note $2 stays at $3 MiB, no room for $1 MiB more on the VM's disk:$o"; return 1; }

r=0
# what btrfs has of <container>'s pool
btr() { btrfs filesystem usage -b "/var/lib/incus/storage-pools/$1" 2>/dev/null | awk '/Device size:/ { printf "%d", $3 / 1048576; exit }'; }
container() {
  c=$1 mem=$2 cpus=$3 procs=$4 pool=$5
  img=/var/lib/incus/disks/$c.img
  have=$(mib "$img")
  if [ "$pool" -gt "$have" ] && room $((pool - have)) "$c's disk" "$have"; then
    o=$(incus storage set "$c" "size=${pool}MiB" </dev/null 2>&1) || echo "note $c's disk: $(echo "$o" | one)"
  fi
  have=$(mib "$img") all=$(btr "$c")
  spare=$(sed -n 's/^SPARE_MIB=//p' /etc/sekivm/disk.env)
  # a start that was stopped here before made the file larger and not what is in it
  if [ "${all:-0}" -lt $((have - ${spare:-256} - 16)) ]; then
    o=$(losetup -c "$(losetup -nO NAME -j "$img" | head -n 1)" 2>&1 && btrfs filesystem resize max "/var/lib/incus/storage-pools/$c" 2>&1) || echo "note $c's disk: $(echo "$o" | one)"
    all=$(btr "$c")
    [ "${all:-0}" -ge $((have - ${spare:-256} - 16)) ] || have=$((${all:-0} + ${spare:-256}))
  fi
  echo "size $c $have"
  # the root: what a new container and the docker and home volumes leave of the pool. An image
  # without those volumes keeps everything in the root
  if incus storage volume show "$c" docker >/dev/null 2>&1 </dev/null; then root=$((have / 3)); else root=$((have - ${spare:-256} - 768)); fi
  [ "$root" -ge 3072 ] || root=3072
  if [ -f "/etc/sekivm/ct-$c.env" ]; then
    for kv in "MEM=${mem}MiB" "CPUS=$cpus" "PROCS=$procs" "DISK=${root}MiB"; do
      sed -i "s/^${kv%%=*}=.*/$kv/" "/etc/sekivm/ct-$c.env"
    done
  fi
  for i in "$c" "$c-next" "$c-old"; do
    j=$(incus query "/1.0/instances/$i" 2>/dev/null </dev/null) || { [ "$i" != "$c" ] || { echo "no container $c"; r=1; }; continue; }
    is=$(echo "$j" | jq -r '[.config["limits.memory"], .config["limits.cpu"], .config["limits.processes"]] | join(" ")')
    if [ "$is" != "${mem}MiB $cpus $procs" ]; then
      o=$(incus config set "$i" "limits.memory=${mem}MiB" "limits.cpu=$cpus" "limits.processes=$procs" </dev/null 2>&1) || { echo "$i's limits: $(echo "$o" | one)"; r=1; }
    fi
    # what sets it is made with the image
    echo "$j" | jq -r '.config["raw.lxc"] // ""' | grep -q '^lxc.cgroup2.devices.deny = a' || echo "note $i has no device limit, this zone was made before there was one: a new zone image brings it, and deletes everything in the zone"
    if [ "$(echo "$j" | jq -r '.devices.root.size // ""')" != "${root}MiB" ]; then
      o=$(incus config device set "$i" root "size=${root}MiB" </dev/null 2>&1) || echo "note $i's root: $(echo "$o" | one)"
    fi
  done
  # Incus gives the container all of the pool when it grows; this takes back the part that is kept.
  # Looked at each time: it is refused while the container's files need that part
  all=$(btr "$c")
  if [ "${all:-0}" -gt $((have - ${spare:-256})) ]; then
    o=$("$lib/pool-spare.sh" "$c" close 2>&1) || echo "note $(echo "$o" | one)"
  fi
}
# shellcheck disable=SC2086 # four numbers each
container sandbox $SANDBOX
# shellcheck disable=SC2086
container trusted $TRUSTED

w=/var/lib/sekivm/work.img
have=$(mib "$w")
if [ "$WORK" -gt "$have" ] && room $((WORK - have)) /work "$have"; then
  o=$("$lib/work-grow.sh" $((WORK - have)) 2>&1) || echo "note /work: $(echo "$o" | one)"
fi
echo "size work $(mib "$w")"
exit $r
