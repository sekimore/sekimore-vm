# Prebuilt VM images

`pin.json` names the gw and zone VM images that `sekimore-vm fetch` (and `up`, when a disk is
missing) takes from `ghcr.io/sekimore/vm-images` (Issue #240). They are built by the public
`sekimore/sekimore-images` repository, on a `vm-v<version>` tag.

- `targets` is empty until the first release: then `up` fetches nothing and the disks come from
  the acceptance kit, as before.
- Each target (`aarch64-macos`, `x86_64-windows`) has the digest of its manifest and, for each
  file, the digest and size of its blob and the sha256 and size of the file after decompression.
  Anything else is refused. `data_size` is what the file takes when written sparse (its 64 KiB
  blocks that are not all zeros), for the check of free space.
- `made_from` is the sekimore-vm commit the images were made from: its guest agent and image
  scripts are in them.

To pin a release, replace the file with the release's `vm-images.json`.
