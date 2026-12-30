#!/bin/bash
# The guest agent of both VMs (crates/guest-agent), built here from its source with Debian's rustc
# alone: no cargo, no crates. Run by the VM's provision.sh with that source next to it.
#   agent.sh build                /usr/local/bin/sekivm-agent
#   agent.sh install [<signing> <api>]   makes it the listener on the control port, from the next boot on;
#                                 in the gw VM the sockets where sekimore-gw takes the stream of
#                                 signatures, and of its API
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
    gateway=${2:+ --signing $2 --api ${3:?the socket of the API}}
    install -d /etc/systemd/system/sekivm-serve.service.d
    cat > /etc/systemd/system/sekivm-serve.service.d/sekivm-agent.conf <<'UNIT'
# sekimore-vm: sekivm-agent.service listens on vsock 1025 and passes requests on to this one
[Service]
RuntimeDirectory=sekivm-control
RuntimeDirectoryMode=0700
ExecStart=
ExecStart=/usr/local/bin/sekivm-cable serve -listen unix:/run/sekivm-control/ctl.sock
TimeoutStopSec=3
UNIT
    cat > /etc/systemd/system/sekivm-agent.service <<UNIT
[Unit]
Description=sekimore-vm: the guest agent (vsock 1025)
Wants=sekivm-serve.service
After=local-fs.target sekivm-serve.service
# the host reaches this VM through it alone: it never stays down
StartLimitIntervalSec=0

[Service]
ExecStart=/usr/local/bin/sekivm-agent --port 1025 --control /run/sekivm-control/ctl.sock$gateway
Restart=always
RestartSec=1
# its sessions are in its cgroup: what of them ignores the TERM is killed then
TimeoutStopSec=3

[Install]
WantedBy=multi-user.target
UNIT
    # Power-off within the 60 s that 'down' gives it. Incus waits 5 minutes for its running
    # operations, and an exec whose client is gone with input unread stays one for good; its units
    # may take 10 minutes. --force: not for operations. The containers have 25 s of their own
    # (boot.host_shutdown_timeout, provision.sh; Docker gives what runs in it 15 s), then Incus kills them
    install -d /etc/systemd/system/incus-startup.service.d /etc/systemd/system/incus.service.d
    cat > /etc/systemd/system/incus-startup.service.d/sekivm-zone.conf <<'UNIT'
[Service]
ExecStop=
ExecStop=-/bin/sh -c 'systemctl -q is-active incus.service || exit 0; exec /usr/libexec/incus/incusd shutdown --force --timeout 30'
TimeoutStopSec=35
UNIT
    cat > /etc/systemd/system/incus.service.d/sekivm-zone.conf <<'UNIT'
[Service]
TimeoutStopSec=5
UNIT
    systemctl daemon-reload
    systemctl enable -q sekivm-agent.service
    ;;
  *) echo "usage: agent.sh build|install [<signing> <api>]" >&2; exit 2 ;;
esac
