# openvmm (Windows)

`pin.json` fixes the OpenVMM build the runtime starts: the fork's commit and the sha256 of its
`openvmm.exe` per target. `sekimore-vm up` hashes the file it is about to start and refuses on a
mismatch or when the target has no pin. The file stays open, without write or delete sharing,
until the VMs are down, so it cannot be swapped between the check and the start.

- Source: the `sekimore/openvmm` fork (upstream OpenVMM plus our patches, MIT).
- Build: the fork's CI artifact named in `ci_artifact`; `COMMIT.txt` in it names the commit.
- To move the pin: change `commit` and `sha256` together, measured from the artifact of that commit.
