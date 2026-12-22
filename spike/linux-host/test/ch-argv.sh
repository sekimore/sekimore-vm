#!/bin/bash
# cloud-hypervisor's own parser on the kit's command lines, without KVM: it parses every option
# before it opens /dev/kvm, so a line that gets as far as "no supported hypervisor" parsed.
#   CH=<cloud-hypervisor binary> bash test/ch-argv.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
CH=${CH:?CH=<cloud-hypervisor binary>}
fails=0
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
touch "$tmp/Image" "$tmp/boot.cpio"
check() {   # check <name> <expect: parsed|refused> argv...  (or argv as JSON on stdin with "-")
  n=$1; want=$2; shift 2
  if [ "$1" = - ]; then
    out=$(python3 -c 'import json,subprocess,sys; r=subprocess.run(json.load(sys.stdin),capture_output=True,text=True); print(r.stdout+r.stderr)' 2>&1)
  else
    out=$("$@" 2>&1)
  fi
  if echo "$out" | grep -q 'no supported hypervisor\|Failed to open hypervisor interface'; then got=parsed; else got=refused; fi
  if [ "$got" = "$want" ]; then echo "ok    $n ($got)"; else echo "FAIL  $n: $got: $(echo "$out" | tail -n 3 | tr '\n' ' ')"; fails=$((fails + 1)); fi
}
for vm in gw app-a; do
  python3 "$kit/kit.py" argv --vmm ch --work "$tmp/w" --image "$tmp" --ch "$CH" "$vm" > "$tmp/argv.json"
  check "kit.py argv $vm" parsed - < "$tmp/argv.json"
done
check "restore line" parsed "$CH" --api-socket "path=$tmp/x.api" --restore "source_url=file://$tmp/snap,resume=true"
check "the parser does refuse (a bad --disk option)" refused "$CH" --kernel "$tmp/Image" --memory size=128M --disk path=/x,bogus=1
python3 -c "
import json, sys; sys.path.insert(0, '$kit/../vz-wiring'); import image
print(json.dumps(image.builder_argv('cloud-hypervisor:$CH', '$tmp', 4, 4096, '$tmp/s.log')))" > "$tmp/argv.json"
check "the builder VM's line (image.py)" parsed - < "$tmp/argv.json"
echo "ch argv: $fails failed"
[ $fails = 0 ]
