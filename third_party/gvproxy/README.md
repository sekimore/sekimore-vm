# gvproxy (macOS)

`pin.json` fixes the gvproxy binary the runtime starts for the gw VM's WAN (a user-mode NAT; the
VM's NIC is a vfkit `virtio-net` on gvproxy's unixgram socket).

- Source: [containers/gvisor-tap-vsock](https://github.com/containers/gvisor-tap-vsock)
  (Apache-2.0), the release in `tag`. `gvproxy-darwin` is a universal binary, so both macOS
  targets name the same file and sha256 (the release's `sha256sums`).
- The daemon refuses a gvproxy whose sha256 is not the pinned one (`SEKIMORE_VM_GVPROXY` names
  the file; the default is `bin/gvproxy` under the home folder).
- The configuration the daemon writes was checked against v0.9.1's `cmd/gvproxy/config.go`
  (spike/vz-wiring `kit.py gvproxy-config`). Moving the pin means checking it again.
- An app that ships sekimore-vm and signs gvproxy again lists the new sha256 beside the binary
  (`crates/vmm/src/packaged.rs`); the pinned one stays accepted.
