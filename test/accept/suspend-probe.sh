#!/usr/bin/env bash
# suspend-probe.sh: one save and one restore of a small VM with the pinned vfkit, on a person's Mac
# (Issue #204). A runner cannot answer this: with nobody at the GUI and the login keychain locked,
# vz refuses every save ("permission denied"). Run it in Terminal while logged in:
#
#   bash test/accept/suspend-probe.sh
#
# About 3 minutes (10 more the first time, when the Debian image is downloaded). It reads no key
# and nothing in the keychain (only whether it is locked), starts no daemon, and removes only the
# folder it makes under $TMPDIR (KEEP=1 keeps it). The last three lines are the answer:
#   probe: save: ok ...      vz saved the VM (else its error)
#   probe: restore: ok ...   the VM came back running from the saved state (else why not)
#   probe: host: ...         macOS, the console user, whether the login keychain is locked
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
IMAGE_URL=https://cloud.debian.org/images/cloud/trixie/latest
IMAGE_TAR=debian-13-genericcloud-arm64.tar.xz
CACHE=${WORK:-$HOME/.sekimore-vm-accept}/image/base.raw
T=$(mktemp -d "${TMPDIR:-/tmp}/sekimore-vm-probe.XXXXXX") || exit 1
LOG=$T/probe.log
pid=
# on any exit: the VM this started, then the folder (KEEP=1 keeps it)
cleanup() {
  [ -n "$pid" ] && kill "$pid" 2>/dev/null
  if [ "${KEEP:-0}" = 1 ]; then echo "== kept: $T"; else rm -rf "${T:?}"; fi
}
trap cleanup EXIT
say() { echo "== $*"; }
vm_state() { # the value of "state" in vfkit's answer
  curl -sS -m 5 --unix-socket "$T/rest.sock" http://vfkit/vm/state 2>/dev/null | grep -o '"state": *"[A-Za-z]*"' | cut -d'"' -f4
}
wait_running() { # pid seconds
  for _i in $(seq "$2"); do
    kill -0 "$1" 2>/dev/null || return 1
    case $(vm_state) in *Running) return 0 ;; esac
    sleep 1
  done
  return 1
}
wait_gone() { # pid seconds
  for _i in $(seq "$2"); do kill -0 "$1" 2>/dev/null || return 0; sleep 1; done
  return 1
}
vfkit_log() { grep -a -v '^$' "$1" | tail -n 3 | cut -c1-200 | tr '\n' ' '; }

kc=$(security show-keychain-info "$HOME/Library/Keychains/login.keychain-db" 2>&1)
case $kc in *'User interaction is not allowed'*) kc=locked ;; *) kc=unlocked ;; esac
host="$(sw_vers -productName) $(sw_vers -productVersion) ($(sw_vers -buildVersion)), console user $(stat -f %Su /dev/console), login keychain $kc"
[ "$(uname -sm)" = 'Darwin arm64' ] || { echo "probe: needs macOS on Apple silicon"; exit 1; }

say "the pinned vfkit"
VFKIT=$T/vfkit
"$REPO/third_party/vfkit/fetch.sh" "$VFKIT" >> "$LOG" 2>&1 || { echo "probe: the pinned vfkit could not be fetched: $(tail -n 2 "$LOG" | tr '\n' ' ')"; exit 1; }

say "a disk to boot"
if [ -f "$CACHE" ]; then
  cp -c "$CACHE" "$T/disk.raw" 2>/dev/null || cp "$CACHE" "$T/disk.raw"
else
  say "downloading $IMAGE_TAR (once; about 400 MB)"
  if ! curl -fsSL --proto '=https' --retry 3 -o "$T/SHA512SUMS" "$IMAGE_URL/SHA512SUMS" \
    || ! curl -fsSL --proto '=https' --retry 3 -o "$T/$IMAGE_TAR" "$IMAGE_URL/$IMAGE_TAR"; then
    echo "probe: the Debian image could not be downloaded"; exit 1
  fi
  want=$(awk -v f="$IMAGE_TAR" '$2 == f { print $1 }' "$T/SHA512SUMS")
  [ -n "$want" ] && [ "$(shasum -a 512 "$T/$IMAGE_TAR" | cut -d' ' -f1)" = "$want" ] || { echo "probe: sha512 mismatch: $IMAGE_TAR"; exit 1; }
  tar -xf "$T/$IMAGE_TAR" -C "$T" disk.raw || { echo "probe: no disk.raw in $IMAGE_TAR"; exit 1; }
  rm -f "$T/$IMAGE_TAR"
fi

# the same devices for the start and the restore; only ",create" and --restore-from differ
args() {
  echo --cpus 2 --memory 1024 --bootloader "efi,variable-store=$T/efi-vars$1" \
    --device "virtio-blk,path=$T/disk.raw" --device "virtio-serial,logFilePath=$T/serial.log" \
    --restful-uri "unix://$T/rest.sock" --machine-id "$T/machine-id"
}

say "boot"
# shellcheck disable=SC2046
"$VFKIT" $(args ,create) > "$T/boot.log" 2>&1 &
pid=$!
if ! wait_running "$pid" 60; then
  save="not tried: the VM did not run ($(vfkit_log "$T/boot.log"))"
else
  sleep 20
  say "save"
  a=$(curl -sS -m 300 --unix-socket "$T/rest.sock" -X POST -H 'Content-Type: application/json' \
    -d "{\"path\": \"$T/state.vzvmsave\"}" http://vfkit/vm/save 2>&1 | tr -d '\r\n')
  case $a in
    *pauseMs*) save="ok $a, $(( $(stat -f %z "$T/state.vzvmsave" 2>/dev/null || echo 0) >> 20 )) MiB" ;;
    *) save="failed: $(echo "$a" | cut -c1-300)" ;;
  esac
fi
wait_gone "$pid" 60 || kill "$pid" 2>/dev/null
wait "$pid" 2>/dev/null

restore="not tried: nothing was saved"
case $save in
  ok*)
    say "restore"
    rm -f "$T/rest.sock"
    # shellcheck disable=SC2046
    "$VFKIT" $(args '') --restore-from "$T/state.vzvmsave" > "$T/restore.log" 2>&1 &
    pid=$!
    if wait_running "$pid" 60 && sleep 5 && case $(vm_state) in *Running) true ;; *) false ;; esac; then
      restore="ok: running again from the saved state"
    else
      restore="failed: $(vfkit_log "$T/restore.log")"
    fi
    curl -sS -m 5 --unix-socket "$T/rest.sock" -X POST -d '{"state": "HardStop"}' http://vfkit/vm/state > /dev/null 2>&1
    wait_gone "$pid" 20 || kill "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    ;;
esac

pid=
echo "probe: save: $save"
echo "probe: restore: $restore"
echo "probe: host: $host"
