# Releases

## macOS: signing and notarization

`.github/workflows/release-macos.yml` builds `sekimore-vm` and the pinned vfkit
(`third_party/vfkit/`) for Apple silicon, signs both with the hardened runtime, notarizes them and
attaches the zip to a draft release.

- Push of a `v*` tag: Developer ID signing and notarization, then a draft release with the zip and
  `SHA256SUMS-macos-arm64`. A person publishes the draft.
- `workflow_dispatch`: a dry run. The same build, signed ad hoc, no secrets. The zip is a run
  artifact only.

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

### What keeps the secrets in

- Only the `release` job reads them, on a GitHub-hosted runner, and only for a `v*` tag after a
  reviewer approves. `.github/scripts/workflow_guard.py` fails CI if a job that uses the `release`
  environment could run on a self-hosted runner. The self-hosted runners never get these secrets.
- Everything is built before the secrets are on the machine. The certificate goes into a temporary
  keychain with a random password, deleted at the end of the job even when it fails. The API key
  is written to the runner's temp directory with mode 0600 and removed after the submission.
- The job that holds the secrets has a read-only token. A separate job, without the secrets,
  creates the draft release.

### Release

```
git tag -s vX.Y.Z -m vX.Y.Z
git push origin vX.Y.Z
```

Approve the `release` deployment in the run, check the draft release, then publish it.
