# sekimore-vm

Running the [sekimore-gw](https://github.com/Amakata/sekimore-gw) gateway and the dev
environments it guards in lightweight VMs instead of containers.

Work in progress. Spikes:

- [spike/wiring](spike/wiring/) — one gateway per wire, emulated with containers on Linux
- [spike/vz-wiring](spike/vz-wiring/) — the same wiring in vz VMs on an Apple-silicon Mac (Issue #3)
- [spike/win-cable](spike/win-cable/) — two OpenVMM VMs on Windows wired by a cable over vsock, no admin rights (Issue #2)
- [spike/linux-host](spike/linux-host/) — the gw VM and a zone VM on a Linux host as a normal user; the choice of VMM (Issue #39)

License: Apache-2.0
