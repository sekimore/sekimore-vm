#!/usr/bin/env bash
# The console of a VM into a pipe (Issue #160): what vfkit and the guest do when it is read, not
# read, or has no reader. A run of its own, not a mode of run.sh: one VM, no network, no ssh.
# Usage: console.sh   Env: SPIKE_WORK (run.sh's folder; only its cached image is used),
# SPIKE_RESULTS. Installs nothing. The console goes into a pipe and is thrown away: none of it is on
# the Mac's disk. What is: a clone of the image (3 GiB at most, its size), 256 MiB for the heartbeat
# and the kernel, all in one temporary folder. That folder and the VM go at the end, on a failure and
# on a cancel; a VM whose host side was killed outright powers itself off after 5 minutes.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
W=${SPIKE_WORK:-$HOME/sekimore-vm-spike}
R=${SPIKE_RESULTS:-$HERE/results}/$(date +%Y%m%d-%H%M%S)
IMAGE_URL=${IMAGE_URL:-https://cloud.debian.org/images/cloud/trixie/latest}
IMAGE_TAR=debian-13-genericcloud-arm64.tar.xz
[ "$(uname -s)" = Darwin ] || { echo "console.sh: macOS only" >&2; exit 1; }
mkdir -p "$R"
# the runner empties its RUNNER_TEMP before the next job, should this script be killed
T=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sekimore-console.XXXXXX")
py=
done_with() {
  if [ -n "$py" ]; then kill -TERM "$py" 2>/dev/null || true; wait "$py" 2>/dev/null || true; fi
  p=$(cat "$T/vfkit.pid" 2>/dev/null || true)
  if [ -n "$p" ] && ps -o command= -p "$p" 2>/dev/null | grep -qF "$T/vfkit"; then kill -KILL "$p" || true; fi
  rm -rf "${T:?}"
}
trap done_with EXIT
trap 'exit 130' INT TERM
S=$R/summary.md
{ echo "# sekimore-vm spike: a VM's console into a pipe (Issue #160)"; echo
  echo "macOS $(sw_vers -productVersion), $(sysctl -n machdep.cpu.brand_string)"; echo
  echo "| step | result | detail |"; echo "|---|---|---|"; } > "$S"
# in the background, so that a cancel does not wait for it
harness() {
  python3 "$HERE/console.py" "$@" --vfkit "$T/vfkit" --work "$T" & py=$!
  _rc=0; wait "$py" || _rc=$?; py=
  return $_rc
}
fail() { echo "| $1 | FAIL | $2 |" >> "$S"; cat "$S"; exit 1; }

"$REPO/third_party/vfkit/fetch.sh" "$T/vfkit" > "$T/log" 2>&1 || fail prereq.vfkit "$(tail -n 1 "$T/log" | sed "s|$HOME|~|g")"
if [ -f "$W/image/base.raw" ]; then
  base=$W/image/base.raw
else
  curl -fsSL --retry 3 -o "$T/SHA512SUMS" "$IMAGE_URL/SHA512SUMS" || fail image "no SHA512SUMS"
  curl -fsSL --retry 3 -o "$T/$IMAGE_TAR" "$IMAGE_URL/$IMAGE_TAR" || fail image "no image"
  want=$(awk -v f="$IMAGE_TAR" '$2 == f { print $1 }' "$T/SHA512SUMS")
  [ -n "$want" ] && [ "$want" = "$(shasum -a 512 "$T/$IMAGE_TAR" | cut -d' ' -f1)" ] || fail image "sha512 mismatch"
  mkdir "$T/x"
  tar -xf "$T/$IMAGE_TAR" -C "$T/x"
  base=$(find "$T/x" -name '*.raw' | head -1)
  [ -n "$base" ] || fail image "no .raw in it"
fi
cp -c "$base" "$T/disk.raw" 2>/dev/null || cp "$base" "$T/disk.raw"
python3 -c 'import os, sys; open(sys.argv[1], "wb").close(); os.truncate(sys.argv[1], 256 << 20)' "$T/beat.raw"

mkdir "$T/seed"
echo "instance-id: console-1" > "$T/seed/meta-data"
printf 'version: 2\nethernets: {}\n' > "$T/seed/network-config"
{ echo "#cloud-config"
  echo "write_files:"
  echo "  - path: /opt/console-guest.py"
  echo "    encoding: b64"
  echo "    content: $(base64 < "$HERE/guest/console/console-guest.py" | tr -d '\n')"
  echo "  - path: /etc/systemd/system/spike-console.service"
  echo "    content: |"
  echo "      [Service]"
  echo "      ExecStart=/usr/bin/python3 /opt/console-guest.py run"
  echo "      [Install]"
  echo "      WantedBy=multi-user.target"
  echo "  - path: /etc/systemd/journald.conf.d/spike.conf"
  echo "    content: |"
  echo "      [Journal]"
  echo "      Storage=none"
  echo "runcmd:"
  echo "  - systemctl enable spike-console.service"
  echo "  - systemctl mask systemd-networkd-wait-online.service serial-getty@hvc0.service"
  echo "  - touch /etc/cloud/cloud-init.disabled"
  echo "  - python3 /opt/console-guest.py prep"
  echo "  - systemctl poweroff"
} > "$T/seed/user-data"
hdiutil makehybrid -quiet -iso -joliet -default-volume-name cidata -o "$T/seed.iso" "$T/seed" || fail seed "hdiutil"

harness prep > "$T/log" 2>&1 || fail prep "$(tail -n 1 "$T/log" | tr '|' '/' | cut -c1-400 | sed "s|$HOME|~|g")"
echo "| prep | PASS | $(tail -n 1 "$T/log") |" >> "$S"
harness run --out "$S" || echo "| run | FAIL | console.py ended with $? |" >> "$S"
cat "$S"
! grep -q '^| [^|]* | FAIL |' "$S"
