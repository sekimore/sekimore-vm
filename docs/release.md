# Releases

## macOS: signing and notarization

`.github/workflows/release-macos.yml` builds one product for Apple silicon, signs it with the
hardened runtime, notarizes it and attaches the zip to a draft release. The tag says which:

| Tag | Product |
|---|---|
| `vfkit-<upstream tag>-<n>` | vfkit (`third_party/vfkit/`), to be pinned afterwards |
| `v<version>` | `sekimore-vm`, with the pinned vfkit byte for byte. Fails before the approval while no build is pinned |

Both match `v*`, the pattern of the tag ruleset and of the environment's tag rule below, so those
cover both. A workflow for another platform that runs on `v*` must leave `vfkit-*` out.

- Push of a tag: the `build` job compiles, with no environment and no secrets. The `release`
  job (environment `release`) downloads those binaries, checks their sha256 against the build
  job's, signs, notarizes and uploads the zip. `draft-release` attaches the zip and
  `SHA256SUMS-macos-arm64` to a draft release. A person publishes the draft.
- `workflow_dispatch`: a dry run of the product in the `what` input. The same build, signed ad hoc,
  no secrets. The zip is a run artifact only.
- Both refuse a tag whose commit is not on `main`.
- The artifacts are kept for one day.

Bare binaries cannot be stapled. Gatekeeper fetches the notarization ticket online the first time
a binary runs.

### Set up once

1. Settings → Environments → New environment `release`:
   - Required reviewers: the maintainers who approve a release.
   - Deployment branches and tags: Selected branches and tags, add the tag rule `v*`, and nothing
     else.
2. Add these environment secrets to `release` (not repository secrets):

   | Secret | Value |
   |---|---|
   | `MACOS_SIGN_P12_BASE64` | The Developer ID Application certificate and its private key, exported as .p12, in base64 |
   | `MACOS_SIGN_P12_PASSWORD` | The .p12 export password |
   | `MACOS_NOTARY_KEY_P8` | The contents of the App Store Connect API key file (`AuthKey_….p8`) |
   | `MACOS_NOTARY_KEY_ID` | That key's ID |
   | `MACOS_NOTARY_ISSUER_ID` | The issuer ID shown on the App Store Connect keys page |

   The base64 of the .p12, on a Mac:

   ```
   base64 -i file.p12 | pbcopy
   ```

3. Settings → Rules → Rulesets → New tag ruleset: target `v*`, restrict creations, updates and
   deletions, and bypass for the maintainers only. Then only they can push a release tag.
4. "Prevent self-review" on the environment helps only with two or more reviewers. With a single
   maintainer, as now, leave it off (they could not approve their own tag). The check that the
   tag is on `main` then carries the weight.

### What keeps the secrets in

- Only the `release` job reads them, on a GitHub-hosted runner, and only for a `v*` tag on `main`
  after a reviewer approves. `.github/scripts/workflow_guard.py` fails CI if a job that uses the `release`
  environment could run on a self-hosted runner. The self-hosted runners never get these secrets.
- The `release` job compiles nothing. It signs the binaries that the `build` job made, and runs
  them (`--version`) only after the keychain is deleted. The certificate goes into a temporary
  keychain with a random password, deleted right after signing, even when signing fails. The
  .p12 password reaches `security import` on its command line (it has no other way); the runner
  is a fresh VM for this job alone. The API key is written to the runner's temp directory with
  mode 0600 and removed after the submission.
- The job that holds the secrets has a read-only token. A separate job, without the secrets,
  creates the draft release.

### vfkit

Only when `third_party/vfkit/pin.json` has no `artifacts`, or when anything the build is made from
changed: another key of `pin.json` (source, Go toolchain, build and signing options), a patch or
`vfkit.entitlements`. Each of these changes the version that `third_party/vfkit/version.sh`
prints, and then neither `fetch.sh` nor a `v<version>` release takes the old build.

1. Tag a commit on `main`, `<n>` counting up from 1 for each upstream tag:

   ```
   git tag -s vfkit-v0.6.4-1 -m vfkit-v0.6.4-1
   git push origin vfkit-v0.6.4-1
   ```

2. Approve the `release` deployment, then publish the draft release (it is marked as a
   prerelease, so it does not become "Latest").
3. Pin it, with the command that the run's `How to pin this vfkit` step printed, and open a pull
   request with the change to `pin.json`:

   ```
   third_party/vfkit/pin-build.py vfkit-v0.6.4-1 <sha256>
   ```

   The sha256 comes from the job that signed the binary; the script refuses a release that holds
   anything else.

### sekimore-vm

```
git tag -s vX.Y.Z -m vX.Y.Z
git push origin vX.Y.Z
```

Before approving the `release` deployment, check that the tag is on `main`
(`git branch -r --contains vX.Y.Z` lists `origin/main`; the run checks it too). Then check the
draft release and publish it.
