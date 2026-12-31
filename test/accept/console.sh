#!/usr/bin/env bash
# The bound of a VM's console on the Mac's disk (Issue #160), for accept.sh and accept-gw.sh, which
# source this after lib.sh: console_rows on the running VMs. The rows are console.ps1's.
# shellcheck disable=SC2154

# con_sizes <vm>: the bytes of its three files, each and together
con_sizes() {
  _n=$VMHOME/log/$1-com1; _sum=0; _each=
  for _x in '' -old -new; do
    _b=$(stat -f %z "$_n$_x.log" 2>/dev/null || echo 0); _each="$_each $_b"; _sum=$((_sum + _b))
  done
  echo "$_sum$_each"
}
# con_cpu <pid>...: CPU seconds they have used
con_cpu() { for _p in "$@"; do ps -o time= -p "$_p" 2>/dev/null; done | awk -F: '{ s = 0; for (i = 1; i <= NF; i++) s = s * 60 + $i; t += s } END { printf "%.2f", t }'; }

# The zone VM writes on its console without end: the files stay small, the VM answers, the start of
# its boot stays, and what it says afterwards is on the disk within a second or so.
# It writes to hvc0, the port vfkit's virtio-serial is: /dev/console is the kernel's last console=,
# and the zone VM's is tty0 (zones.console shows which). Its names are local: the scripts that
# source this keep theirs (_mark, _s, _t ...) across the call
console_rows() {
  local _log _new _v _g _n0 _start _o _c0 _w0 _t0 _dt _cg _cv _t _a _ans _s _mark _says _res
  _log=$VMHOME/log/zone-com1.log; _new=$VMHOME/log/zone-com1-new.log
  _v=$(status_json | json_get "[v for v in s['vms'] if v['name'] == 'zone'][0].get('pid')")
  _g=$(ps -o ppid= -p "$_v" 2>/dev/null | tr -d ' ')
  # what is there before the writer starts, up to 4 KiB: it may be fewer than a few lines
  _n0=$(wc -c < "$_log" | tr -d ' '); [ "${_n0:-0}" -le 4096 ] || _n0=4096
  _start=$(head -c "${_n0:-0}" "$_log" | shasum -a 256)
  _o=$(ex zone "systemd-run --quiet --collect --unit=accept-console sh -c 'exec yes \"a console without end\" > /dev/hvc0' && echo started")
  [ "$_o" = started ] || { row console.bound FAIL "could not start the writer: $(echo "$_o" | oneline)"; return; }
  _c0=$(con_cpu "$_g"); _w0=$(con_cpu "$_v"); _t0=$(now)
  sleep 20
  _dt=$(calc "$(now) - $_t0"); _cg=$(calc "($(con_cpu "$_g") - $_c0) / $_dt * 100"); _cv=$(calc "($(con_cpu "$_v") - $_w0) / $_dt * 100")
  _t=$(now); _a=$(ex zone 'systemctl is-active accept-console; echo answers' 15 | oneline); _ans=$(calc "$(now) - $_t")
  _s=$(con_sizes zone)
  _mark="accept-console-$$-end"
  _o=$(ex zone "systemctl stop accept-console; { echo; echo $_mark; } > /dev/hvc0" 30)
  _t=$(now); _says=no
  while holds "$(now) - $_t < 5"; do
    if grep -q "$_mark" "$_log" "$_new" 2>/dev/null; then _says=$(calc "$(now) - $_t"); break; fi
    sleep 0.1
  done
  _res=FAIL
  if [ "${_s%% *}" -le 5300000 ] && [ "${_s%% *}" -gt 1000000 ] && [[ $_a == active*answers ]] \
    && [ "${_n0:-0}" -gt 0 ] && [ "$(head -c "$_n0" "$_log" | shasum -a 256)" = "$_start" ] && [ "$_says" != no ] && holds "$_says < 1.5"; then _res=PASS; fi
  row console.bound $_res "the zone VM writes on its console without end for ${_dt}s: its files have ${_s%% *} bytes (each:${_s#* }), at most 5 MiB; it answers in ${_ans}s ($_a); the start of the boot stays; a line after it is on the disk after ${_says}s (no: not within 5s); CPU: the guard that reads ${_cg}%, vfkit ${_cv}%"
}
