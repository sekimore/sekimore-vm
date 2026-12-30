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
| `crates/proto` | wire formats: the cable's frames, the control channel, sessions in the containers |
| `crates/guest-agent` | in the zone VM: runs `exec` and `shell` in the containers; built there with Debian's `rustc` |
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
sekimore-vm shell sandbox            # a login shell in a container of the zone VM: sandbox or trusted
sekimore-vm exec sandbox -- git log  # one command there, with its stdin, stdout, stderr and exit code
```

Both run as `dev` in `/work`; `--root` makes it the container's root. Nothing of the host's
environment goes in except the terminal's kind.

- What a container writes on your terminal is cleaned: no clipboard, no window title, no links.
  `exec` on a terminal keeps text and colours only.
- `exec --raw`, a pipe and a file get the exact bytes. So does what comes after the pipe:
  `exec ... | less -R`, and `exec` over an `ssh` without a terminal, put them on your terminal
  uncleaned.
- A container can make its prompt look like your own. `shell` says on a line of its own which zone it
  enters, and when it ended.
- `exec` exits with the command's code; 125 is sekimore-vm's own failure.
- A command ends with its client: close the window and it is gone.

### SSH, for VS Code Remote-SSH

```
sekimore-vm ssh-config --sandbox     # once; without --sandbox only trusted
```

Put the `Include` line it prints first in `~/.ssh/config`. Then `ssh sekimore-vm.sandbox`, or in VS
Code *Remote-SSH: Connect to Host...*, `sekimore-vm.sandbox`, folder `/work`.

- **VS Code in sandbox: what runs there, the AI too, can act on this computer through VS Code**
  ([Issue #44](https://github.com/sekimore/sekimore-vm/issues/44)). `ssh`, `shell` and `exec` in a
  terminal do not have this.
- Nothing listens: `ssh` runs `sekimore-vm ssh-proxy`, which starts an `sshd` in the container for
  this connection. The key is for this alone, the host key is checked without a question.
- Forwarding goes from the host into the container only. No agent, no X11, no `-R`.
- After the container or the VM started again, connect again (VS Code: *Reload Window*). After a
  `down`, `sekimore-vm up` first: a connection starts no VM.
- `sekimore-vm ssh-config --remove` deletes the key and the configuration. The `Include` line does
  nothing then.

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
