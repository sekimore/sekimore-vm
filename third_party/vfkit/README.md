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
- To move the pin: change `tag`, `commit`, `source_url` and `source_sha256` together, and check
  that the patches still apply.
