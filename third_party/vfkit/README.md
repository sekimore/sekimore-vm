# vfkit (macOS)

`pin.json` fixes the vfkit build that ships with the runtime on macOS.

- Source: upstream [crc-org/vfkit](https://github.com/crc-org/vfkit) (Apache-2.0), the tag and
  commit in `pin.json`. The build downloads GitHub's source tarball of the tag and refuses it
  unless its sha256 is `source_sha256`. That sha256 is what the build checks; `commit` is
  informational (the tag's commit when the pin was made), for people who compare with upstream.
- Patches: the files in `patches`, applied in order with `patch -p1` (save and restore, and the
  disk cache modes; both from the spike).
- Build: `.github/scripts/macos-build.sh` (`go build ./cmd/vfkit` for arm64 with the Go toolchain
  in `go_toolchain`, fetched by the go command from proxy.golang.org and checked against
  sum.golang.org; the script fixes the Go environment instead of reading the runner's). Not the upstream Makefile: it builds a universal binary and signs it with
  upstream's `vf.entitlements`.
- Entitlements: `vfkit.entitlements`, `com.apple.security.virtualization` only. Upstream's
  `network.client` and `network.server` are App Sandbox entitlements; vfkit is not sandboxed.
- Licences: the build writes `vfkit-NOTICES.txt` (vfkit's, its Go modules' and Go's), which ships
  in the same zip.

## The pinned build

`artifacts` names our signed and notarized build: a release of this repository, tagged
`vfkit-<upstream tag>-<n>`. A signature embeds a timestamp, so a build's sha256 exists only once it
is signed. vfkit is therefore released first, on its own, and pinned afterwards; a `sekimore-vm`
release ships those bytes and never signs vfkit again.

- `sekimore-vm` has `pin.json` compiled in and starts vfkit only if its sha256 matches.
- While `artifacts` is missing, the daemon takes the sha256 from `SEKIMORE_VM_VFKIT_SHA256`. Once
  a build is pinned that variable has no effect. A misspelt or empty `artifacts` fails the tests
  and the daemon; it does not count as missing.
- To get the pinned build: `third_party/vfkit/fetch.sh DEST` (`~/.local/state/sekimore-vm/bin/vfkit` is where
  the daemon looks). `test/accept/accept.sh` uses it too.

An app that ships sekimore-vm and signs vfkit again (its own notarization needs that) lists the
new sha256 in `Contents/Resources/sekimore-vm/helpers.sha256` beside the binary; see
`crates/vmm/src/packaged.rs`. The pinned sha256 stays accepted.

To pin a build, see [docs/release.md](../../docs/release.md#vfkit). To change what the
build is made from: remove `artifacts`; change `pin.json` (`tag`, `commit`, `source_url` and
`source_sha256` together), a patch or `vfkit.entitlements`; check that the patches still apply;
then release and pin the new build.

`version.sh` prints the version of the build, `<upstream tag>-sekimore-<hash>`, which is compiled
into it. The hash covers every key of `pin.json` but `artifacts`, the patches and the
entitlements. `fetch.sh` refuses a pinned build with another version, so an outdated one cannot
ship. The runner's macOS and Xcode are not covered: they are not fixed here.
