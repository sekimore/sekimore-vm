# shellcheck shell=bash
# The zone VM's sizes, sourced by accept-gw.sh after its last `down`: sizes.ps1's rows on macOS, on a
# copy of the disks (a disk does not shrink, and the other rows want the small one). Leaves nothing.
# shellcheck disable=SC2154,SC2016,SC2086,SC2319,SC2034

SZ_CONFIG=$WORK/sizes.toml
SZ_ROUNDS=2
SZ_WAS=$SEKIMORE_VM_CONFIG
# sz_set <settings>: in place of the host config, through the CLI
sz_set() { printf '%s' "$1" > "$SZ_CONFIG"; "$SVM" config --import "$SZ_CONFIG" || echo "== config --import of the sizes failed"; }
sz_set "$(cat "$HERE/small.toml")"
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
# sz_kept: the two files of sizes.given after a change: "kept", or in words whether they are LOST, or were
# never written, so that nothing is known; or that nobody could look
SZ_WRITTEN=no
sz_files() { ex zone 'incus exec sandbox -- cat /root/sizes /work/sizes-mark' 40 | tr '\n' ' ' | sed 's/ $//'; }
sz_kept() {
  [ $SZ_WRITTEN = yes ] || { echo "NOT WRITTEN before, so nothing is known about files"; return; }
  _f=$(sz_files)
  case $_f in 'kept work') echo kept ;; 'cat: /'*'No such file'*) echo "LOST: $_f" ;; *) echo "could not be read: $_f" ;; esac
}
# sz_notes <status JSON>: those on sizes; one on the space this Mac has left is not a fault
sz_notes() { printf '%s' "$1" | json_get "' | '.join(n for n in s.get('notes', []) if 'has only' not in n)"; }
# sz_want <disk MiB> <memory MiB>: the parts that the README promises of them: work, sandbox's and
# trusted's disk, sandbox's and trusted's memory. Worked out here, not asked of the program
sz_want() {
  "$PY" -c 'import sys
d, m = int(sys.argv[1]), int(sys.argv[2])
rest = d - max(8192, 6144 + d // 50) - 3 * 4096
t = min(rest // 9, 12288); w = (rest - t) * 3 // 8
left = m - (192 + m // 48 + 640) - 512 - 768
tm = min(left // 16, 4096 - 768)
print(4096 + w, 4096 + rest - t - w, 4096 + t, 512 + left - tm, 768 + tm)' "$1" "$2"
}
# sz_parts <status JSON>: the same, as the status has them
sz_parts() { echo "$(sz_get "$1" '["work_mib"]') $(sz_get "$1" '["sandbox"]["disk_mib"]') $(sz_get "$1" '["trusted"]["disk_mib"]') $(sz_get "$1" '["sandbox"]["memory_mib"]') $(sz_get "$1" '["trusted"]["memory_mib"]')"; }
# this Mac's defaults: memory and disk (MiB). Free is with what the disk takes already
sz_defaults() {
  _m=$(( ($(sysctl -n hw.memsize) + 1073741823) / 1073741824 )); if [ $_m -lt 24 ]; then _m=$(( _m * 3 / 8 )); else _m=$(( _m / 2 )); fi
  [ $_m -le 32 ] || _m=32
  read -r _all _free < <(df -m "$WORK" | awk 'NR == 2 { print $2, $4 }')
  _free=$(( _free + $(du -m "$WORK/vm-sizes/zone/disk.raw" | cut -f1) ))
  _dd=$(( _all * 2 / 5 )); [ $_dd -le $(( _free / 2 )) ] || _dd=$(( _free / 2 ))
  _dd=$(( _dd / 1024 )); [ $_dd -le 160 ] || _dd=160; [ $_dd -ge 20 ] || _dd=20
  echo $(( _m * 1024 )) $(( _dd * 1024 ))
}
sz_get() { printf '%s' "$1" | json_get "s['sizes']$2"; }

# the end of a text of at most <n> characters, in one line without control characters. From a whole
# word on: half an address would not be masked
sz_cut() { LC_ALL=C sed "s/$(printf '\033')\\[[0-9;?]*[A-Za-z]//g" | LC_ALL=C tr -cs '\040-\176' ' ' | awk -v n="$1" '{ if (length($0) > n) { $0 = substr($0, length($0) - n + 1); sub(/^[^ ]* */, ""); $0 = "... " $0 } print }'; }
# sz_up: up. _r what it said, _c its exit code, SZ_SAID that code and, of one that failed, what is
# needed to know why (the next start writes the VMs' logs anew)
sz_up() {
  _n0=$(awk 'END { print NR }' "$VMHOME/log/daemon.log" 2>/dev/null); _t1=$(date +%s)
  _r=$(svm up); _c=$?; SZ_SECS=$(( $(date +%s) - _t1 )); SZ_SAID="exit $_c"
  [ $_c = 0 ] && return
  SZ_SAID="$SZ_SAID after ${SZ_SECS}s: $(printf '%s' "$_r" | sz_cut 600); the zone VM $(ex zone true 10 >/dev/null && echo answers || echo does not answer); daemon.log since: $(tail -n +$(( ${_n0:-0} + 1 )) "$VMHOME/log/daemon.log" 2>/dev/null | sz_cut 900)"
  for _v in zone gw; do SZ_SAID="$SZ_SAID; $_v console: $(tail -n 12 "$VMHOME/log/$_v-com1.log" 2>/dev/null | sz_cut 900)"; done
}

rm -rf "${WORK:?}/vm-sizes"
cp -Rc "$DISKS" "$WORK/vm-sizes" 2>/dev/null || cp -R "$DISKS" "$WORK/vm-sizes" || die "no copy of the disks"
export SEKIMORE_VM_DISKS=$WORK/vm-sizes
sz_up
ex zone 'incus exec sandbox -- sh -c "echo kept > /root/sizes; echo work > /work/sizes-mark"' 40 >/dev/null
SZ0=$(status_json); _is=$(sz_is); _b=$(sz_bad "$SZ0" "$_is"); _f=$(sz_files); [ "$_f" = 'kept work' ] && SZ_WRITTEN=yes
[ $_c = 0 ] && [ -z "$_b" ] && [ $SZ_WRITTEN = yes ]; row sizes.given "$(verdict_of $?)" "the sizes of small.toml: $_is${_b:+; not as wanted: $_b}; two files to keep written: $SZ_WRITTEN$([ $SZ_WRITTEN = yes ] || echo " ($_f)"); $SZ_SAID"
svm down >/dev/null

# settings without sizes: the disk stays as it is, memory follows. Then a settings file of before
# that cannot be taken in
sz_set ""
sz_up; _s1=$(status_json); _is=$(sz_is); _b=$(sz_bad "$_s1" "$_is"); _k=$(sz_kept)
_p=$(printf '%s' "$_s1" | json_get '"%s %s %s %s" % (s["sizes"]["disk_mib"], s["sizes"]["work_mib"], s["sizes"]["sandbox"]["disk_mib"], s["sizes"]["trusted"]["disk_mib"])')
read -r _dm _dk < <(sz_defaults)
[ $_c = 0 ] && [ -z "$_b" ] && [ "$_k" = kept ] && [ "$_p" = '20480 4096 4096 4096' ] && [ "$(sz_get "$_s1" '["memory_mib"]')" = "$_dm" ]
row sizes.keep "$(verdict_of $?)" "the sizes gone from the settings: the disk (all, /work, sandbox, trusted) keeps 20480 4096 4096 4096, is $_p; memory by default $_dm, is $(sz_get "$_s1" '["memory_mib"]'); inside: $_is${_b:+; not as wanted: $_b}; files: $_k; $SZ_SAID"
svm down >/dev/null
# its record gone, too: the same, and `up` says what to write
rm -f "$WORK/vm-sizes/zone/sizes.json"
sz_up; _s1=$(status_json); _is=$(sz_is); _b=$(sz_bad "$_s1" "$_is"); _k=$(sz_kept)
_p=$(printf '%s' "$_s1" | json_get '"%s %s %s %s" % (s["sizes"]["disk_mib"], s["sizes"]["work_mib"], s["sizes"]["sandbox"]["disk_mib"], s["sizes"]["trusted"]["disk_mib"])')
[ $_c = 0 ] && [ -z "$_b" ] && [ "$_k" = kept ] && [ "$_p" = '20480 4096 4096 4096' ] && [[ $_r == *'nothing is recorded of the zone VM'*'sekimore-vm config vm.disk 60G'* ]]
row sizes.no-record "$(verdict_of $?)" "no sizes in the settings and no record: the disk keeps 20480 4096 4096 4096, is $_p; inside: $_is${_b:+; not as wanted: $_b}; files: $_k; $SZ_SAID, $(printf '%s\n' "$_r" | grep '^note')"
svm down >/dev/null
printf '[vm]\nmemory = "3G"\nmemry = "3G"\n' > "$WORK/old-settings.toml"
SEKIMORE_VM_CONFIG=$WORK/old-settings.toml
sz_up; _p=$(SEKIMORE_VM_CONFIG=$SZ_WAS svm status --json | json_get "len([v for v in s['vms'] if v.get('pid')])")
_m=$(SEKIMORE_VM_CONFIG=$SZ_WAS svm config vm.memory)
[ $_c = 1 ] && [[ $_r == *'old-settings.toml: line 3: vm.memry: no such key; nothing was moved in'* ]] && [ "$_p" = 0 ] && [ -e "$WORK/old-settings.toml" ] && [[ $_m == *'vm.memory: not set'* ]]
row sizes.old-file "$(verdict_of $?)" "a settings file of before with a wrong line: up exits $_c, VMs running: $_p, the file stays: $([ -e "$WORK/old-settings.toml" ] && echo yes || echo no), vm.memory: $_m; $_r"
rm -f "$WORK/old-settings.toml"; SEKIMORE_VM_CONFIG=$SZ_WAS

# this Mac's defaults, on a disk marked as new, as the image build leaves it
echo '{"new": true, "disk_mib": 20480}' > "$WORK/vm-sizes/zone/sizes.json"
_t0=$(date +%s); sz_up; _s=$(( $(date +%s) - _t0 ))
SZ1=$(status_json); SZ_D=$(sz_get "$SZ1" '["disk_mib"]'); SZ_M=$(sz_get "$SZ1" '["memory_mib"]')
read -r _dm _dk < <(sz_defaults); _w=$(sz_want "$SZ_D" "$_dm"); _p=$(sz_parts "$SZ1")
# the free space moves while this runs: 2 GiB either way, when it is what decides
_dok=no; [ "$SZ_M" = "$_dm" ] && [ $(( SZ_D - _dk )) -le 2048 ] && [ $(( _dk - SZ_D )) -le 2048 ] && _dok=yes
_is=$(sz_is); _b=$(sz_bad "$SZ1" "$_is"); _k=$(sz_kept)
[ $_c = 0 ] && [ -z "$_b" ] && [ "$_k" = kept ] && [ $_dok = yes ] && [ "$_p" = "$_w" ] && [ -z "$(sz_notes "$SZ1")" ]
row sizes.default "$(verdict_of $?)" "the disk as new, with this Mac's sizes ($(( $(sz_get "$SZ1" '["memory_mib"]') / 1024 )) GiB memory for the zone VM, disk $(( $(sz_get "$SZ1" '["disk_mib"]') / 1024 )) GiB), up in ${_s}s: $_is; files from before: $_k${_b:+; not as wanted: $_b}; wanted: memory $_dm, disk $_dk or so, /work, sandbox, trusted (disk), sandbox, trusted (memory) $_w, got $_p; $SZ_SAID; notes: $(printf '%s' "$SZ1" | json_get "' | '.join(s.get('notes', []))"); the disk takes $(du -m "$WORK/vm-sizes/zone/disk.raw" | cut -f1) MiB on the Mac"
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
# both containers at their limits at once: each is stopped by its own, the VM goes on
_h=$(zn full 300); _h2=$(https $SB)
[[ $_h == ok* ]] && ok23 "$_h2"; row sizes.both-full "$(verdict_of $?)" "$_h; sandbox reaches https://$ALLOW/ after it: $_h2"

# two more starts: the same sizes, no note. A failed one is told, and the next is made all the same
_same=yes _p0=$_p _each=
for _i in $(seq "$SZ_ROUNDS"); do
  _dp=$(status_json | json_get "s['daemon']['pid']"); _vz="$(ours) $(vz_pids "$WORK/vm-sizes")"
  svm down >/dev/null; _now=$(left_now "$_dp" $_vz); sz_up; _s1=$(status_json); _p=$(sz_parts "$_s1"); _is=$(sz_is); _b=$(sz_bad "$_s1" "$_is"); _n=$(sz_notes "$_s1")
  if [ $_c = 0 ] && [ "$_p" = "$_p0" ] && [ -z "$_n$_b$_now" ]; then _each="$_each; round $_i: exit 0 after ${SZ_SECS}s"
  else _same=no; _each="$_each; round $_i: $SZ_SAID; sizes $_p; notes: $_n; not as wanted: $_b; still there as down returned: ${_now:-none}"; fi
done
[ $_same = yes ]; row sizes.again "$(verdict_of $?)" "down and up $SZ_ROUNDS times: the same sizes: $_p0$_each"
svm down >/dev/null

sz_set "$(printf '[vm]\ndisk = "20G"\n')"
sz_up; _p=$(status_json | json_get "len([v for v in s['vms'] if v.get('pid')])")
[ $_c = 1 ] && [[ $_r == *'a disk does not shrink'* ]] && [ "$_p" = 0 ]
row sizes.shrink "$(verdict_of $?)" "a smaller disk is refused and no VM starts: exit $_c, $_r"
svm down >/dev/null

# larger again by the settings, less memory: at the next start, nothing lost
sz_set "$(printf '[vm]\nmemory = "3G"\ndisk = "%sG"\nwork = "%sG"\n' $(( $(sz_get "$SZ1" '["disk_mib"]') / 1024 + 10 )) $(( $(sz_get "$SZ1" '["work_mib"]') / 1024 + 6 )))"
sz_up
SZ2=$(status_json); _is=$(sz_is); _b=$(sz_bad "$SZ2" "$_is"); _k=$(sz_kept)
[ $_c = 0 ] && [ -z "$_b" ] && [ "$_k" = kept ] && [ "$(sz_get "$SZ2" '["memory_mib"]')" = 3072 ] && [ "$(sz_get "$SZ2" '["work_mib"]')" -gt "$(sz_get "$SZ1" '["work_mib"]')" ] && [ -z "$(sz_notes "$SZ2")" ]
row sizes.grow "$(verdict_of $?)" "new settings at the next start: $_is; files from before: $_k${_b:+; not as wanted: $_b}; $SZ_SAID; notes: $(sz_notes "$SZ2")"
svm down >/dev/null || DOWN_FAILED=1
[ "$DOWN_FAILED" = 1 ] || rm -rf "${WORK:?}/vm-sizes"
sz_set "$(cat "$HERE/small.toml")"
rm -f "$SZ_CONFIG"
export SEKIMORE_VM_DISKS=$DISKS
