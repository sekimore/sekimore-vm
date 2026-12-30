#!/usr/bin/env bash
# The gw VM's direct kernel boot on macOS, for accept-gw.sh, which sources this after lib.sh:
# take_boot when the image is built, boot_rows on the running VMs. The rows are boot.ps1's, and
# those of what differs here: vfkit's command line, and the private copies it boots from.
# shellcheck disable=SC2016,SC2086,SC2015,SC2154,SC2319,SC2010,SC2046

# take_boot <folder>: what image/gw/boot.sh left in the VM, checked against the VM's own sha256 and
# pinned by sekimore-vm boot-files; <folder>/../kernel.txt says which kernel. Prints the error.
take_boot() {
  _i=$(prov_ex gw 'cat /var/lib/sekivm/boot/info' 20)
  _re='^RELEASE=([^ ]+) ROOT=([^ ]+) KERNEL=([^ ]+) INITRD=([^ ]+) BASE=([^ ]+)$'
  [[ $_i =~ $_re ]] || { echo "info: $_i"; return; }
  _rel=${BASH_REMATCH[1]} _root=${BASH_REMATCH[2]} _ks=${BASH_REMATCH[3]} _rs=${BASH_REMATCH[4]} _base=${BASH_REMATCH[5]}
  mkdir -p "$1"
  for _f in vmlinuz initrd.img; do
    "$PY" "$CTL" "$PROV/gw.sock" 120 "cat /var/lib/sekivm/boot/$_f" > "$1/$_f" 2> "$1.err" || { echo "$_f: $(tail_of "$1.err")"; return; }
  done
  rm -f "$1.err"
  _o=$("$SVM" boot-files "$1" --release "$_rel" --root "$_root" --kernel-sha256 "$_ks" --initrd-sha256 "$_rs" 2>&1) || { echo "$_o"; return; }
  prov_ex gw 'rm -rf /var/lib/sekivm/boot' 20 >/dev/null
  _s=; [ "$_rel" = "$_base" ] && _s=', the same'
  echo "the image has Debian's current kernel, $_rel; the base image came with $_base$_s" > "$1/../kernel.txt"
}

# the private copies of kernels and initrds in exe/
boot_copies() { ls -A "$VMHOME/exe" 2>/dev/null | grep -E -- '-(vmlinuz|initrd\.img)$' | tr '\n' ' ' | sed 's/ $//'; }

# how the gw VM was booted, by the status and by the guest: "direct <kernel>", "uefi <kernel>", or
# what does not fit
boot_how() {
  _b=$(vm_get gw boot); _k=$(vm_get gw kernel)
  [ -n "$_b" ] || { echo 'no boot in the status'; return; }
  _o=$(ex gw 'uname -r; cat /proc/cmdline; ls /usr/lib/modules/$(uname -r)/modules.dep') || { echo "guest: $(echo "$_o" | oneline)"; return; }
  _u=$(echo "$_o" | sed -n 1p); _cl=$(echo "$_o" | sed -n 2p)
  _m=uefi; case " $_cl " in *' sekivm.boot=direct '*) _m=direct ;; esac
  [ "$_m" = "$_b" ] || { echo "status says $_b, the guest's command line: $_cl"; return; }
  [ "$_b" = uefi ] || [ "$_k" = "$_u" ] || { echo "status says kernel $_k, the guest $_u"; return; }
  echo "$_b $_u"
}
is_boot() { [[ $2 == "$1 "* && $2 != *' '*' '* ]]; }   # is_boot direct|uefi <boot_how's line>

# when a process started, in seconds with a fraction (ps gives whole ones): libproc's proc_bsdinfo
started_at() {
  "$PY" -c 'import ctypes, struct, sys
b = ctypes.create_string_buffer(136)
if ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidinfo(int(sys.argv[1]), 3, ctypes.c_uint64(0), b, 136) != 136: sys.exit(1)
s, u = struct.unpack_from("QQ", b, 120)
print("%d.%06d" % (s, u))' "$1"
}
# where the gw VM's last boot spent its time, in seconds from the start of vfkit's process: the
# kernel runs, systemd, sekimore-gw ready, sandbox's forwarder. Nothing while one is still missing
boot_parts() {
  _s=$(started_at "$(vm_get gw pid)") || return
  _a=$(now)
  _o=$(ex gw 'cut -d" " -f1 /proc/uptime; systemctl show -p UserspaceTimestampMonotonic --value; systemctl show -p ActiveEnterTimestampMonotonic --value sekimore-gw.service; systemctl show -p ActiveEnterTimestampMonotonic --value sekivm-fwd@a.service')
  _z=$(now)
  echo $_o | awk -v s="$_s" -v a="$_a" -v z="$_z" 'NF == 4 && $3 > 0 && $4 > 0 { k = (a + z) / 2 - s - $1; printf "%.3f %.3f %.3f %.3f\n", k, k + $2 / 1e6, k + $3 / 1e6, k + $4 / 1e6 }'
}

boot_rows() {
  _dir=$DISKS/gw/boot; _json=$_dir/boot.json; _okf=$DISKS/gw/provisioned.ok
  _how=$(boot_how)
  is_boot direct "$_how"; _c=$?
  row gw.boot "$(verdict_of $_c)" "the gw VM booted the image's kernel directly, by the status and by the guest's own command line and uname, with that kernel's modules on its disk: $_how"
  [ $_c = 0 ] || { row gw.boot.rows FAIL 'the other rows of the direct boot did not run'; return; }

  # vfkit takes kernel, initrd and command line in one option, split at commas; the command line has
  # spaces. All of it must arrive, and nothing else
  _want="console=hvc0 root=PARTUUID=$(pin_get "$_json" 'p["root_partuuid"]') ro panic=-1 loglevel=7 systemd.log_level=info sekivm.boot=direct"
  _got=$(ex gw 'cat /proc/cmdline')
  [ "$_got" = "$_want" ]; row gw.boot.cmdline "$(verdict_of $?)" "the guest's /proc/cmdline is the whole command line vfkit was given, spaces and all: '$_got' (want '$_want')"

  # Windows holds the image's two files open. Here vfkit boots from copies made while hashing them
  row gw.boot.held INFO "not on macOS: nothing holds the image's files there; what boots is a private copy (gw.boot.copies), and the next start checks the files again (gw.boot.mismatch)"
  _pid=$(vm_get gw pid); _cmd=$(ps -ww -o command= -p "$_pid"); _odd=; _n=0
  for _f in $(boot_copies); do
    _n=$((_n + 1)); _p=$VMHOME/exe/$_f
    case $_f in *vmlinuz) _k=kernel ;; *) _k=initrd ;; esac
    case $_cmd in *"$_k=$_p,"*) ;; *) _odd="$_odd $_f is not vfkit's $_k;" ;; esac
    [ "$(sha256 "$_p")" = "$(pin_get "$_json" "p['$_k']['sha256']")" ] || _odd="$_odd $_f: not the pinned sha256;"
    _m=$(stat -f '%Lp %Su' "$_p"); [ "$_m" = "600 $ME" ] || _odd="$_odd $_f: $_m;"
  done
  _m=$(stat -f '%Lp %Su' "$VMHOME/exe"); [ "$_m" = "700 $ME" ] || _odd="$_odd exe/: $_m;"
  [ -z "$_odd" ] && [ $_n = 2 ]
  row gw.boot.copies "$(verdict_of $?)" "vfkit booted from copies with the pinned sha256, this user's only, in exe/ (700); there are those of the running VM and no others: $(boot_copies)${_odd:+;$_odd}"

  # From here a stop half-way leaves the image changed: the next run then builds it again.
  mv "$_okf" "$_okf.off"
  cp "$_json" "$_dir/good.json"

  # another hash: refused before the running VM is stopped
  "$PY" -c 'import json, sys; p = json.load(open(sys.argv[1])); p["kernel"]["sha256"] = "0" * 8 + p["kernel"]["sha256"][8:]; json.dump(p, open(sys.argv[1], "w"))' "$_json"
  _r=$(svm restart gw); _c=$?
  cp "$_dir/good.json" "$_json"
  _u=$(ex gw 'echo alive'); _now=$(vm_get gw pid)
  [ $_c != 0 ] && [[ $_r =~ vmlinuz:\ sha256\ [0-9a-f]{64},\ want\ 0{8} ]] && [ "$_now" = "$_pid" ] && [ "$_u" = alive ]
  row gw.boot.mismatch "$(verdict_of $?)" "a kernel that is not the pinned one: restart gw exits $_c ($(echo "$_r" | oneline)); the running VM stays (pid $_pid, now $_now, $_u)"

  # copies that cannot be made (a full disk; here a folder that takes no file): the same
  chmod 500 "$VMHOME/exe"
  _r=$(svm restart gw); _c=$?
  chmod 700 "$VMHOME/exe"
  _u=$(ex gw 'echo alive'); _now=$(vm_get gw pid); _n=$(boot_copies | wc -w | tr -d ' ')
  [ $_c != 0 ] && [[ $_r == *exe/gw-*-vmlinuz* ]] && [ "$_now" = "$_pid" ] && [ "$_u" = alive ] && [ "$_n" = 2 ]
  row gw.boot.no-copy "$(verdict_of $?)" "the kernel cannot be copied: restart gw exits $_c ($(echo "$_r" | oneline)); the running VM stays (pid $_pid, now $_now, $_u), with its $_n copies"

  # both ways to boot, in turn: the times, and that a disk without boot.json still boots
  _odd=; : > "$R/boot-parts.txt"
  for _i in $(seq "$RESTART_ROUNDS"); do
    for _m in uefi direct; do
      if [ $_m = uefi ]; then rm -f "$_json"; else cp "$_dir/good.json" "$_json"; fi
      if _r=$(svm restart gw); then _h=$(boot_how); else _h="restart: $(echo "$_r" | oneline)"; fi
      is_boot $_m "$_h" || { _odd="$_odd $_m $_i: $_h;"; continue; }
      # sekimore-gw and the forwarder may still be starting
      _q=; for _j in $(seq 20); do _q=$(boot_parts); [ -n "$_q" ] && break; sleep 0.5; done
      if [ -n "$_q" ]; then echo "$_m $_q" >> "$R/boot-parts.txt"; else _odd="$_odd $_m $_i: no times;"; fi
    done
  done
  _h=$(https $SB)
  [ -z "$_odd" ] && ok23 "$_h"
  row gw.boot.uefi "$(verdict_of $?)" "without boot.json the gw VM boots with UEFI and says so, and with it directly again, $RESTART_ROUNDS times each; then sandbox: $_h${_odd:+;$_odd}"
  for _m in uefi direct; do
    _n=$(grep -c "^$_m " "$R/boot-parts.txt")
    [ "$_n" -gt 0 ] || { row gw.boot.time.$_m FAIL 'no round measured'; continue; }
    col() { calc "$(median $(awk -v m="$_m" -v c="$1" '$1 == m { print $c }' "$R/boot-parts.txt"))" 2; }
    row gw.boot.time.$_m INFO "medians of $_n, seconds after vfkit started: the kernel runs $(col 2), systemd $(col 3), sekimore-gw is ready $(col 4), the forwarder of sandbox's wire runs $(col 5)"
  done

  # The kernel's modules gone from the disk. A unit puts them back at the next boot that gets as far
  # as systemd: the UEFI one below.
  _unit='[Unit]\nDefaultDependencies=no\nAfter=systemd-remount-fs.service\nBefore=systemd-modules-load.service systemd-udevd.service\nConditionPathExists=/usr/lib/modules.away\n[Service]\nType=oneshot\nExecStart=/bin/mv /usr/lib/modules.away /usr/lib/modules\n[Install]\nWantedBy=sysinit.target\n'
  _o=$(ex gw "printf '$_unit' > /etc/systemd/system/sekivm-accept-modules.service && systemctl enable sekivm-accept-modules.service && mv /usr/lib/modules /usr/lib/modules.away && sync && echo moved")
  case $_o in *moved) ;; *) row gw.boot.no-modules FAIL "could not move the modules away: $(echo "$_o" | oneline)"; return ;; esac
  # vfkit empties the console's file at each start; so a line found later is this boot's
  _com=$VMHOME/log/gw-com1.log; _said='sekivm: this disk has no modules'
  _old=$(grep -c "$_said" "$_com")
  _t=$(now)
  _r=$(svm restart gw); _c=$?
  _secs=$(calc "$(now) - $_t")
  _con=$(grep -m 1 "$_said" "$_com" | tr -d '\r')
  _left=$(boot_copies)
  rm -f "$_json"
  if _r2=$(svm up); then _h=$(boot_how); else _h="up: $(echo "$_r2" | oneline)"; fi
  _b=$(ex gw 'systemctl disable sekivm-accept-modules.service; rm -f /etc/systemd/system/sekivm-accept-modules.service; [ -e /usr/lib/modules.away ] && echo away || echo back; sync' | tail -n 1)
  cp "$_dir/good.json" "$_json"
  if _r2=$(svm restart gw); then _h3=$(boot_how); else _h3="restart: $(echo "$_r2" | oneline)"; fi
  _ok=1
  [ $_c != 0 ] && [[ $_r == *'exited with '*'direct boot of kernel'* ]] && holds "$_secs < 30" && [ "$_old" = 0 ] && [ -n "$_con" ] \
    && [ -z "$_left" ] && is_boot uefi "$_h" && is_boot direct "$_h3" && _ok=0
  row gw.boot.no-modules "$(verdict_of $_ok)" "a disk without the kernel's modules: restart gw fails after ${_secs}s, not at a timeout: $(echo "$_r" | oneline); the console: ${_con:-nothing}; copies left in exe/: ${_left:-none}; with the modules back: $_h, then $_h3"
  rm -f "$_dir/good.json"
  [ $_ok = 0 ] && [ "$_b" = back ] && mv "$_okf.off" "$_okf"
}
