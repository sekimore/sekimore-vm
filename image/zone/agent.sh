#!/bin/bash
# The guest agent of both VMs (crates/guest-agent), built here from its source with Debian's rustc
# alone: no cargo, no crates. Run by the VM's provision.sh with that source next to it.
#   agent.sh build                /usr/local/bin/sekivm-agent
#   agent.sh install [<socket>]   makes it the listener on the control port, from the next boot on;
#                                 <socket>: where sekimore-gw takes the stream of signatures (gw VM)
# The control channel's own server moves to a Unix socket; the agent passes its requests on.
set -eu
src=$(cd "$(dirname "$0")" && pwd)/agent
case ${1:-} in
  build)
    out=$(mktemp -d)
    rustc --edition 2021 -O --crate-type rlib --crate-name sekimore_vm_proto \
      --out-dir "$out" "$src/proto/lib.rs"
    # -C panic: a session that fails must not end the others, so the default, unwinding, stays
    rustc --edition 2021 -O --crate-type rlib --crate-name sekimore_vm_guest_agent \
      --out-dir "$out" -L "$out" --extern "sekimore_vm_proto=$out/libsekimore_vm_proto.rlib" "$src/guest-agent/lib.rs"
    rustc --edition 2021 -O -C strip=symbols -L "$out" --crate-name sekivm_agent -o "$out/sekivm-agent" \
      --extern "sekimore_vm_guest_agent=$out/libsekimore_vm_guest_agent.rlib" "$src/guest-agent/main.rs"
    install -m 0755 "$out/sekivm-agent" /usr/local/bin/sekivm-agent
    rm -r "${out:?}"
    ;;
  install)
    signing=${2:+ --signing $2}
    install -d /etc/systemd/system/sekivm-serve.service.d
    cat > /etc/systemd/system/sekivm-serve.service.d/sekivm-agent.conf <<'UNIT'
# sekimore-vm: sekivm-agent.service listens on vsock 1025 and passes requests on to this one
[Service]
RuntimeDirectory=sekivm-control
RuntimeDirectoryMode=0700
ExecStart=
ExecStart=/usr/local/bin/sekivm-cable serve -listen unix:/run/sekivm-control/ctl.sock
UNIT
    cat > /etc/systemd/system/sekivm-agent.service <<UNIT
[Unit]
Description=sekimore-vm: the guest agent (vsock 1025)
Wants=sekivm-serve.service
After=local-fs.target sekivm-serve.service
# the host reaches this VM through it alone: it never stays down
StartLimitIntervalSec=0

[Service]
ExecStart=/usr/local/bin/sekivm-agent --port 1025 --control /run/sekivm-control/ctl.sock$signing
Restart=always
RestartSec=1

[Install]
WantedBy=multi-user.target
UNIT
    systemctl daemon-reload
    systemctl enable -q sekivm-agent.service
    ;;
  *) echo "usage: agent.sh build|install [<socket>]" >&2; exit 2 ;;
esac
