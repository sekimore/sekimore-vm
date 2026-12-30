#!/usr/bin/env bash
# The gw VM's direct kernel boot on macOS, for accept-gw.sh, which sources this after lib.sh:
# take_boot when the image is built, boot_how on the running VM.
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
