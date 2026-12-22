# sekimore-vm

Running the [sekimore-gw](https://github.com/Amakata/sekimore-gw) gateway and the dev
environments it guards in lightweight VMs instead of containers.

Work in progress. Spikes:

- [spike/wiring](spike/wiring/) — one gateway per wire, emulated with containers on Linux
- [spike/vz-wiring](spike/vz-wiring/) — the same wiring in vz VMs on an Apple-silicon Mac (Issue #3)
- [spike/records](spike/records/) — record logs shipped to the gw VM (Issue #40)
- [spike/image-cache](spike/image-cache/) — a shared image cache in the gw VM (Issue #40)

License: Apache-2.0
