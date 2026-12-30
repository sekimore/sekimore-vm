# sekimore-gw (the gw VM's gateway)

`pin.json` fixes the sekimore-gw source the gw VM image is built from (`image/gw/provision.sh`):
the commit, and the sha256 of GitHub's source archive of that commit. The provisioning boot
downloads the archive, refuses it on a mismatch, builds the `.deb` with the package's own
`packaging/deb/build.sh` and Debian 13's cargo, and installs it.

- Source: [sekimore/sekimore-gw](https://github.com/sekimore/sekimore-gw) (Apache-2.0).
- To move the pin: change `commit`, `tarball_url` and `tarball_sha256` together
  (`curl -fsSL <tarball_url> | sha256sum`). `accept-gw.ps1` provisions the gw disk again when the
  pin changes.
