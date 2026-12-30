# sekimore-vm

Running the [sekimore-gw](https://github.com/Amakata/sekimore-gw) gateway and the dev
environments it guards in lightweight VMs instead of containers.

Work in progress.

## Layout

| Path | What |
|---|---|
| `crates/cli` | `sekimore-vm`: the CLI and the daemon (`sekimore-vm daemon`), one binary |
| `crates/service` | the daemon: owns the VMs and the relays, REST API on a per-user AF_UNIX socket |
| `crates/api` | REST types (serde), shared with other clients |
| `crates/vmm` | the VMM trait, the OpenVMM adapter (Windows), a stub elsewhere, the pin check |
| `crates/proto` | wire formats: the cable's frames, the control channel |
| `crates/sync` | two-way sync of a host folder with a folder in the VM: the host's half and the guest's (`sekimore-sync-agent`), over any byte stream; not joined to the daemon yet |
| `third_party/openvmm` | the pinned OpenVMM fork build (commit and sha256) |
| `third_party/sekimore-gw` | the pinned sekimore-gw source the gw VM image is built from |
| `image/` | the guest images' second provisioning stage: `gw` (sekimore-gw as a .deb and systemd service, no Docker), `zone` |
| `test/accept` | acceptance on a real machine ([README](test/accept/README.md)) |
| `spike/` | frozen evidence; its Go code is the specification the crates port |

```
sekimore-vm up        # start the daemon if needed, boot the gw VM and the zone VM, link wires a and b
sekimore-vm status    # one line per VM and per wire (-v for details, --json)
sekimore-vm down      # power off, stop the relays, remove the sockets; disks stay
sekimore-vm restart gw    # boot the gw VM again; the zone VM and the wires stay up
sekimore-vm gw-config     # print the gw VM's gateway.yml: one sekimore-gw tenant per wire
```

Checks on Linux:

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Spikes

- [spike/wiring](spike/wiring/) — one gateway per wire, emulated with containers on Linux
- [spike/vz-wiring](spike/vz-wiring/) — the same wiring in vz VMs on an Apple-silicon Mac (Issue #3)
- [spike/win-cable](spike/win-cable/) — two OpenVMM VMs on Windows wired by a cable over vsock, no admin rights (Issue #2)
- [spike/ux](spike/ux/) — the journeys and a CLI mock for one `sekimore` command over three products: sekimore-desk, sekimore-vm and sekimore-gw (Issue #18)

License: Apache-2.0
