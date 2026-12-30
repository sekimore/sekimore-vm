# shellcheck shell=bash
# The zone VM's sizes, sourced by accept-gw.sh after its last `down`: sizes.ps1's rows on macOS, on a
# copy of the disks (a disk does not shrink, and the other rows want the small one). Leaves nothing.
# shellcheck disable=SC2154,SC2016,SC2086,SC2319,SC2034

SZ_CONFIG=$WORK/sizes.toml
SZ_WAS=$SEKIMORE_VM_CONFIG
sz_num() { _v=$(ex zone "$1" 40 | tr -dc 0-9); echo "${_v:-0}"; }
# sz_is: what the zone VM and its containers have, asked in there (MiB)
sz_is() {
  _o="mem=$(sz_num "awk '/MemTotal/ { print int(\$2 / 1024) }' /proc/meminfo") cpus=$(sz_num nproc) root=$(sz_num 'df -BM --output=size / | tail -n 1') work=$(sz_num 'df -BM --output=size /srv/work | tail -n 1')"
  for _c in sandbox trusted; do
    _o="$_o $_c-mem=$(sz_num "incus exec $_c -- cat /sys/fs/cgroup/memory.max | awk '{ printf \"%d\", \$1 / 1048576 }'")"
    _o="$_o $_c-pids=$(sz_num "incus exec $_c -- cat /sys/fs/cgroup/pids.max")"
    _o="$_o $_c-disk=$(sz_num "btrfs filesystem usage -b /var/lib/incus/storage-pools/$_c | awk '/Device size:/ { printf \"%d\", \$3 / 1048576; exit }'")"
  done
  echo "$_o"
}
# sz_bad <status JSON> <sz_is>: what is not as the status says. The pool lacks the part that is kept
# back (256 MiB), a file system its own structures
sz_bad() {
  printf '%s' "$1" | "$PY" -c 'import json, sys
s = json.load(sys.stdin).get("sizes")
if not s: sys.exit(print("no sizes in the status"))
i = {k: int(v) for k, v in (p.split("=") for p in sys.argv[1].split())}
bad = []
if not s["memory_mib"] * 0.9 <= i["mem"] <= s["memory_mib"]: bad.append("memory")
if i["cpus"] != s["cpus"]: bad.append("cpus")
if i["root"] < s["disk_mib"] * 0.95 - 512: bad.append("the file system of the VM")
if i["work"] < s["work_mib"] * 0.95: bad.append("/work")
for c in "sandbox", "trusted":
    for a, b in ("mem", s[c]["memory_mib"]), ("pids", s[c]["processes"]), ("disk", s[c]["disk_mib"] - 256):
        if i[c + "-" + a] != b: bad.append(c + " " + a)
if s["sandbox"]["memory_mib"] + s["trusted"]["memory_mib"] >= s["memory_mib"]: bad.append("the containers may take all of the memory")
print(", ".join(bad))' "$2" 2>&1
}
sz_kept() { ex zone 'incus exec sandbox -- cat /root/sizes /work/sizes-mark' 40 | tr '\n' ' ' | sed 's/ $//'; }
sz_get() { printf '%s' "$1" | json_get "s['sizes']$2"; }

rm -rf "${WORK:?}/vm-sizes"
cp -Rc "$DISKS" "$WORK/vm-sizes" 2>/dev/null || cp -R "$DISKS" "$WORK/vm-sizes" || die "no copy of the disks"
export SEKIMORE_VM_DISKS=$WORK/vm-sizes
_r=$(svm up); _c=$?
ex zone 'incus exec sandbox -- sh -c "echo kept > /root/sizes; echo work > /work/sizes-mark"' 40 >/dev/null
SZ0=$(status_json); _is=$(sz_is); _b=$(sz_bad "$SZ0" "$_is")
[ $_c = 0 ] && [ -z "$_b" ]; row sizes.given "$(verdict_of $?)" "the sizes of small.toml: $_is${_b:+; not as wanted: $_b}"
svm down >/dev/null

# no settings: this Mac's defaults
SEKIMORE_VM_CONFIG=$WORK/no-such.toml
_t0=$(date +%s); _r=$(svm up); _c=$?; _s=$(( $(date +%s) - _t0 ))
SZ1=$(status_json); _is=$(sz_is); _b=$(sz_bad "$SZ1" "$_is"); _k=$(sz_kept)
[ $_c = 0 ] && [ -z "$_b" ] && [ "$_k" = 'kept work' ] && [ "$(sz_get "$SZ1" '["disk_mib"]')" -ge 40960 ] && [ "$(sz_get "$SZ1" '["sandbox"]["disk_mib"]')" -gt "$(sz_get "$SZ0" '["sandbox"]["disk_mib"]')" ]
row sizes.default "$(verdict_of $?)" "the same disk with this Mac's sizes ($(( $(sz_get "$SZ1" '["memory_mib"]') / 1024 )) GiB memory for the zone VM, disk $(( $(sz_get "$SZ1" '["disk_mib"]') / 1024 )) GiB), up in ${_s}s: $_is; files from before: $_k${_b:+; not as wanted: $_b}; exit $_c; notes: $(printf '%s' "$SZ1" | json_get "' | '.join(s.get('notes', []))"); the disk takes $(du -m "$WORK/vm-sizes/zone/disk.raw" | cut -f1) MiB on the Mac"
for _i in $(seq 20); do _h=$(https $SB); ok23 "$_h" && break; sleep 1; done
ok23 "$_h"; row sizes.default.net "$(verdict_of $?)" "sandbox reaches https://$ALLOW/ with those sizes: $_h"
# --- what the zone VM takes of the Mac: idle, during work like a large build, and after it. The memory
# is a process of Apple's (com.apple.Virtualization.VirtualMachine): the one that has the zone's disk open
sz_vm_pid() { for _p in $(pgrep -f com.apple.Virtualization.VirtualMachine); do lsof -p "$_p" 2>/dev/null | grep -q 'vm-sizes/zone/disk.raw' && echo "$_p" && return; done; }
SZ_PID=$(sz_vm_pid)
sz_takes() { # MiB: resident, and what the system counts for the process
  _rs=$(ps -o rss= -p "$SZ_PID" 2>/dev/null | tr -dc 0-9); _fp=$(footprint "$SZ_PID" 2>/dev/null | sed -n 's/.*[Ff]ootprint: *\([0-9.]* [KMG]B\).*/\1/p' | head -n 1)
  echo "$(( ${_rs:-0} / 1024 )) MiB resident, footprint ${_fp:-not known}, inside used $(sz_num "free -m | awk '/^Mem:/ { print \$3 }'") and cache $(sz_num "free -m | awk '/^Mem:/ { print \$6 }'") MiB"
}
if [ -n "$SZ_PID" ]; then
  sleep 30; _m0=$(sz_takes); _mb=$(( $(sz_get "$SZ1" '["sandbox"]["memory_mib"]') * 6 / 10 ))
  zn "load $_mb" 600 >/dev/null & _lp=$!
  _pk=0
  while kill -0 $_lp 2>/dev/null; do _v=$(ps -o rss= -p "$SZ_PID" | tr -dc 0-9); [ "${_v:-0}" -gt $_pk ] && _pk=$_v; sleep 1; done
  _m1=$(sz_takes); sleep 60; _m2=$(sz_takes)
  ex zone 'sync; echo 3 > /proc/sys/vm/drop_caches' 60 >/dev/null; sleep 20; _m3=$(sz_takes)
  row sizes.memory INFO "what the zone VM takes of the Mac. Idle: $_m0. Then sandbox filled $_mb MiB of memory and wrote and read a file; most resident: $(( _pk / 1024 )) MiB. At its end: $_m1. A minute later: $_m2. With the caches in the VM dropped: $_m3"
else row sizes.memory INFO "not measured: no process of the Virtualization framework has the zone's disk open"; fi
svm down >/dev/null

SEKIMORE_VM_CONFIG=$SZ_CONFIG
printf '[vm]\ndisk = "20G"\n' > "$SZ_CONFIG"
_r=$(svm up); _c=$?; _p=$(status_json | json_get "len([v for v in s['vms'] if v.get('pid')])")
[ $_c = 1 ] && [[ $_r == *'a disk does not shrink'* ]] && [ "$_p" = 0 ]
row sizes.shrink "$(verdict_of $?)" "a smaller disk is refused and no VM starts: exit $_c, $_r"
svm down >/dev/null

# larger again by the settings, less memory: at the next start, nothing lost
printf '[vm]\nmemory = "3G"\ndisk = "%sG"\nwork = "%sG"\n' $(( $(sz_get "$SZ1" '["disk_mib"]') / 1024 + 10 )) $(( $(sz_get "$SZ1" '["work_mib"]') / 1024 + 6 )) > "$SZ_CONFIG"
_r=$(svm up); _c=$?
SZ2=$(status_json); _is=$(sz_is); _b=$(sz_bad "$SZ2" "$_is"); _k=$(sz_kept)
[ $_c = 0 ] && [ -z "$_b" ] && [ "$_k" = 'kept work' ] && [ "$(sz_get "$SZ2" '["memory_mib"]')" = 3072 ] && [ "$(sz_get "$SZ2" '["work_mib"]')" -gt "$(sz_get "$SZ1" '["work_mib"]')" ]
row sizes.grow "$(verdict_of $?)" "new settings at the next start: $_is; files from before: $_k${_b:+; not as wanted: $_b}; exit $_c${_b:+: $_r}"
svm down >/dev/null || DOWN_FAILED=1
[ "$DOWN_FAILED" = 1 ] || rm -rf "${WORK:?}/vm-sizes"
rm -f "$SZ_CONFIG"
export SEKIMORE_VM_DISKS=$DISKS SEKIMORE_VM_CONFIG=$SZ_WAS
