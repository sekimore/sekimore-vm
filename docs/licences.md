# Licences of what the product ships, builds or downloads

Status: survey of 2026-12-22 (Issue #41). This is engineering notes, not legal advice.
Sources are upstream licence files at the URLs given; Debian package licences come from the
`copyright` files of the packages in the image lock.

Project licence: **Apache-2.0** (`LICENSE`).

## Decisions (2026-12-22)

Approved by the project owner (Issue #1):

1. **Prebuilt VM images are published.** They go in each release of a separate public repo in the sekimore org (for example `sekimore/vm-images`), together with their corresponding source (Debian source packages, kernel source). We are then the distributor of the GPL binaries in them. Local assembly from the lock stays as the offline path.
2. **vfkit and gvproxy ship with the app.** vfkit is our patched build (v0.6.4 with `vfkit-suspend.patch` and `vfkit-diskcache.patch`, pinned in `third_party/vfkit/`), signed; gvproxy is the pinned release. Each carries its Apache-2.0 text, upstream NOTICE and Go module notices.
3. **The gateway is redesigned as a standalone service.** It is a generic gateway in the sekimore org that runs on plain Debian and ships as a `.deb` with a systemd service (design issue in this repository). The gw VM image carries it as a Debian package, with no Docker inside. Its licence notices and source go with the VM image releases; it also needs its own notice file and source offer as a package.

Also decided: the trusted zone adds no defenses against AI-written code that the person runs there.

## Words used

| Word | Meaning |
|---|---|
| ship | a file we publish (our repository, our release, our container image) |
| build | the app compiles it on the user's machine from upstream source, plus our patch |
| download | the app fetches the upstream binary or package on the user's machine, from the upstream's own server |

The distributor is whoever hands the bytes to the user. For "download" that is the upstream, so its
obligations stay with the upstream. Ours are then a notice in the app (see "Required actions").

## Table

| Part | Licence (source) | Ship / build / download | Obligations | Fit with Apache-2.0 |
|---|---|---|---|---|
| Incus | Apache-2.0 ([COPYING](https://github.com/lxc/incus/blob/main/COPYING)) | Download: `apt install incus-base` from Debian inside the zone VM (spike: `guest/onevm/zone-setup.sh`) | None while we only run it. If we ship a binary: licence text and NOTICE | Same licence |
| LXC (liblxc, used by Incus) | LGPL-2.1+ for the library and files without a header ([COPYING](https://github.com/lxc/lxc/blob/master/COPYING)); some tools GPL-2 | Download: Debian package, pulled in by Incus | None while Debian is the distributor. Dynamic linking by `incusd` is the normal LGPL case | No issue: separate process and package, we do not link it |
| lxcfs | LGPL-2.1+ ([COPYING](https://github.com/lxc/lxcfs/blob/main/COPYING)) | Download: Debian package, if we use it (not in the spike) | As LXC | No issue |
| vfkit (macOS) | Apache-2.0 ([LICENSE](https://github.com/crc-org/vfkit/blob/main/LICENSE)); it links Code-Hex/vz, MIT ([LICENSE](https://github.com/Code-Hex/vz/blob/master/LICENSE)) | Spike: `brew install vfkit` (download); the three patched builds (suspend, balloon, diskcache; v0.6.4) are built locally from the upstream tarball. Product: decided (2026-12-22): ship our patched, signed build with the app | Shipped: Apache-2.0 text, upstream NOTICE if any, and notices of vfkit's Go modules (generate with `go-licenses` or similar) | Same licence |
| `vfkit-*.patch` (ours) | Derived from vfkit, so Apache-2.0 | Ship (in this repository) | Apache-2.0 section 4(b): modified files must carry a prominent notice. The patch headers say "vfkit v0.6.4 + ...", which is enough for the patch; a built binary needs it in its notices. Best: upstream the patches | Same licence |
| gvproxy (gvisor-tap-vsock v0.9.1) | Apache-2.0 ([LICENSE](https://github.com/containers/gvisor-tap-vsock/blob/main/LICENSE)); its Go modules include gVisor (Apache-2.0) | Spike: download of the release binary, sha256 pinned (`run.sh`). Product: decided (2026-12-22): ship it with the app | Licence text and Go module notices | Same licence |
| OpenVMM (Windows) | MIT, Copyright Microsoft ([LICENSE](https://github.com/microsoft/openvmm/blob/main/LICENSE)); the build also contains Rust crates under Apache-2.0, MIT, MPL-2.0 (unmodified), BSD, Zlib and similar | Spike: the person supplies `openvmm.exe` (upstream CI artifact, commit recorded, hash not pinned). Product: undecided | Download: none for us. If we ship or mirror it (CI artifacts expire, so we will probably have to): MIT notice, plus a notice file of its crates (cargo-about on the pinned commit's `Cargo.lock`) | MIT is compatible |
| OpenVMM fork `sekimore/openvmm` (Windows) | MIT, upstream's `LICENSE` unchanged (Copyright Microsoft). Our patches (vsock save/restore, virtio-balloon with free page reporting, raw-disk discard) are MIT too, under the same notice; the crates as upstream's | **Build and ship**: we build `openvmm.exe` in the fork's GitHub Actions (`.github/workflows/sekimore-windows.yml`) and publish it as the artifact `x64-windows-openvmm-sekimore` of a public repository, so we are its distributor. The spike's `-OpenVmmFork` uses it | Keep upstream's MIT notice with the binary (the artifact carries `LICENSE`), plus a notice file of its crates (cargo-about on the fork commit's `Cargo.lock`, the commit is in the artifact's `COMMIT.txt`). MIT asks no notice per modified file; the fork's history and branch names show what we changed. Best: upstream the patches | MIT is compatible |
| mu_msvm UEFI firmware (Windows) | BSD-2-Clause-Patent ([LICENSE](https://github.com/microsoft/mu_msvm/blob/main/LICENSE)) | Spike: download of the upstream release, hash not pinned | Download: none. If we ship it: keep the notice; reproduce it with the binary | Compatible |
| Linux kernel in the zone and gw VMs | GPL-2.0 with the Linux-syscall-note; some files dual BSD/GPL (Debian copyright file of `linux-image-6.12.117+deb13-arm64`) | Download: Debian's `linux-image` package, in the lock. The spike also boots Debian's genericcloud image (download) | None for us while Debian distributes it. Prebuilt VM images and their kernel are published (decided 2026-12-22): GPL-2.0 source with each release (below) | Not combined with our code: separate programs. Apache-2.0 and GPL-2.0-only must not be linked into one work; we do not |
| Debian packages in the tuned image (179 in the lock: `zone` 152, `builder` 98, overlapping) | Mixed; table below | Download: `mmdebstrap` on the user's machine from `snapshot.debian.org`, every `.deb` checked against the lock's sha256 | We do not distribute them: Debian does, with its source in the same archive. See "What the local assembly means" | Not combined with our code |
| App layer of the zone VM (`/opt/sekimore`, `image/zone/layer.sh`): docker.io, docker-cli, containerd, runc (Apache-2.0), tini (MIT), busybox-static, iptables, procps, apparmor (GPL-2 or later mostly), xz-utils (0BSD, LGPL-2.1+ parts), openssh-client and -server (BSD, `ssh-keygen`, `ssh-add` and `sshd` with `sshd-session` and `sshd-auth` alone), util-linux (GPL-2+, `setpriv` and `flock` alone), ca-certificates (MPL-2.0), and the libraries they need: glibc, libsystemd, libseccomp, libmnl, libproc2 (LGPL-2.1 mostly), libcap (BSD-3-Clause or GPL-2), OpenSSL (Apache-2.0), zlib (Zlib), liblzma (0BSD), libnetfilter-conntrack, libnfnetlink, libnftnl, libxtables (GPL-2) | The packages' `copyright` files | Download: Debian's packages, taken apart inside the zone VM. `patchelf` (GPL-3, a tool; not in the layer) writes another loader and library path into each dynamic program: they are **modified** copies | None while each user's machine makes it. In a published VM image we distribute modified GPL and LGPL binaries: the Debian source packages of `VERSIONS`, and `layer.sh` as what was done to them, belong next to the image. The `copyright` file of each package and the common licence texts are in the layer (`doc/`) | Not combined with our code: separate programs. The libraries stay separate files that the user can replace |
| Docker Compose 5.8.1 and buildx 0.39.1 (`image/zone/layer/plugins.sh`), in the zone's container image and in the app layer | Apache-2.0 ([Compose](https://github.com/docker/compose/blob/main/LICENSE), which has a [NOTICE](https://github.com/docker/compose/blob/main/NOTICE); [buildx](https://github.com/docker/buildx/blob/master/LICENSE)); static Go programs with their modules inside | Download: the binaries of their GitHub releases, by version and SHA-256, unchanged, inside the zone VM when its image is made. From the releases and not from Docker's Debian packages: no further package source and signing key in the image, and the same two files serve both places | None while each user's machine downloads them. In a published VM image: the licence text, Compose's NOTICE and the notices of the Go modules | Same licence |
| Gateway image `sekimore-gw` | Our code Apache-2.0 (`LICENSE` of that repository). Base `debian:trixie-slim` plus Debian packages: squid, ulogd2, iptables, ipset, iproute2, procps, docker-cli, openssh-client, openssl, ca-certificates. Relay: Rust, 246 crates, all permissive (see Rust crates) | **Ship**: we publish the image on `ghcr.io` and the lock pins its digest. The app downloads it from there | We are the distributor of the GPL binaries in this image (squid GPL-2+, iptables, ipset, iproute2, ulogd2 GPL-2, bash and coreutils GPL-3+). Required: licence texts in the image (Debian keeps `/usr/share/doc/*/copyright` in `-slim`; verify), and the source for those packages: a pointer to the pinned `snapshot.debian.org` date is a practical offer, but add a written offer (action 1) | Aggregation of separate programs in one image; Apache-2.0 code stays Apache-2.0 |
| Go forwarder `sekivm-cable` (spike/win-cable; in the guests. The host relay is Rust now, `crates/cable`) | Our code, Apache-2.0. `go.mod` has no `require`: standard library only, BSD-3-Clause ([LICENSE](https://go.dev/LICENSE)) | Ship (source); the app would build or ship the binary. The spike downloads Go 1.25 from `go.dev/dl` to build it | A shipped binary embeds the Go runtime: include Go's BSD-3-Clause notice | Compatible |
| Rust code of ours (`crates/`, Issue #58) | Our code, Apache-2.0; `sekimore-gw-signing` and `sekimore-gw-config` too, from the sekimore-gw repository at a fixed commit. Crates from crates.io (`Cargo.lock`): serde, serde_json, httparse, sha2, rustix, unicode-normalization, toml, base64, getrandom, ed25519-dalek, ring, uds_windows, windows-sys, zeroize, serde_yaml_ng, rusqlite (MIT) with libsqlite3-sys (MIT), which compiles SQLite's amalgamation into the binary (SQLite: public domain, no notice required), on macOS security-framework, and their dependencies: MIT, Apache-2.0 or both, and BSD-3-Clause for ed25519-dalek, curve25519-dalek and subtle, ring (Apache-2.0 AND ISC) and its untrusted (ISC) (some also Unlicense, Unicode-3.0 or LGPL-2.1+ as one choice of several; we take the permissive one) | Ship: the `sekimore-vm` binary, built from this repository | A shipped binary needs a notice file of its crates (cargo-about over `Cargo.lock`) | Compatible |
| The image fetch (`crates/service/src/images`, Issue #240) | ureq and ureq-proto, http, rustls-pki-types, rustls-platform-verifier, log, percent-encoding, utf8-zero, simdutf8, openssl-probe (MIT OR Apache-2.0); rustls and rustls-native-certs (Apache-2.0 OR ISC OR MIT), rustls-webpki (ISC) with ring as its crypto; ruzstd, twox-hash, bytes, schannel on Windows (MIT); webpki-root-certs (CDLA-Permissive-2.0: Mozilla's root certificates, used only beside a `proxy.ca`) | Ship: in the `sekimore-vm` binary | In the notice file of its crates; CDLA-Permissive-2.0 asks for its licence text with the data | Compatible |
| Prebuilt VM images (`ghcr.io/sekimore/vm-images`, Issue #240) | Mixed: the Debian packages of the gw VM, the zone VM, its container image and the app layer, the kernel, sekimore-gw, the guest agent, sekivm-cable, Compose and buildx. `licences.tsv` in each artifact lists them | **Ship**: built by `sekimore/sekimore-images`, fetched by digest | We distribute the GPL and LGPL binaries: the artifact `<version>-<arch>-source` beside each holds their corresponding source (Debian source packages by exact version, the sekimore-vm and sekimore-gw sources, with `image/zone/layer.sh` for the modified app layer) | Aggregation of separate programs |
| Python tooling (host and guest scripts) | Standard library only; PyYAML (MIT) in one test | Uses the system `python3` | None | Compatible |
| Container images pulled in checks (`alpine`, `nginx:alpine`) | Mixed (MIT, BSD, GPL-2 for busybox, musl MIT) | Download at check time only, not part of the product | None | n/a |

## Debian packages in the tuned image

Lock: `spike/vz-wiring/image/lock.json` (suite trixie, arm64, snapshot 20261215T000000Z). A scan of the
`copyright` files of the 179 packages found a GPL, LGPL, MPL or Artistic licence named in 146 of them. That
number overstates it: Debian lists every licence of every file, build scripts included. By main licence:

| Group | Packages (main licence) |
|---|---|
| Strong copyleft, GPL | bash, coreutils, tar, grep, sed, findutils, diffutils, gzip, mawk, e2fsprogs, util-linux (mixed), iproute2, iptables, kmod, socat (GPL-2 with OpenSSL exception), procps, sudo (ISC with GPL-2+ parts), runit-helper, dbus (GPL-2+ or AFL-2.1), perl-base (GPL-1+ or Artistic), systemd (LGPL-2.1+ mostly, GPL-2+ parts), the kernel, busybox-static (GPL-2, builder only), mmdebstrap (builder only) |
| Weak copyleft, LGPL | libc6, libgcc-s1, libstdc++6 (GPL-3 with runtime exception), libsystemd0, libudev1, libcap2, libacl1, libattr1, libselinux1, libsepol2, libsemanage2, libgnutls30t64, libnettle8t64, libhogweed6t64, libgmp10, libidn2-0, libp11-kit0,  libbpf1, libelf1t64, libkmod2, libmount1, libblkid1, libuuid1, libsmartcols1, libaudit1, libapparmor1, libseccomp2, libtirpc3t64 |
| Permissive | docker.io, docker-cli, containerd, runc (all Apache-2.0), tini (MIT), openssl (Apache-2.0), openssh-client and -server (BSD/ISC), curl (curl licence, MIT-like), ca-certificates (Mozilla CA bundle is MPL-2.0, weak copyleft; scripts GPL-2+), libssh2, libcurl4t64, libexpat1, libpcre2, libzstd1, liblzma5, libsqlite3-0 (public domain), zlib1g, netbase, tzdata, python3.13 (PSF, builder only) |

The grouping is approximate (main licence, not checked file by file); the exact list per package is in the
`copyright` file of each `.deb` and in `/usr/share/doc/<package>/copyright` of the finished image. Incus,
LXC and lxcfs are not in the lock yet; when they are added, rerun the scan.

## What the local assembly means

- The tuned image is built on the user's machine by `mmdebstrap` from Debian's archive, using only the lock
  (names, versions, sha256, the Debian snapshot date) that we ship. We publish no Debian binary and no kernel.
- GPL and LGPL obligations (source, licence text, no extra restrictions) fall on the distributor of each binary, which is
  Debian, serving the source from the same archive (`deb-src`, `snapshot.debian.org`). The user receives the
  binaries from Debian, not from us. Our lock and scripts are Apache-2.0 and are not a derivative work of them.
- The image keeps each package's `/usr/share/doc/<package>/copyright`, so the licence texts travel with the binaries.
- This holds only for an image assembled locally. We also publish prebuilt VM images (decided 2026-12-22), so for those we
  distribute GPL binaries and provide the complete corresponding source in the same release (GPL-2.0 section 3 / GPL-3.0
  section 6: Debian source packages and kernel source next to the images), plus the licence texts. Same for the gateway
  image today.
- Debian-derived things we publish: the prebuilt VM images and, until it is replaced, the gateway image (see its row).

## Rust crates in the gateway relay

Checked with `cargo metadata` on the relay's `Cargo.lock` (normal dependencies for musl, 246 crates): 167+ MIT OR
Apache-2.0 forms, 28 MIT, 18 Unicode-3.0, 6 Unlicense OR MIT, 4 Apache-2.0, 3 BSD-3-Clause, 2 Zlib, 2 ISC,
`ring` (Apache-2.0 AND ISC), and a few multi-licence forms. No GPL, LGPL or MPL crate. Obligation: reproduce the
copyright notices when shipping the binary (the gateway image, and later the gateway package, should carry a generated notice file).

## Comparison with the commercial desktop app

That app redistributes libkrun and openvmm built from a pinned upstream commit with a recorded source sha256, and it:

- generates a per-binary `THIRD_PARTY_NOTICES.md` with cargo-about from the pinned commit's `Cargo.lock` (patches applied),
  with a header that names the upstream, the commit and the licence of the project itself;
- keeps the upstream `NOTICE` next to the binary and lists the patches that were applied;
- notes that MPL-2.0 crates are unmodified and where their source is;
- reruns the script only when the pinned commit or patches change, and commits the result (not on every release);
- shows the notices in the app.

For this product, the same method fits whatever we start shipping: OpenVMM, vfkit, gvproxy and the Go relay. vfkit and gvproxy will ship with the app (decided 2026-12-22), so their notice files are required from the first release. The
gateway image already ships and needs them now.

## Required actions

1. Gateway image (to be replaced by the generic gateway, shipped as a Debian package in the gw VM image, see Decisions; the new gateway has this as a requirement): add a notice file (cargo-about for the relay, Debian package list with licences)
   and a written offer for the Debian source (pointer to the pinned snapshot date plus `apt-get source`); check that
   `/usr/share/doc/*/copyright` is present in the published image. Owner: the gateway design issue.
2. Decided (2026-12-22): publish prebuilt VM images from a separate public repo in the sekimore org, with the corresponding source
   (Debian source packages, kernel source) and licence texts in each release. Before the first release: the build that collects the
   source for exactly the packages in the image, and a check that it is complete.
3. Decided (2026-12-22): ship vfkit (our patched, signed build) and gvproxy with the app. Add the Apache-2.0 texts, upstream
   NOTICE files and Go module notices, and keep our patches' notice. Still worth trying to upstream the patches.
4. Windows: `openvmm.exe` from upstream CI is not pinned by hash and CI artifacts expire. Pin by commit and sha256;
   if we mirror it, ship its MIT notice and a cargo-about file. Pin the mu_msvm firmware hash too.
5. Ship a `THIRD_PARTY_NOTICES.md` with the first binary release (Go runtime BSD-3-Clause notice for the relay) and
   show it in the app.
6. When Incus, LXC and lxcfs enter the lock, rerun the licence scan and update this file.
7. No incompatibility with Apache-2.0 found. Keep GPL programs as separate processes; never link GPL-2.0-only code
   into our binaries.
