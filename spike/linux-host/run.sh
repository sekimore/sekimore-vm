#!/bin/sh
# spike/linux-host (Issue #39): the gw VM and one zone VM on Linux, as a normal user. See README.
#   ./run.sh                 cloud-hypervisor (needs /dev/kvm)
#   VMM=qemu ./run.sh        QEMU (KVM if usable, else TCG)
here=$(cd "$(dirname "$0")" && pwd)
command -v python3 >/dev/null || { echo "python3 is needed" >&2; exit 1; }
exec python3 "$here/kit.py" run "$@"
