#!/bin/bash
# Linux dry run of run.sh: stand-ins for vfkit, hdiutil, curl, ssh, nc and the macOS tools
# (test/shims, test/fake-vfkit.py). Checks the control flow, the launcher's cables and fds,
# the summary, and clean. Does not boot anything.
#   bash test/dry-run.sh            (PYTHON=... to pick the python, e.g. a 3.9)
#   DRY_PATH_PREFIX=/dir: bash test/dry-run.sh   (/dir/bash first on PATH, e.g. a bash 3.2 build,
#                                                 runs run.sh as macOS would)
# shellcheck disable=SC2016,SC2034 # the checks are eval'd strings
set -eu
here=$(cd "$(dirname "$0")" && pwd)
kit=$(dirname "$here")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

mkdir -p "$tmp/dl/img"
truncate -s 64M "$tmp/dl/img/disk.raw"
tar -cJf "$tmp/dl/debian-13-genericcloud-arm64.tar.xz" -C "$tmp/dl/img" disk.raw
(cd "$tmp/dl" && sha512sum debian-13-genericcloud-arm64.tar.xz > SHA512SUMS)

export PATH="${DRY_PATH_PREFIX:-}$here/shims:$PATH" FAKE_DL="$tmp/dl" SPIKE_WORK="$tmp/work"
export DISK_GB=1 GW_TIMEOUT=30 APP_TIMEOUT=30
set +e
# first run: the guests' spike.log cannot be fetched, so the rows come from the serial logs
FAKE_NO_SPIKE_LOG=1 bash "$kit/run.sh" < /dev/null > "$tmp/out.log" 2>&1
rc=$?
set -e
W=$tmp/work
R=$(find "$W/results" -mindepth 1 -maxdepth 1 -type d | sort | tail -1)
S=$R/summary.md

check "exit 1 (app-b has a FAIL)" '[ $rc = 1 ]'
check "summary.md written" '[ -s "$S" ]'
check "gw.ready PASS" 'grep -q "^| gw.ready | PASS |" "$S"'
check "duplicate guest row appears once" '[ $(grep -c "^| gw.modules | PASS |" "$S") = 1 ]'
check "CRLF stripped" '! grep -q $'"'"'\r'"'"' "$S"'
check "| in a detail replaced" 'grep -q "blocked: t nc / x |" "$S"'
check "app-a.done PASS" 'grep -q "^| app-a.done | PASS |" "$S"'
check "app-b.done FAIL (status=failed)" 'grep -q "^| app-b.done | FAIL |" "$S"'
check "app-b guest FAIL row" 'grep -q "^| app-b.dev.nested.allow | FAIL |" "$S"'
check "remote-ssh PASS" 'grep -q "^| remote-ssh.docker-info | PASS |" "$S"'
check "hosts passed to app seeds" 'grep -q "HOSTS=.127.0.0.1 192.168.64.5 172.31.1.1." <(base64 -d <<<"$(python3 -c "import json,sys;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);print([f for f in d[\"write_files\"] if f[\"path\"]==\"/etc/spike/env\"][0][\"content\"])" "$W/vm/app-a/seed/user-data")")'
check "totals line" 'grep -q "^\*\*[0-9]* PASS, [1-9][0-9]* FAIL, [0-9]* INFO\*\*" "$S"'
check "one-line summary printed" 'grep -q "^SUMMARY: .* PASS, .* FAIL, .* INFO -- $S" "$tmp/out.log"'
check "run.log kept" 'grep -q "1. prerequisites" "$R/run.log"'
check "serial logs kept" '[ -s "$R/serial-gw.log" ] && [ -s "$R/serial-app-a.log" ] && [ -s "$R/serial-app-b.log" ] && [ -s "$R/serial-app-c.log" ]'
check "app-c.done PASS" 'grep -q "^| app-c.done | PASS |" "$S"'
check "memory for 3 app VMs" 'grep -q "^| prereq.memory | INFO | VMs 11264 MiB (3 app VMs)" "$S"'
check "disk grown to DISK_GB" '[ $(stat -c %s "$W/vm/gw/disk.raw") = 1073741824 ]'
check "gw started before the apps" 'awk "/started gw/{g=NR} /started app-a/{a=NR} END{exit !(g && a && g < a)}" "$R/launcher.log"'
check "gw has three cable fds" 'grep -q "^open fds: \[[0-9]*, [0-9]*, [0-9]*\]$" "$R/vfkit-gw.log"'
check "app-a has one fd (its cable end only)" 'grep -q "^open fds: \[[0-9]*\]$" "$R/vfkit-app-a.log"'
check "app-b has one fd (its cable end only)" 'grep -q "^open fds: \[[0-9]*\]$" "$R/vfkit-app-b.log"'
check "app-c has one fd (its cable end only)" 'grep -q "^open fds: \[[0-9]*\]$" "$R/vfkit-app-c.log"'
check "cable a carries frames gw->app-a" 'grep -q "received on 02:5e:c0:00:01:02: frame from gw 02:5e:c0:00:01:01" "$R/vfkit-app-a.log"'
check "cable a carries frames app-a->gw" 'grep -q "received on 02:5e:c0:00:01:01: frame from app-a" "$R/vfkit-gw.log"'
check "cable b carries frames app-b->gw" 'grep -q "received on 02:5e:c0:00:02:01: frame from app-b" "$R/vfkit-gw.log"'
check "cable c carries frames gw->app-c" 'grep -q "received on 02:5e:c0:00:03:02: frame from gw 02:5e:c0:00:03:01" "$R/vfkit-app-c.log"'
check "cable c carries frames app-c->gw" 'grep -q "received on 02:5e:c0:00:03:01: frame from app-c" "$R/vfkit-gw.log"'
check "vsock connect sockets for app-a" 'grep -q "virtio-vsock,port=2222,socketURL=$W/run/app-a-2222.sock,connect" "$R/vfkit-app-a.cmd"'
check "no dev vsock on app-b, app-c" '! grep -q "port=2222" "$R/vfkit-app-b.cmd" "$R/vfkit-app-c.cmd"'
check "every VM stopped by SIGTERM" '[ $(cat "$R"/vfkit-*.log | grep -c "stopped by SIGTERM") = 4 ]'
check "no vfkit left" '! pgrep -f "fake-vfkit.py.*$W" >/dev/null'
check "boot rows" 'grep -q "^| gw.boot | PASS |" "$S" && grep -q "^| app-b.boot | PASS |" "$S"'
check "listener control PASS (real connect)" 'grep -q "^| control.mac-listener | PASS |" "$S"'
check "listener stopped" '! pgrep -f "kit.py listen 127.0.0.1" >/dev/null'
check "ssh config written" 'grep -q "ProxyCommand nc -U \"$W/run/app-a-2222.sock\"" "$W/ssh/config"'
check "ssh config has every app VM" '[ $(grep -c "^Host spike-app-[abc]$" "$W/ssh/config") = 3 ] && grep -q "app-c-22.sock" "$W/ssh/config"'
check "download rows in Mbit/s" 'grep -q "^| net.download.gw | INFO | 100 Mbit/s (38.2 MB in 3.1s): gw VM" "$S" && grep -q "^| net.download.app-a | INFO | 100 Mbit/s" "$S"'
check "failed download: not measured" 'grep -q "^| net.download.nested-a | INFO | not measured (container in dev" "$S"'
check "iperf3 both directions" 'grep -q "^| net.iperf.up | INFO | 934 Mbit/s app-a -> gw-a .* retransmits 12" "$S" && grep -q "^| net.iperf.down | INFO | 934 Mbit/s gw-a -> app-a" "$S"'
check "iperf3 rule removed" 'grep -q "^| net.iperf.cleanup | PASS |" "$S"'
check "guest memory with buff/cache" 'grep -q "^| mem.guest.app-c | INFO | used 512 MiB, buff/cache 300 MiB" "$S"'

cp "$S" "$tmp/summary.md"
# a second run reuses the cached image
set +e; bash "$kit/run.sh" < /dev/null > "$tmp/out2.log" 2>&1; set -e
check "second run uses the cached image" 'grep -q "INFO  image.download .*cached" "$tmp/out2.log"'

# Ctrl-C while waiting for the app VMs: the VMs stop and the summary is still written
# (set -m: a background job of a script otherwise starts with SIGINT ignored, unlike a terminal)
set -m
FAKE_HANG=1 APP_TIMEOUT=300 bash "$kit/run.sh" < /dev/null > "$tmp/out3.log" 2>&1 &
rp=$!
set +m
for _ in $(seq 60); do [ -e "$W/run/start-apps" ] && pgrep -f "fake-vfkit.py.*app-c" >/dev/null && break; sleep 0.5; done
sleep 1
kill -INT -- -$rp   # the whole process group, as a terminal does
set +e; wait $rp; rc3=$?; set -e
check "Ctrl-C: exit 130" '[ $rc3 = 130 ]'
check "Ctrl-C: summary written" 'grep -q "^SUMMARY: " "$tmp/out3.log"'
check "Ctrl-C: no vfkit left" '! pgrep -f "fake-vfkit.py.*$W" >/dev/null'
check "Ctrl-C: launcher gone" '! pgrep -f "kit.py launch --work $W" >/dev/null'

# the guests' spike.log, when it can be fetched, replaces the serial rows
set +e; bash "$kit/run.sh" < /dev/null > "$tmp/out4.log" 2>&1; set -e
S4=$(find "$W/results" -name summary.md | sort | tail -1)
check "spike.log preferred over serial" 'grep -q "^| app-a.from-spike-log | PASS |" "$S4" && ! grep -q "^| app-a.cable |" "$S4"'

# nothing on the serial console: FAIL after BOOT_TIMEOUT with the SPIKE_GUI hint, not after GW_TIMEOUT
t=$(date +%s)
set +e; FAKE_NOBOOT=1 BOOT_TIMEOUT=6 GW_TIMEOUT=300 bash "$kit/run.sh" < /dev/null > "$tmp/out5.log" 2>&1; rc5=$?; set -e
S5=$(find "$W/results" -name summary.md | sort | tail -1)
check "no boot: fails within BOOT_TIMEOUT" '[ $rc5 = 1 ] && [ $(( $(date +%s) - t )) -lt 120 ]'
check "no boot: gw.boot FAIL with the SPIKE_GUI hint" 'grep -q "^| gw.boot | FAIL | .*SPIKE_GUI=1" "$S5"'
check "no boot: no vfkit left" '! pgrep -f "fake-vfkit.py.*$W" >/dev/null'

bash "$kit/run.sh" clean > "$tmp/clean.log" 2>&1
check "clean removes the work dir" '[ ! -e "$W" ]'
mkdir -p "$tmp/notours" && touch "$tmp/notours/keep"
set +e; SPIKE_WORK=$tmp/notours bash "$kit/run.sh" clean > /dev/null 2>&1; set -e
check "clean refuses a dir without the marker" '[ -f "$tmp/notours/keep" ]'

if [ $fails != 0 ]; then echo "--- run.sh output"; cat "$tmp/out.log"; echo "--- summary"; cat "$tmp/summary.md"; fi
echo "dry run: $fails failed"
[ $fails = 0 ]
