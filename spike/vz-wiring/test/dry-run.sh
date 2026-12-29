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
trap 'kill "${fxp:-}" 2>/dev/null || true; rm -rf "$tmp"' EXIT
fails=0
check() { if eval "$2"; then echo "ok    $1"; else echo "FAIL  $1"; fails=$((fails + 1)); fi; }

mkdir -p "$tmp/dl/img"
truncate -s 64M "$tmp/dl/img/disk.raw"
tar -cJf "$tmp/dl/debian-13-genericcloud-arm64.tar.xz" -C "$tmp/dl/img" disk.raw
(cd "$tmp/dl" && sha512sum debian-13-genericcloud-arm64.tar.xz > SHA512SUMS)
# the "release" gvproxy-darwin run.sh downloads when the one on PATH is too old (FAKE_GV_OLD)
printf '#!/bin/sh\nexec python3 %s/fake-gvproxy.py "$@"\n' "$here" > "$tmp/dl/gvproxy-darwin"
gv_sum=$(sha256sum "$tmp/dl/gvproxy-darwin" | cut -d' ' -f1)

export PATH="${DRY_PATH_PREFIX:-}$here/shims:$PATH" FAKE_DL="$tmp/dl" SPIKE_WORK="$tmp/work" SPIKE_RESULTS="$tmp/results"
export DISK_GB=1 GW_TIMEOUT=30 APP_TIMEOUT=30 CABLE_IDLE=2
set +e
# first run: the guests' spike.log cannot be fetched, so the rows come from the serial logs
FAKE_NO_SPIKE_LOG=1 bash "$kit/run.sh" < /dev/null > "$tmp/out.log" 2>&1
rc=$?
set -e
W=$tmp/work
RS=$tmp/results   # run.sh's results/ (SPIKE_RESULTS: not the checkout's)
R=$(find "$RS" -mindepth 1 -maxdepth 1 -type d | sort | tail -1)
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
app_env() { base64 -d <<<"$(python3 -c "import json,sys;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);print([f for f in d[\"write_files\"] if f[\"path\"]==\"/etc/spike/env\"][0][\"content\"])" "$W/vm/app-a/seed/user-data")"; }
check "hosts passed to app seeds (gvproxy: the Mac, its gateway and host address, the gw VM, wan-a)" 'app_env | grep -q "HOSTS=.127.0.0.2 192.168.127.1 192.168.127.254 192.168.127.2 172.31.1.1."'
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
check "listener control PASS (real connect, the default route's address, masked)" 'grep -q "^| control.mac-listener | PASS | the gw VM reaches <mac-addr>:18080" "$S" && ! grep -q "127\.0\.0\.2" "$S"'
check "listeners stopped" '! pgrep -f "kit.py listen 127.0.0." >/dev/null'
# gvproxy, the default WAN (Issue #12)
check "gvproxy: WAN line in the summary" 'grep -q "^- gw VM WAN: gvproxy v0.9.1 (user-space NAT, $here/shims/gvproxy)" "$S"'
check "gvproxy: started before the gw VM" 'grep -q "^| gvproxy.start | PASS | listening on $W/run/gw-wan.sock" "$S"'
check "gvproxy: the gw VM's WAN NIC is its socket" 'grep -q "virtio-net,unixSocketPath=$W/run/gw-wan.sock,mac=02:5e:c0:00:00:01" "$R/vfkit-gw.cmd" && ! grep -q "virtio-net,nat" "$R/vfkit-gw.cmd"'
check "gvproxy: got VFKT and a frame from the gw vfkit" 'grep -q "received b.VFKT. from vfkit-" "$R/gvproxy.log" && grep -q "frame from gw 02:5e:c0:00:00:01" "$R/gvproxy.log"'
check "gvproxy: config has the token file, no loopback mapping" 'python3 -c "import json,sys;c=json.load(open(sys.argv[1]));assert c[\"api-token-file\"].endswith(\"/run/gvproxy.token\");assert c[\"stack\"][\"nat\"]=={\"192.168.127.254\":\"192.168.127.254\"};assert c[\"stack\"][\"gatewayVirtualIPs\"]==[\"192.168.127.1\"]" "$R/gvproxy.json"'
check "gvproxy: control rows (canned answers from shims/ssh)" 'grep -q "^| control.gvproxy-gateway | PASS |" "$S" && grep -q "^| gvproxy.api | PASS |" "$S" && grep -q "^| gvproxy.host-loopback | PASS | the gw VM does not reach" "$S"'
check "gvproxy: stopped by SIGTERM, socket gone (stand-ins)" 'grep -q "stopped by SIGTERM" "$R/gvproxy.log" && [ ! -e "$W/run/gw-wan.sock" ] && ! ls "$W"/run/vfkit-*.sock >/dev/null 2>&1'
check "no gvproxy left" '! pgrep -f "fake-gvproxy.py -config $W" >/dev/null'
check "gw VM over vsock 22" 'grep -q "virtio-vsock,port=22,socketURL=$W/run/gw-22.sock,connect" "$R/vfkit-gw.cmd" && grep -q "ProxyCommand nc -U \"$W/run/gw-22.sock\"" "$W/ssh/config"'
check "download row names the WAN" 'grep -q "^| net.download.gw | INFO | .*: gw VM, gvproxy (user-space NAT) only" "$S"'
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
for _ in $(seq 60); do [ -e "$W/run/start-apps" ] && pgrep -f "fake-vfkit.py.*$W/vm/app-c" >/dev/null && break; sleep 0.5; done
sleep 1
kill -INT -- -$rp   # the whole process group, as a terminal does
set +e; wait $rp; rc3=$?; set -e
check "Ctrl-C: exit 130" '[ $rc3 = 130 ]'
check "Ctrl-C: summary written" 'grep -q "^SUMMARY: " "$tmp/out3.log"'
check "Ctrl-C: no vfkit left" '! pgrep -f "fake-vfkit.py.*$W" >/dev/null'
check "Ctrl-C: launcher gone" '! pgrep -f "kit.py launch --work $W" >/dev/null'
check "Ctrl-C: no gvproxy left" '! pgrep -f "fake-gvproxy.py -config $W" >/dev/null'

# the guests' spike.log, when it can be fetched, replaces the serial rows; WAN=vznat
set +e; WAN=vznat bash "$kit/run.sh" < /dev/null > "$tmp/out4.log" 2>&1; set -e
S4=$(find "$RS" -name summary.md | sort | tail -1)
R4=$(dirname "$S4")
check "spike.log preferred over serial" 'grep -q "^| app-a.from-spike-log | PASS |" "$S4" && ! grep -q "^| app-a.cable |" "$S4"'
check "vznat: the gw VM's WAN NIC is vz NAT, no gvproxy" 'grep -q "virtio-net,nat,mac=02:5e:c0:00:00:01" "$R4/vfkit-gw.cmd" && [ ! -e "$R4/gvproxy.json" ] && ! grep -q "gvproxy" "$S4" && grep -q "^- gw VM WAN: vz NAT" "$S4"'
check "vznat: hosts are the vz NAT host side, the gw VM, wan-a" 'app_env | grep -q "HOSTS=.127.0.0.1 192.168.64.5 172.31.1.1."'
check "vznat: listener on the vz NAT host side" 'grep -q "^| control.mac-listener | PASS | the gw VM reaches 127.0.0.1:18080" "$S4"'
set +e; WAN=slirp bash "$kit/run.sh" < /dev/null > "$tmp/out4b.log" 2>&1; rc4b=$?; set -e
check "an unknown WAN is refused" '[ $rc4b = 1 ] && grep -q "WAN must be gvproxy or vznat" "$tmp/out4b.log"'
set +e; GVPROXY=/bin/false bash "$kit/run.sh" < /dev/null > "$tmp/out4c.log" 2>&1; rc4c=$?; set -e
check "GVPROXY= that is not a gvproxy is refused" '[ $rc4c = 1 ] && grep -q "is not a gvproxy v0.9.0 or later" "$tmp/out4c.log"'

# gvproxy on PATH too old: the pinned release is downloaded; a wrong sha256 is refused
set +e; FAKE_GV_OLD=1 GVPROXY_SHA256=0000 FAKE_NOBOOT=1 BOOT_TIMEOUT=6 bash "$kit/run.sh" < /dev/null > "$tmp/out5a.log" 2>&1; rc5a=$?; set -e
check "gvproxy download: sha256 mismatch refused" '[ $rc5a = 1 ] && grep -q "gvproxy sha256 mismatch" "$tmp/out5a.log" && [ ! -e "$W/bin/gvproxy-v0.9.1" ] && [ ! -e "$W/bin/gvproxy-v0.9.1.part" ]'
# nothing on the serial console: FAIL after BOOT_TIMEOUT with the SPIKE_GUI hint, not after GW_TIMEOUT
t=$(date +%s)
set +e; FAKE_GV_OLD=1 GVPROXY_SHA256=$gv_sum FAKE_NOBOOT=1 BOOT_TIMEOUT=6 GW_TIMEOUT=300 bash "$kit/run.sh" < /dev/null > "$tmp/out5.log" 2>&1; rc5=$?; set -e
S5=$(find "$RS" -name summary.md | sort | tail -1)
check "no boot: fails within BOOT_TIMEOUT" '[ $rc5 = 1 ] && [ $(( $(date +%s) - t )) -lt 120 ]'
check "no boot: gw.boot FAIL with the SPIKE_GUI hint" 'grep -q "^| gw.boot | FAIL | .*SPIKE_GUI=1" "$S5"'
check "gvproxy download: pinned release used" 'grep -q "^| prereq.wan | INFO | gw VM WAN: gvproxy v0.9.1 (user-space NAT, $W/bin/gvproxy-v0.9.1)" "$S5" && grep -q "downloading gvproxy v0.9.1" "$tmp/out5.log"'
check "no boot: no vfkit left" '! pgrep -f "fake-vfkit.py.*$W" >/dev/null'

# SHARE=1 (Issue #4), one app VM: the stand-in mount_nfs (test/shims) refuses resvport and
# nosymfollow; plain umount is "busy" so the -f step is used; ls of <mount>/repo hangs after the VM stops
set +e
FAKE_NO_ADDR=1 FAKE_NO_SPIKE_LOG=1 SHARE=1 SPIKE_WIRES=a SHARE_FILES=20 SHARE_HANG_TIMEOUT=3 FAKE_UMOUNT_STUCK=1 FAKE_LS_HANG=1 \
  bash "$kit/run.sh" < /dev/null > "$tmp/out6.log" 2>&1
rc6=$?
set -e
S6=$(find "$RS" -name summary.md | sort | tail -1)
R6=$(dirname "$S6")
check "no Mac address: control FAIL, no listener, hosts without it" 'grep -q "^| control.mac-listener | FAIL | no IPv4 address" "$S6" && app_env | grep -q "HOSTS=.192.168.127.1 192.168.127.254 192.168.127.2 172.31.1.1."'
check "share: title names Issue #4" 'grep -q "^# .*work folder share (Issues #3, #7, #4)" "$S6"'
check "share: paste line names Issue #4" 'grep -q "into Issue #4" "$tmp/out6.log"'
check "share: one app VM (SPIKE_WIRES=a)" 'grep -q "^| prereq.memory | INFO | .*(1 app VMs)" "$S6" && [ ! -e "$R6/vfkit-app-b.cmd" ]'
check "share: app-a has vsock 2049 + 20048 and the virtio-fs dir" 'grep -q "virtio-vsock,port=2049,socketURL=$W/run/app-a-2049.sock,connect" "$R6/vfkit-app-a.cmd" && grep -q "port=20048" "$R6/vfkit-app-a.cmd" && grep -q "virtio-fs,sharedDir=$W/vm/app-a/vfs,mountTag=spike-vfs" "$R6/vfkit-app-a.cmd"'
check "share: gw has no share devices" '! grep -q "2049\|virtio-fs" "$R6/vfkit-gw.cmd"'
check "share: app-a seed carries share/ and the canary" 'python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);f={x[\"path\"]:base64.b64decode(x[\"content\"]).decode() for x in d[\"write_files\"]};assert \"/opt/spike/share/workfs.c\" in f and \"/opt/spike/share/share-setup.sh\" in f;e=f[\"/etc/spike/env\"];assert \"SHARE=\x271\x27\" in e and \"SHARE_CANARY=\x27$W/canary\x27\" in e and \"SHARE_CANARY_REL=\x27../../../canary\x27\" in e and \"SHARE_FILES=\x2720\x27\" in e, e" "$W/vm/app-a/seed/user-data"'
check "share: guest rows from app-a" 'grep -q "^| app-a.share.server | PASS |" "$S6"'
check "share: resvport refused, then noresvport mounted (v4)" 'grep -q "^| share.mount.g4.resvport | INFO | rc 1: .*Permission denied" "$S6" && grep -q "^| share.mount.g4 | PASS | .*noresvport" "$S6"'
check "share: v3 mounted with mountport" 'grep -q "^| share.mount.g3 | PASS | .*vers=3,tcp,port=[0-9]*,mountport=[0-9]*" "$S6"'
check "share: nosymfollow refused is INFO, not FAIL" 'grep -q "^| share.mount.plain-nosymfollow | INFO |" "$S6"'
check "share: guarded link row PASS, plain shows the link" 'grep -q "^| share.g4.link.abs-dir | PASS | not visible" "$S6" && grep -q "^| share.plain.link.abs-dir | INFO | a symlink on the host" "$S6"'
check "share: plain follows to the canary (late phase too)" 'grep -q "^| share.plain.follow.abs-dir | INFO | .*canary" "$S6" && grep -q "^| share.g4.link.late-dir | PASS |" "$S6"'
check "share: rw rows from share.py check" 'grep -q "^| share.g3.rw.create | PASS |" "$S6" && grep -q "^| share.g4.rw.large | PASS |" "$S6"'
check "share: VM view rows" 'grep -q "^| share.g4.vm.edit-keeps-mode | PASS |" "$S6" && grep -q "^| share.g3.vm.chmod | PASS |" "$S6"'
check "share: bench rows for each mount" 'grep -q "^| share.bench.mac-g4 | INFO | walk_cold=.*entries=.*create=" "$S6" && grep -q "^| share.bench.mac-plain | INFO |" "$S6"'
check "share: man probe row" 'grep -q "^| share.client.man | INFO | in man mount_nfs / mount: resvport noresvport locallocks nobrowse deadtimeout; not there: nosymfollow quarantine" "$S6"'
check "share: forwarder enforce cuts off uid 0" 'grep -q "^| share.fwd.enforce.uid0 | PASS |" "$S6"'
check "share: enforce control (own uid gets a reply) and the mount round trip" 'grep -q "^| share.fwd.enforce.owner | INFO | .*: reply" "$S6" && grep -q "^| share.fwd.enforce.mount | PASS |" "$S6"'
check "share: fixtures checked before the link rows" 'grep -q "^| share.fixtures | PASS | 6 symlinks" "$S6"'
check "share: per-mount names in the VM view" 'grep -q "^| share.g3.vm-view | INFO | in the VM: mac-created-g3.txt" "$S6" && grep -q "^| share.g3.vm.edit-keeps-mode | PASS |" "$S6"'
check "share: forwarder rows" 'grep -q "^| share.fwd.2049.peers | INFO |" "$S6" && grep -q "^| share.fwd.lowport | INFO |" "$S6"'
check "share: umount busy, umount -f worked" 'grep -q "^| share.umount.g3 | PASS | .*umount -f" "$S6"'
check "share: ls hung after the VM stopped, bounded" 'grep -q "^| share.vmstop.ls | INFO | ls hung for 3s and was killed" "$S6"'
check "share: unmounted after the VM stopped" 'grep -q "^| share.vmstop.umount | PASS |" "$S6"'
check "share: nothing mounted afterwards" '[ ! -s "$W/fake-mounts" ]'
check "share: no forwarder left" '! pgrep -f "share.py fwd .*$W" >/dev/null'
# host-symlink and create-over FAIL: a local directory stands in for the mount (it takes a
# symlink, and the hidden names are not there to refuse a create)
check "share: no other FAIL in the share rows" '! grep "^| share\.[^|]* | FAIL |" "$S6" | grep -qv "^| share.g[34].\(host-symlink\|create-over\.[a-z-]*\) |"'
# a mount that will not go away: clean refuses to delete the work dir
echo "127.0.0.1:/guarded on $W/mnt/g4 (nfs, mounted by me)" >> "$W/fake-mounts"
set +e; FAKE_UMOUNT_STUCK=all bash "$kit/run.sh" clean > "$tmp/clean-stuck.log" 2>&1; set -e
check "clean refuses while something is mounted" '[ -d "$W" ] && grep -q "still mounted" "$tmp/clean-stuck.log"'

# SYNC=1 (Issue #14), one app VM: the stand-in vfkit runs the real agent on app-a's vsock 7000
# socket for a local directory; sync_check.py works on it directly (no ssh, no root: no hostile
# fixtures, no cut checks), with small sizes
bash "$kit/run.sh" clean > /dev/null 2>&1
fv=$tmp/fakevm
mkdir -p "$fv/work/repo/src" "$fv/work/repo/.git" "$fv/work/repo/node_modules/p"
for i in $(seq 30); do echo "$i" > "$fv/work/repo/src/f$i.c"; done
echo x > "$fv/work/repo/.git/HEAD"; echo x > "$fv/work/repo/node_modules/p/i.js"
ln -s src/f1.c "$fv/work/repo/link-file"; ln -s src "$fv/work/repo/link-dir"; ln -s nowhere "$fv/work/repo/src/link-dangling"
set +e
FAKE_NO_SPIKE_LOG=1 SYNC=1 SPIKE_WIRES=a FAKE_SYNC_BASE="$fv/work" SYNC_VM_EXEC="sh -c" SYNC_VM_ROOT_EXEC="sh -c" \
  SYNC_VM_ROOT="$fv/work" SYNC_VM_TRASH="$fv/work-trash" SYNC_VM_SYNC="$kit/guest/sync/sync.py" \
  SYNC_EVIL="python3 $kit/guest/sync/evil.py --stdio" SYNC_FREEZE='' SYNC_KILL_AGENT='' SYNC_STOP_VM='' \
  SYNC_FILES=250 SYNC_BIG_MB=8 SYNC_IDLE=2 bash "$kit/run.sh" < /dev/null > "$tmp/out7.log" 2>&1
set -e
S7=$(find "$RS" -name summary.md | sort | tail -1)
R7=$(dirname "$S7")
check "sync: title names Issue #14" 'grep -q "^# .*work folder sync (Issues #3, #7, #14)" "$S7" && grep -q "into Issue #14" "$tmp/out7.log"'
check "sync: app-a has vsock 7000, no share devices" 'grep -q "virtio-vsock,port=7000,socketURL=$W/run/app-a-7000.sock,connect" "$R7/vfkit-app-a.cmd" && ! grep -q "port=2049\|virtio-fs" "$R7/vfkit-app-a.cmd"'
check "sync: app-a seed carries sync/, hostile.sh and the canary" 'python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);f={x[\"path\"]:base64.b64decode(x[\"content\"]).decode() for x in d[\"write_files\"]};assert \"/opt/spike/sync/sync.py\" in f and \"/opt/spike/sync/evil.py\" in f and \"/opt/spike/share/hostile.sh\" in f;e=f[\"/etc/spike/env\"];assert \"SYNC=\x271\x27\" in e and \"SYNC_PORT=\x277000\x27\" in e and \"SYNC_CANARY=\x27$W/sync-canary\x27\" in e and \"SYNC_CANARY_REL=\x27../../../sync-canary\x27\" in e, e" "$W/vm/app-a/seed/user-data"'
check "sync: initial sync and exclusions" 'grep -q "^| sync.initial | PASS | .*: 30 files" "$S7" && grep -q "^| sync.initial.skipped | PASS | 3 entries" "$S7" && grep -q "^| sync.exclude.git | PASS |" "$S7" && grep -q "^| sync.exclude.node_modules | PASS |" "$S7"'
check "sync: conflict, mass delete, vm-to-host, evil rows" 'grep -q "^| sync.conflict.both-kept | PASS |" "$S7" && grep -q "^| sync.mass.approved-to-history | PASS |" "$S7" && grep -q "^| sync.vm-to-host.host-edit-restored | PASS |" "$S7" && grep -q "^| sync.evil.lies | PASS |" "$S7"'
check "sync: config refusals" '[ $(grep -c "^| sync.config.[a-z-]* | PASS | refused at start" "$S7") = 6 ]'
check "sync: no cut command: INFO, not FAIL" 'grep -q "^| sync.cut.freeze | INFO | not measured" "$S7"'
check "sync: a stalled put's temp file goes (agent timeout, and a new link)" 'grep -q "^| sync.cut.stalled-put | PASS |" "$S7" && grep -q "^| sync.cut.stalled-put.replaced | PASS |" "$S7"'
check "sync: deep frames refused" 'grep -q "^| sync.evil.deep | PASS |" "$S7" && grep -q "^| sync.evil.nested | PASS |" "$S7"'
check "sync: home masked" '! grep -q "$HOME/" "$S7"'
# no root here: the hostile fixtures cannot be made (hostile.* is the Mac's and sync-in-docker.sh's)
check "sync: no other FAIL in the sync rows" '! grep "^| sync\.[^|]* | FAIL |" "$S7" | grep -qv "^| sync.hostile.fixtures |"'
grep "^| sync\.[^|]* | FAIL |" "$S7" > "$tmp/sync-fails.txt" || true
check "sync: logs kept, no host process left" '[ -s "$R7/sync-folders.log" ] && ! pgrep -f "folders.py run --config $W/" >/dev/null && ! pgrep -f "sync.py agent --unix $W" >/dev/null'
chmod 555 "$W/sync/app-a-build" 2>/dev/null
check "sync: the agent left no temp files" '! find "$fv" -name ".sekimore-sync-*" | grep -q .'

# NAMES=1 (Issue #5), two app VMs: the stand-in vfkit serves test/fake-names-agent.py on each
# app VM's vsock 7100 socket; the proxy, curl (the real one) and names.py check run for real
bash "$kit/run.sh" clean > /dev/null 2>&1
set +e
FAKE_NO_SPIKE_LOG=1 NAMES=1 SPIKE_WIRES="a b" bash "$kit/run.sh" < /dev/null > "$tmp/outn.log" 2>&1
set -e
SN=$(find "$RS" -name summary.md | sort | tail -1)
RN=$(dirname "$SN")
check "names: summary line" 'grep -q "^- NAMES=1 (Issue #5)" "$SN" && grep -q "For Issue #5" "$tmp/outn.log"'
check "names: vsock 7100 on each app VM, not on gw" 'grep -q "virtio-vsock,port=7100,socketURL=$W/run/app-a-7100.sock,connect" "$RN/vfkit-app-a.cmd" && grep -q "port=7100" "$RN/vfkit-app-b.cmd" && ! grep -q "port=7100" "$RN/vfkit-gw.cmd"'
check "names: app seed carries names/ and NAMES_*" 'python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);f={x[\"path\"]:base64.b64decode(x[\"content\"]).decode() for x in d[\"write_files\"]};assert \"/opt/spike/names/names-agent.py\" in f and \"/opt/spike/names/web.conf\" in f;e=f[\"/etc/spike/env\"];assert \"NAMES=\x271\x27\" in e and \"NAMES_VSOCK=\x277100\x27\" in e and \"NAMES_PORTS=\x27web:18480\" in e, e" "$W/vm/app-b/seed/user-data"'
check "names: proxy started on 127.0.0.1" 'grep -q "^| names.proxy.start | PASS | listening on 127.0.0.1:18479 127.0.0.1:18480" "$SN"'
check "names: each name of each project by Host header" '[ $(grep -c "^| names.curl.app-[ab].\(web\|dev\|v6\) | PASS |" "$SN") = 6 ]'
check "names: routed to the right VM" 'grep -q "^| names.curl.app-b.web | PASS | .*web on app-b 18480 host=web.app-b.localhost:18480" "$SN"'
check "names: .test through the PAC proxy" '[ $(grep -c "^| names.pac.app-[ab].\(web\|dev\|v6\) | PASS |" "$SN") = 6 ] && grep -q "^| names.pac.file | PASS |" "$SN"'
check "names: refusals" 'for s in unknown-host unknown-project unknown-name wrong-port ip-host userinfo no-host two-hosts connect connect-other connect-service-port absolute-ip absolute-other absolute-on-service-port chunked two-lengths vmroot; do grep -q "^| names.deny.$s | PASS |" "$SN" || exit 1; done'
check "names: one request per proxy connection: the second never reached a VM" 'grep -q "^| names.one-request-per-connection | PASS | .*1 response(s)" "$SN" && grep -q "^GET /?one-request-check-1 " "$W/run/names-requests-app-a" && ! grep -q "one-request-check-2" "$W"/run/names-requests-*'
check "names: not on the LAN address" '[ $(grep -c "^| names.lan.[0-9]* | PASS | refused" "$SN") = 6 ]'
check "names: gw VM does not reach the proxy (gvproxy)" 'grep -q "^| names.gw-loopback | PASS |" "$SN"'
check "names: a late listener seen from the Mac" 'grep -q "^| names.detect.late | PASS | app-a: a new listener in dev on 18485 seen" "$SN" && grep -q "^| names.curl.app-a.late | PASS |" "$SN"'
check "names: parallel requests and throughput" 'grep -q "^| names.parallel | PASS | 16 requests" "$SN" && grep -q "^| names.throughput | INFO | [0-9]* Mbit/s (2.1 MB" "$SN"'
check "names: the proxy connected only to the VMs sockets, bound 127.0.0.1 only" 'grep -q "^| names.audit.connect | PASS |" "$SN" && grep -q "^| names.audit.bind | PASS | 6 binds" "$SN"'
check "names: Domain= dropped from /set by default" '[ $(grep -c "^| names.cookie-domain.app-[ab] | PASS | Set-Cookie from /set: hdr_host_only_app-[ab]=1; Path=/ hdr_project_app-[ab]=1; Path=/ hdr_domain_app-[ab]=1; Path=/ |" "$SN") = 2 ]'
check "names: guest rows and ready" 'grep -q "^| app-b.names.detect.web | PASS |" "$SN" && grep -q "^| names.app-b.ready | PASS |" "$SN"'
check "names: no FAIL in the names rows" '! grep -q "^| names\.[^|]* | FAIL |" "$SN"'
check "names: browser note written, proxy stopped" 'grep -q "web.app-b.localhost:18480/" "$RN/names-browser.md" && ! pgrep -f "names.py proxy --config $W/" >/dev/null'
check "names: no stand-in agent left" '! pgrep -f "fake-names-agent.py --unix $W" >/dev/null'
grep "^| names\.[^|]* | FAIL |" "$SN" > "$tmp/names-fails.txt" || true
# MEM=1 (Issue #8): vfkit's source (a stand-in tree with the lines vfkit-balloon.patch touches)
# is "downloaded", patched and built with shims/go; app-a runs that build with a balloon and a
# REST socket (fake-vfkit.py serves /vm/balloon), app-c gets less memory and zram; mem.py samples
# the fake vfkits (shims/pgrep, shims/footprint) through every phase
bash "$kit/run.sh" clean > /dev/null 2>&1
vs=$tmp/vfkit-src/vfkit-0.6.4
mkdir -p "$vs/pkg/rest/vf" "$vs/cmd/vfkit"
cat > "$vs/pkg/rest/rest.go" <<'GO'
package rest

// stand-in for vfkit v0.6.4's pkg/rest/rest.go: the lines around vfkit-balloon.patch's hunks
func NewServer(inspector VirtualMachineInspector, stateHandler VirtualMachineStateHandler, endpoint string) (*VFKitService, error) {
	// Handlers for the restful service.  This is where endpoints are defined.
	r.GET("/vm/state", stateHandler.GetVMState)
	r.POST("/vm/state", stateHandler.SetVMState)
	r.GET("/vm/inspect", inspector.Inspect)
	return &s, nil
}

type VirtualMachineInspector interface {
	Inspect(c *gin.Context)
}

type VirtualMachineStateHandler interface {
	GetVMState(c *gin.Context)
	SetVMState(c *gin.Context)
}
GO
echo '<plist/>' > "$vs/vf.entitlements"
tar -czf "$tmp/dl/v0.6.4.tar.gz" -C "$tmp/vfkit-src" vfkit-0.6.4
vf_sum=$(sha256sum "$tmp/dl/v0.6.4.tar.gz" | cut -d' ' -f1)
set +e
FAKE_NO_SPIKE_LOG=1 MEM=1 MEM_VFKIT_SHA256=$vf_sum MEM_HOLD=3 MEM_REACH=3 MEM_INTERVAL=0.5 MEM_CACHE_MIB=64 \
  bash "$kit/run.sh" < /dev/null > "$tmp/out8.log" 2>&1
set -e
S8=$(find "$RS" -name summary.md | sort | tail -1)
R8=$(dirname "$S8")
bv=$(find "$W/bin" -name "vfkit-balloon-v0.6.4-*" 2>/dev/null | head -n 1)
check "mem: title and paste line name Issue #8" 'grep -q "^# .*giving idle VM memory back (Issues #3, #7, #8)" "$S8" && grep -q "into Issue #8" "$tmp/out8.log"'
check "mem: vfkit built from the patched source, signed" '[ -x "$bv" ] && grep -q "^| mem.balloon.vfkit | PASS | vfkit v0.6.4 + vfkit-balloon.patch (built in [0-9]*s with go1.25.6)" "$S8" && grep -q "patching file pkg/rest/vf/balloon.go" "$R8/mem-vfkit-build.log" && [ ! -e "$W/vfkit-src" ]'
check "mem: app-a runs the build with a balloon and its REST socket" 'grep -q "^$bv " "$R8/vfkit-app-a.cmd" && grep -q -- "--device virtio-balloon --restful-uri unix://$W/run/app-a-rest.sock" "$R8/vfkit-app-a.cmd"'
check "mem: app-b and app-c, gw: stock vfkit, no balloon" '! grep -q "balloon\|restful" "$R8/vfkit-app-b.cmd" "$R8/vfkit-app-c.cmd" "$R8/vfkit-gw.cmd" && ! grep -q "^$bv" "$R8/vfkit-gw.cmd"'
check "mem: memory per VM (app-c smaller)" 'grep -q -- "--memory 3072 " "$R8/vfkit-app-b.cmd" && grep -q -- "--memory 1536 " "$R8/vfkit-app-c.cmd" && grep -q "^| prereq.memory | INFO | VMs 9728 MiB (3 app VMs)" "$S8"'
check "mem: mem-guest.sh in every app seed, zram on app-c only" '(for v in app-a app-b app-c; do python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);f={x[\"path\"]:base64.b64decode(x[\"content\"]).decode() for x in d[\"write_files\"]};assert \"/opt/spike/mem-guest.sh\" in f;e=f[\"/etc/spike/env\"];assert (\"MEM_ZRAM=\x271\x27\" in e)==(sys.argv[2]==\"app-c\"), e" "$W/vm/$v/seed/user-data" $v || exit 1; done)'
check "mem: the launcher recorded each VM's process, one at a time" '[ $(grep -c ": VirtualMachine process [0-9]*$" "$R8/launcher.log") = 4 ] && grep -q "^| mem.app-c.xpc | INFO | VirtualMachine process [0-9]*" "$S8" && grep -q "^| mem.vz-xpc.app-a | INFO | RSS [0-9]* MiB, Footprint: 1463 MB (pid" "$S8"'
check "mem: guest info rows (balloon features)" 'grep -q "^| mem.app-a.guest.balloon | INFO | virtio4 driver virtio_balloon; negotiated: MUST_TELL_HOST DEFLATE_ON_OOM; not: .*REPORTING" "$S8" && grep -q "^| mem.app-b.guest.balloon | INFO | no virtio balloon device" "$S8"'
check "mem: boot sample and setup peak per VM" 'grep -q "^| mem.app-b.boot | INFO | RSS [0-9]* MiB, footprint 1463 MB (first sample after" "$S8" && grep -q "^| mem.gw.setup | INFO | peak footprint 1463 MB, peak RSS [0-9]* MiB over" "$S8"'
check "mem: every phase has a host row and the guest state" '(for ph in idle cache drop reload balloon restore; do grep -q "^| mem.app-a.$ph | INFO | host: RSS [0-9]* MiB, footprint [0-9]* MB at the end; footprint .* within [0-9]* MB of the end after [0-9]*s. guest MiB: total 2916, .*balloon 0 MiB" "$S8" || { echo "no $ph"; exit 1; }; done)'
check "mem: guest loads timed in every app VM" 'grep -q "^| mem.app-c.prep.guest | INFO | prep 64: 5.1s to write 64 MiB" "$S8" && grep -q "^| mem.app-b.reload.guest | INFO | load: 0.4s" "$S8" && grep -q "^| mem.app-a.drop.guest | INFO | drop: 0.2s" "$S8"'
check "mem: balloon set through the REST socket" 'grep -q "^| mem.app-a.balloon.before | INFO | GET /vm/balloon: {\"targetBytes\": 3221225472}" "$S8" && grep -q "^| mem.app-a.balloon.set | INFO | target 1024 MiB: {\"targetBytes\": 1073741824}" "$S8" && grep -q "^| mem.app-a.restore.set | INFO | target 3072 MiB" "$S8"'
check "mem: the guest's balloon followed (not reached: INFO; restore: reached)" 'grep -q "^| mem.app-a.balloon.guest-balloon | INFO | the guest balloon holds 0 MiB, not within 64 MiB of 2048 after 3s" "$S8" && grep -q "^| mem.app-a.restore.guest-balloon | INFO | the guest balloon holds 0 MiB after [0-9]*s" "$S8"'
check "mem: change rows (the fake footprint follows the target)" 'grep -q "^| mem.change.balloon | INFO | end of reload -> end of balloon: app-a footprint -439 MB (to 1024), RSS [-+][0-9]* MiB; app-b footprint +0 MB" "$S8" && grep -q "^| mem.change.drop | INFO | end of cache -> end of drop: app-a footprint +0 MB" "$S8"'
check "mem: samples kept, sampler and REST socket gone" '[ $(grep -c "	app-a	balloon	" "$R8/mem-samples.tsv") -ge 2 ] && ! pgrep -f "mem.py sample --work $W" >/dev/null && [ ! -e "$W/run/app-a-rest.sock" ]'
grep "^| [^|]* | FAIL |" "$S8" > "$tmp/mem-fails.txt" || true
check "mem: only app-b's canned FAIL rows" '! grep -v "^| app-b\.\(done\|dev.nested.allow\) | FAIL |" "$tmp/mem-fails.txt" | grep -q .'
# the build is cached per patch
set +e; FAKE_NO_SPIKE_LOG=1 MEM=1 MEM_VFKIT_SHA256=0000 MEM_HOLD=1 MEM_REACH=1 MEM_INTERVAL=0.5 MEM_CACHE_MIB=64 SPIKE_WIRES=a \
  bash "$kit/run.sh" < /dev/null > "$tmp/out9.log" 2>&1; set -e
S9=$(find "$RS" -name summary.md | sort | tail -1)
check "mem: second run uses the cached build" 'grep -q "^| mem.balloon.vfkit | PASS | .*(cached $bv)" "$S9"'
check "mem: one app VM: no app-b, app-c rows" 'grep -q "^| mem.roles | INFO | app-a: virtio-balloon; the others" "$S9" && ! grep -q "^| mem.app-[bc]" "$S9"'
# go too old, and go.dev's list has another sha256: no build, the balloon rows are not measured
bash "$kit/run.sh" clean > /dev/null 2>&1
printf '[{"version": "go1.25.6", "files": [{"filename": "go1.25.6.darwin-arm64.tar.gz", "sha256": "%s"}]}]\n' "$(printf 0%.0s $(seq 64))" > "$tmp/dl/?mode=json&include=all"
printf 'not go' > "$tmp/dl/go1.25.6.darwin-arm64.tar.gz"
set +e; FAKE_GO_OLD=1 FAKE_NO_SPIKE_LOG=1 MEM=1 MEM_VFKIT_SHA256=$vf_sum MEM_HOLD=1 MEM_REACH=1 MEM_INTERVAL=0.5 MEM_CACHE_MIB=64 SPIKE_WIRES=a \
  bash "$kit/run.sh" < /dev/null > "$tmp/out10.log" 2>&1; set -e
S10=$(find "$RS" -name summary.md | sort | tail -1)
R10=$(dirname "$S10")
check "mem: go download with a wrong sha256 refused, nothing built" 'grep -q "^| mem.balloon.vfkit | INFO | no balloon target control (no go 1.25.6+: go1.25.6.darwin-arm64.tar.gz sha256 mismatch" "$S10" && ! ls "$W"/bin/vfkit-balloon-* >/dev/null 2>&1 && [ ! -e "$W/go-sdk/go" ]'
check "mem: without the build app-a has the device, no REST socket" 'grep -q -- "--device virtio-balloon" "$R10/vfkit-app-a.cmd" && ! grep -q "restful" "$R10/vfkit-app-a.cmd" && ! grep -q "^[^ ]*vfkit-balloon" "$R10/vfkit-app-a.cmd"'
check "mem: balloon not measured, the other phases still are" 'grep -q "^| mem.app-a.balloon | INFO | not measured: no go 1.25.6+" "$S10" && grep -q "^| mem.app-a.drop | INFO | host: RSS" "$S10"'
set +e; FAKE_GO_FAIL=1 FAKE_NO_SPIKE_LOG=1 MEM=1 MEM_VFKIT_SHA256=$vf_sum MEM_HOLD=1 MEM_REACH=1 MEM_INTERVAL=0.5 MEM_CACHE_MIB=64 SPIKE_WIRES=a \
  bash "$kit/run.sh" < /dev/null > "$tmp/out11.log" 2>&1; set -e
S11=$(find "$RS" -name summary.md | sort | tail -1)
check "mem: a failed go build is an INFO row with go's last line" 'grep -q "^| mem.balloon.vfkit | INFO | no balloon target control (go build failed: pkg/rest/vf/balloon.go:9:2: fake compile error)" "$S11"'
set +e; MEM=1 SYNC=1 bash "$kit/run.sh" < /dev/null > "$tmp/out12.log" 2>&1; rc12=$?; set -e
check "mem: not together with SYNC=1" '[ $rc12 = 1 ] && grep -q "MEM=1 runs alone" "$tmp/out12.log"'
set +e; MEM=1 NAMES=1 bash "$kit/run.sh" < /dev/null > "$tmp/out13.log" 2>&1; rc13=$?; set -e
check "mem: not together with NAMES=1" '[ $rc13 = 1 ] && grep -q "MEM=1 runs alone" "$tmp/out13.log"'

# SUSPEND=1 (Issue #26), one app VM: vfkit-suspend.patch is applied to the stand-in source tree
# (extended with the old side of its hunks) and built with shims/go; app-a's stand-in vfkit saves
# (state file, SIGSTOP of the real guest agent behind its vsock proxy, exit) and the launcher
# restores it from the file on the same cable end; test/fake-vm-exec.sh stands in for ssh
bash "$kit/run.sh" clean > /dev/null 2>&1
python3 - "$kit/vfkit-suspend.patch" "$vs" <<'PY'
import os, re, sys
# each file the patch changes: the old side of its hunks, one after the other (patch finds them by
# their context; the line numbers do not matter). rest.go: the MEM=1 stand-in already has them.
cur, out = None, {}
for ln in open(sys.argv[1]).read().split("\n"):
    m = re.match(r"^--- a/(\S+)", ln)
    if m:
        cur = m.group(1)
        continue
    if cur is None or ln.startswith("+++ ") or ln.startswith("@@"):
        continue
    if ln.startswith(" ") or ln.startswith("-"):
        out.setdefault(cur, []).append(ln[1:])
for f, lines in out.items():
    p = os.path.join(sys.argv[2], f)
    if f == "pkg/rest/rest.go" or not lines:
        continue
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as fh:
        fh.write("\n".join(lines) + "\n")
PY
tar -czf "$tmp/dl/v0.6.4.tar.gz" -C "$tmp/vfkit-src" vfkit-0.6.4
vf_sum=$(sha256sum "$tmp/dl/v0.6.4.tar.gz" | cut -d' ' -f1)
sv=$tmp/suspend-vm
mkdir -p "$sv/work/repo"
echo hello > "$sv/work/repo/README"
fx=$here/fake-vm-exec.sh
set +e
FAKE_NO_SPIKE_LOG=1 SUSPEND=1 MEM_VFKIT_SHA256=$vf_sum FAKE_SYNC_BASE="$sv/work" SUSPEND_VM_ROOT="$sv/work" \
  SUSPEND_VM_EXEC="$fx vm" SUSPEND_VM_ROOT_EXEC="$fx root" SUSPEND_DEV_EXEC="$fx dev" SUSPEND_VM_SYNC="$kit/guest/sync/sync.py" \
  SUSPEND_HOLD=4 SUSPEND_CLOCK_WAIT=1 bash "$kit/run.sh" < /dev/null > "$tmp/outs.log" 2>&1
rcs=$?
set -e
pkill -KILL -f "sync.py agent --unix $W/run/" 2>/dev/null || true
SS=$(find "$RS" -name summary.md | sort | tail -1)
RSS=$(dirname "$SS")
sb=$(find "$W/bin" -name "vfkit-suspend-v0.6.4-*" 2>/dev/null | head -n 1)
check "suspend: exit 0, title and paste line name Issue #26" '[ $rcs = 0 ] && grep -q "^# sekimore-vm spike: suspend and resume a zone VM (Issues #3, #7, #26)" "$SS" && grep -q "into Issue #26" "$tmp/outs.log"'
check "suspend: one wire, app-a only" 'grep -q "^| prereq.memory | INFO | VMs 5120 MiB (1 app VMs)" "$SS" && [ ! -e "$RSS/vfkit-app-b.cmd" ]'
check "suspend: vfkit built from the patched source" '[ -x "$sb" ] && grep -q "^| suspend.vfkit | PASS | vfkit v0.6.4 + vfkit-suspend.patch (built in [0-9]*s with go1.25.6)" "$SS" && grep -q "patching file pkg/rest/vf/save.go" "$RSS/suspend-vfkit-build.log"'
check "suspend: app-a runs it with the REST socket and its machine id, no virtio-rng; gw stock" 'head -n 1 "$RSS/vfkit-app-a.cmd" | grep -q "^$sb .*--restful-uri unix://$W/run/app-a-rest.sock --machine-id $W/vm/app-a/machine-id" && ! head -n 1 "$RSS/vfkit-app-a.cmd" | grep -q "virtio-rng\|restore-from" && grep -q "virtio-rng" "$RSS/vfkit-gw.cmd" && ! grep -q "^$sb" "$RSS/vfkit-gw.cmd"'
check "suspend: the restores keep the EFI store and the machine id" '[ $(grep -c -- "--restore-from $W/vm/app-a/suspend.vzstate" "$RSS/vfkit-app-a.cmd") = 2 ] && ! grep -- "--restore-from" "$RSS/vfkit-app-a.cmd" | grep -q "efi-vars,create" && head -n 1 "$RSS/vfkit-app-a.cmd" | grep -q "efi-vars,create"'
check "suspend: the launcher restored app-a twice on the same cable end" '[ $(grep -c "restored app-a pid" "$RSS/launcher.log") = 2 ] && [ $(grep -o "mac 02:5e:c0:00:01:02 ok (inode [0-9]*)" "$RSS/vfkit-app-a.log" | sort -u | wc -l) = 1 ] && [ $(grep -c "mac 02:5e:c0:00:01:02 ok" "$RSS/vfkit-app-a.log") = 3 ]'
check "suspend: the launcher reports the frames from the gw VM it dropped while app-a was down" 'grep -q "frames from the gw VM dropped while it was down" "$RSS/launcher.log"'
check "suspend: validate, sync start, nested start" 'grep -q "^| suspend.validate | PASS |" "$SS" && grep -q "^| suspend.sync.start | PASS |" "$SS" && grep -q "^| suspend.nested.start | PASS |" "$SS"'
for c in 1 2; do
  check "suspend: cycle $c rows" 'for r in sync.before save memory resume clock.corrected wire ssh.dev vsock.sync sync docker nested.wire; do grep -q "^| suspend.c'$c'.$r | PASS |" "$SS" || { echo "  no PASS for suspend.c'$c'.$r"; exit 1; }; done'
done
check "suspend: state file size, the process gone, ready time" 'grep -q "^| suspend.c1.state-file | INFO | 3 MiB for a VM of 3072 MiB (guest used 812 MiB before)" "$SS" && grep -q "^| suspend.c2.memory | PASS | the VirtualMachine process (pid [0-9]*, footprint 1463 MB before) exited" "$SS" && grep -q "^| suspend.c1.resume | PASS | ready (a new ssh over vsock) [0-9.]*s after the restore was asked; vz: restored in 812 ms, resumed in 3 ms" "$SS"'
check "suspend: while suspended no ssh; the old session ends" 'grep -q "^| suspend.c1.suspended.ssh | INFO | a new ssh while suspended: fails (rc 255)" "$SS" && grep -q "^| suspend.c2.ssh.existing | INFO | the ssh session opened before the suspend ended with rc 255" "$SS"'
check "suspend: the host changes made while suspended are in the VM, once" '[ "$(cat "$sv/work/suspend/c2/host-during-3.txt")" = "c2 host-during 3" ] && [ ! -e "$sv/work/suspend/c1/host-before-2.txt" ] && ! find "$sv/work" "$W/sync/app-a" -name "*.sync-conflict-*" | grep -q .'
check "suspend: no FAIL rows" '! grep -q "^| [^|]* | FAIL |" "$SS"'
check "suspend: no sync check, no host process left" '! grep -q "^| sync\.\(initial\|conflict\)" "$SS" && ! pgrep -f "folders.py run --config $W/" >/dev/null && ! pgrep -f "suspend_check.py --work $W" >/dev/null'
# vz says no: the run stops right after the app VMs start, before the guest setup
bash "$kit/run.sh" clean > /dev/null 2>&1
set +e
FAKE_NO_SPIKE_LOG=1 SUSPEND=1 MEM_VFKIT_SHA256=$vf_sum FAKE_SYNC_BASE="$sv/work" \
  FAKE_SAVE_SUPPORT="no: Error Domain=VZErrorDomain Code=2 \\\"Invalid virtual machine configuration.\\\"" \
  bash "$kit/run.sh" < /dev/null > "$tmp/outs5.log" 2>&1
rcs5=$?
set -e
pkill -KILL -f "sync.py agent --unix $W/run/" 2>/dev/null || true
SS5=$(find "$RS" -name summary.md | sort | tail -1)
check "suspend: vz refuses to save: FAIL row with its error, stopped before the guest setup" '[ $rcs5 = 1 ] && [ "$SS5" != "$SS" ] && grep -q "^| suspend.validate | FAIL | vz: no: Error Domain=VZErrorDomain Code=2" "$SS5" && ! grep -q "^| app-a.done |" "$SS5" && ! grep -q "^| suspend.c1" "$SS5"'
set +e; SUSPEND=1 SYNC=1 bash "$kit/run.sh" < /dev/null > "$tmp/outs2.log" 2>&1; rcs2=$?
SUSPEND=1 MEM=1 bash "$kit/run.sh" < /dev/null > "$tmp/outs3.log" 2>&1; rcs3=$?
SUSPEND=1 FAKE_MACOS=13.6 bash "$kit/run.sh" < /dev/null > "$tmp/outs4.log" 2>&1; rcs4=$?; set -e
check "suspend: refused together with SYNC=1 and MEM=1" '[ $rcs2 = 1 ] && grep -q "SUSPEND=1 runs alone (not with SYNC=1)" "$tmp/outs2.log" && [ $rcs3 = 1 ] && grep -q "SUSPEND=1 runs alone (not with MEM=1)" "$tmp/outs3.log"'
check "suspend: refused before macOS 14" '[ $rcs4 = 1 ] && grep -q "SUSPEND=1 needs macOS 14 or newer" "$tmp/outs4.log"'

# HUMAN=1 (Issue #9): stand-ins for the three VMs: a local directory as the agent's work folder
# (sh -c), test/human-shims/docker for the build VM's and the human VM's docker
bash "$kit/run.sh" clean > /dev/null 2>&1
hs=$here/human-shims
human_env() {
  env FAKE_NO_SPIKE_LOG=1 HUMAN=1 HUMAN_DEF_PATH="$tmp/agent/env" HUMAN_AGENT_EXEC="sh -c" \
    HUMAN_BUILD_EXEC="env PATH=$hs:$PATH FAKE_DOCKER_STATE=$tmp/fd-build sh -c" \
    HUMAN_HUMAN_EXEC="env PATH=$hs:$PATH FAKE_DOCKER_STATE=$tmp/fd-human sh -c" "$@"
}
set +e
human_env HUMAN_AUTO_APPROVE=1 bash "$kit/run.sh" < /dev/null > "$tmp/outh1.log" 2>&1
set -e
SH=$(find "$RS" -name summary.md | sort | tail -1)
RH=$(dirname "$SH")
gw_env() { python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);print(base64.b64decode([f for f in d[\"write_files\"] if f[\"path\"]==\"/etc/spike/env\"][0][\"content\"]).decode())" "$W/vm/gw/seed/user-data"; }
check "human: title and paste line name Issue #9" 'grep -q "^# .*human VM.s environment (Issues #3, #7, #9)" "$SH" && grep -q "into Issue #9" "$tmp/outh1.log"'
check "human: auto-approval is marked in the summary" 'grep -q "^| prereq.human | INFO | .*WITHOUT ASKING (HUMAN_AUTO_APPROVE=1, for tests only)" "$SH" && grep -q "^| human.v1.approve | PASS | approved by HUMAN_AUTO_APPROVE=1 (TEST ONLY)" "$SH"'
check "human: wire b's gateway gets the person's domain" 'gw_env | grep -q "^WIRE_b_EXTRA=.www.debian.org.$" && ! gw_env | grep -q "WIRE_[ac]_EXTRA"'
check "human: v1 built in app-c, run in app-b" 'grep -q "^| human.v1.build | PASS | built from the approved copy in the app-c" "$SH" && grep -q "^| human.v1.deploy | PASS | .*in the app-b" "$SH" && grep -q "^| human.v1.marker | PASS |" "$SH"'
check "human: build and run network rows" 'grep -q "^| human.net.build | PASS | .*was blocked" "$SH" && grep -q "^| human.net.run | PASS |" "$SH"'
check "human: v2 approved, toctou uses the approved copy" 'grep -q "^| human.v2.marker | PASS |" "$SH" && grep -q "^| human.toctou.built-approved-copy | PASS |" "$SH"'
check "human: unreviewed and refused changes are not built" 'grep -q "^| human.unreviewed.build | PASS | .*is not approved" "$SH" && grep -q "^| human.v3.rules | PASS | 1 refused fetch-exec" "$SH" && grep -q "^| human.v3.build | PASS |" "$SH" && grep -q "^| human.unapproved.unchanged | PASS |" "$SH"'
check "human: a tampered stored copy is refused" 'grep -q "^| human.store.tampered | PASS | .*changed after approval" "$SH"'
check "human: no human FAIL row" '! grep -q "^| human\.[^|]* | FAIL |" "$SH" && [ $(grep -c "^| human\." "$SH") -ge 30 ]'
check "human: approval screens and logs kept" 'grep -q "TEST ONLY" "$RH/human/review-v1.txt" && grep -q "Refused by" "$RH/human/review-v3.txt" && [ -s "$RH/human/approvals.jsonl" ]'
# without HUMAN_AUTO_APPROVE and without a terminal the answer is N: nothing is built
bash "$kit/run.sh" clean > /dev/null 2>&1
set +e; human_env bash "$kit/run.sh" < /dev/null > "$tmp/outh2.log" 2>&1; set -e
SH2=$(find "$RS" -name summary.md | sort | tail -1)
check "human: no terminal, no auto: declined, nothing built" 'grep -q "^| human.v1.approve | INFO | the person declined (or no terminal)" "$SH2" && ! grep -q "^| human.v1.build |" "$SH2" && grep -q "^| prereq.human | INFO | HUMAN=1: you will be asked" "$SH2"'
set +e; HUMAN=1 SYNC=1 bash "$kit/run.sh" < /dev/null > "$tmp/outh3.log" 2>&1; rch3=$?; set -e
check "human: refused together with SYNC=1" '[ $rch3 = 1 ] && grep -q "HUMAN=1 and SYNC=1" "$tmp/outh3.log"'
set +e; HUMAN=1 SPIKE_WIRES="a b" bash "$kit/run.sh" < /dev/null > "$tmp/outh4.log" 2>&1; rch4=$?; set -e
check "human: needs app-c" '[ $rch4 = 1 ] && grep -q "HUMAN=1 needs app-a, app-b and app-c" "$tmp/outh4.log"'
set +e; HUMAN=1 MEM=1 bash "$kit/run.sh" < /dev/null > "$tmp/outh5.log" 2>&1; rch5=$?; set -e
check "human: refused together with MEM=1" '[ $rch5 = 1 ] && grep -q "HUMAN=1 and MEM=1" "$tmp/outh5.log"'
set +e; HUMAN=1 NAMES=1 bash "$kit/run.sh" < /dev/null > "$tmp/outh6.log" 2>&1; rch6=$?; set -e
check "human: refused together with NAMES=1" '[ $rch6 = 1 ] && grep -q "HUMAN=1 and NAMES=1" "$tmp/outh6.log"'

# IMAGE=1 (Issue #24): test/image-fixture.py's fake debs, snapshot mirror and registry on
# 127.0.0.1 (curl's shim lets those through); a lock made from them (image.py lock); setup with
# the stand-in builder VM (fake-vfkit.py); two boots, the second after a setup from the cache
for v in SHARE SYNC NAMES MEM HUMAN; do
  set +e; env IMAGE=1 "$v=1" bash "$kit/run.sh" < /dev/null > "$tmp/outi-$v.log" 2>&1; rci=$?; set -e
  check "image: refused together with $v=1" '[ $rci = 1 ] && grep -q "IMAGE=1 runs alone (not with $v=1)" "$tmp/outi-$v.log"'
done
python3 "$here/image-fixture.py" make "$tmp/imgfx"
python3 "$here/image-fixture.py" serve "$tmp/imgfx" "$tmp/imgfx.port" &
fxp=$!
for _ in $(seq 50); do [ -s "$tmp/imgfx.port" ] && break; sleep 0.1; done
fx=http://127.0.0.1:$(cat "$tmp/imgfx.port")
export IMAGE_SNAPSHOT_URL=$fx/archive/debian IMAGE_REGISTRY=$fx IMAGE_DEB_MIRRORS="$fx/debian $fx/archive/debian/{snapshot}"
python3 "$kit/image.py" lock --pins "$tmp/imgfx/pins.json" --uris "builder=$tmp/imgfx/builder.uris" \
  --uris "zone=$tmp/imgfx/zone.uris" --out "$tmp/imgfx/lock.json" > "$tmp/imgfx/lock.out" 2>&1
check "image: lock from the snapshot-shaped mirror" 'grep -q "wrote .*: 5 packages" "$tmp/imgfx/lock.out"'
key=$(python3 "$kit/image.py" key --lock "$tmp/imgfx/lock.json")
set +e
IMAGE=1 IMAGE_LOCK=$tmp/imgfx/lock.json IMAGE_IDLE=1 SPIKE_WIRES="a b" bash "$kit/run.sh" < /dev/null > "$tmp/outi.log" 2>&1
rci=$?
set -e
SI=$(find "$RS" -name summary.md | sort | tail -1)
RI=$(dirname "$SI")
check "image: exit 0" '[ $rci = 0 ]'
check "image: title and paste line name Issue #24" 'grep -q "^# .*the tuned VM image, assembled once and cached (Issue #24)" "$SI" && grep -q "into Issue #24" "$tmp/outi.log" && grep -q "^- VM image: tuned, $key from lock.json (Debian snapshot 20990101T000000Z), based on Debian" "$SI"'
check "image: first setup downloads, checks and builds" 'grep -q "^| setup1.image.download | PASS | 8 files checked by sha256: 0.0 MB downloaded in [0-9]*s, 0.0 MB were in the cache" "$SI" && grep -q "^| setup1.build.rootfs | PASS | 152 packages" "$SI" && grep -q "^| setup1.image.build | PASS | builder VM" "$SI" && grep -q "^| setup1.image.setup | PASS | assembled $key in " "$SI"'
check "image: the initrds (boot: virtio_blk and ext4 with their deps)" 'grep -q "^| setup1.image.initrd | PASS | kernel Image .* (modules virtio_blk jbd2 mbcache crc16 crc32c_generic ext4)" "$SI"'
check "image: second setup from the cache" 'grep -q "^| setup2.image.setup | PASS | cached $key: no download, no build" "$SI" && ! grep -q "^| setup2.image.download" "$SI"'
check "image: the builder VM's command line" 'grep -q -- "--bootloader linux,kernel=$W/tuned/$key/Image,initrd=$W/tuned/$key/builder.cpio,cmdline=console=hvc0 quiet sekimore.build=1 " "$RI/setup1-build.cmd"'
check "image: builder initrd removed after the build" '[ ! -e "$W/tuned/$key/builder.cpio" ] && [ -f "$W/tuned/$key/done" ]'
check "image: every VM boots the kernel with boot.cpio and three disks" 'grep -q -- "--bootloader linux,kernel=$W/tuned/$key/Image,initrd=$W/tuned/$key/boot.cpio,cmdline=console=hvc0 root=/dev/vda rw quiet --device virtio-blk,path=$W/vm/gw/root.raw,deviceId=sekimore-root --device virtio-blk,path=$W/vm/gw/config.tar,deviceId=sekimore-config --device virtio-blk,path=$W/vm/gw/data.raw,deviceId=sekimore-data" "$RI/vfkit-gw.cmd" && grep -q "virtio-vsock,port=1024,socketURL=$W/run/app-b-1024.sock,connect" "$RI/vfkit-app-b.cmd"'
check "image: ready rows per boot and VM" '(for b in 1 2; do for v in gw app-a app-b; do grep -q "^| boot$b.$v.ready | PASS | [0-9.]*s after its vfkit started (guest uptime [0-9.]*s)" "$SI" || exit 1; done; done)'
check "image: guest agent answers ready" 'grep -q "^| boot1.gw.guest-agent | PASS | vsock 1024 .ready. -> .ready 2.31." "$SI" && grep -q "^| boot2.app-b.guest-agent | PASS | vsock 1024 .ready. -> .ready 1.20." "$SI"'
check "image: initrd and guest rows by boot" 'grep -q "^| boot1.gw.initrd | INFO | root mounted, systemd started at guest uptime 0.42s" "$SI" && grep -q "^| boot2.app-a.allow | PASS |" "$SI" && grep -q "^| boot1.gw.config | PASS |" "$SI"'
check "image: idle memory per VM, host and guest" 'grep -q "^| boot1.mem.vz-xpc.gw | INFO | RSS [0-9]* MiB, Footprint: 1463 MB.* after 1s idle" "$SI" && grep -q "^| boot2.mem.guest.app-b | INFO | used 512 MiB" "$SI"'
check "image: serial logs kept per boot" '[ -s "$RI/serial-gw-boot1.log" ] && [ -s "$RI/serial-app-b-boot2.log" ]'
check "image: no FAIL, no vfkit or gvproxy left" '! grep -q "^| [^|]* | FAIL |" "$SI" && ! pgrep -f "fake-vfkit.py.*$W" >/dev/null && ! pgrep -f "fake-gvproxy.py -config $W" >/dev/null'
# a build that fails: FAIL rows, exit 1, nothing cached
set +e
FAKE_BUILD_FAIL=1 IMAGE=1 IMAGE_LOCK=$tmp/imgfx/lock.json IMAGE_CACHE=$tmp/cache-fail SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outi2.log" 2>&1
rci2=$?
set -e
SI2=$(find "$RS" -name summary.md | sort | tail -1)
check "image: a failed build is a FAIL and nothing is cached" '[ $rci2 = 1 ] && grep -q "^| setup1.image.build | FAIL | builder VM exit 1" "$SI2" && grep -q "^| setup1.build.mmdebstrap | FAIL |" "$SI2" && [ ! -e "$tmp/cache-fail/$key/done" ]'
# the builder exits 0 but writes no filesystem: FAIL, nothing cached
set +e
FAKE_BUILD_EMPTY=1 IMAGE=1 IMAGE_LOCK=$tmp/imgfx/lock.json IMAGE_CACHE=$tmp/cache-empty SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outi4.log" 2>&1
rci4=$?
set -e
SI4=$(find "$RS" -name summary.md | sort | tail -1)
check "image: a build without ext4 is a FAIL and nothing is cached" '[ $rci4 = 1 ] && grep -q "^| setup1.image.build | FAIL | builder VM exit 0 but no ext4 filesystem on gw.raw app.raw" "$SI4" && [ ! -e "$tmp/cache-empty/$key/done" ]'
# a cache dir that is not ours: refused, nothing deleted
mkdir -p "$tmp/notcache/debs" && touch "$tmp/notcache/debs/keep"
set +e
IMAGE=1 IMAGE_LOCK=$tmp/imgfx/lock.json IMAGE_CACHE=$tmp/notcache SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outi5.log" 2>&1
rci5=$?
set -e
check "image: a folder that is not an image cache is refused, nothing deleted" '[ $rci5 != 0 ] && [ -f "$tmp/notcache/debs/keep" ] && grep -q "is not an image cache" "$tmp/outi5.log"'
# no network and nothing cached: setup says so
set +e
IMAGE_DEB_MIRRORS=http://127.0.0.1:9/debian IMAGE_REGISTRY=http://127.0.0.1:9 IMAGE=1 IMAGE_LOCK=$tmp/imgfx/lock.json \
  IMAGE_CACHE=$tmp/cache-off SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outi3.log" 2>&1
rci3=$?
set -e
SI3=$(find "$RS" -name summary.md | sort | tail -1)
check "image: offline without a cache: download FAIL that says why" '[ $rci3 = 1 ] && grep -q "^| setup1.image.download | FAIL | .*setup needs the network once" "$SI3"'
kill "$fxp" 2>/dev/null || true
unset IMAGE_SNAPSHOT_URL IMAGE_REGISTRY IMAGE_DEB_MIRRORS
# GITSYNC=1 (Issue #25): the wiring only (gitsync_check.py itself runs in test/gitsync-in-docker.sh):
# devices and seeds of app-a (sandbox VM) and app-b (trusted VM), the title, and the refusals.
# The stand-in VMs never report gitsync ready unless test/fake-vfkit.py says so: then the rows
# below need a fixture, which the stand-in exec (GITSYNC_*_EXEC) cannot give.
bash "$kit/run.sh" clean > /dev/null 2>&1
set +e
FAKE_NO_SPIKE_LOG=1 GITSYNC=1 GITSHARE=0 SPIKE_WIRES="a b" GITSYNC_SANDBOX_EXEC="false" GITSYNC_TRUSTED_EXEC="false" \
  bash "$kit/run.sh" < /dev/null > "$tmp/outg1.log" 2>&1
set -e
SG=$(find "$RS" -name summary.md | sort | tail -1)
RG=$(dirname "$SG")
seed_files() { python3 -c "import json,sys;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);print(chr(10).join(f[\"path\"] for f in d[\"write_files\"]))" "$W/vm/$1/seed/user-data"; }
seed_env() { python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);print(base64.b64decode([f for f in d[\"write_files\"] if f[\"path\"]==\"/etc/spike/env\"][0][\"content\"]).decode())" "$W/vm/$1/seed/user-data"; }
check "gitsync: title and paste line name Issue #25" 'grep -q "^# .*git over the work folder sync (Issues #3, #7, #25)" "$SG" && grep -q "into Issue #25" "$tmp/outg1.log"'
check "gitsync: prereq row" 'grep -q "^| prereq.gitsync | INFO | GITSYNC=1: app-a (sandbox VM) and app-b (trusted VM)" "$SG"'
check "gitsync: one Mac folder over virtio-fs in both VMs" 'grep -q "virtio-fs,sharedDir=$W/vm/gitsync-vfs,mountTag=spike-gitvfs" "$RG/vfkit-app-a.cmd" && grep -q "virtio-fs,sharedDir=$W/vm/gitsync-vfs,mountTag=spike-gitvfs" "$RG/vfkit-app-b.cmd"'
check "gitsync: nfsd and watcher vsock in app-a, their relay sockets in app-b" 'grep -q "virtio-vsock,port=2049,socketURL=$W/run/app-a-2049.sock,connect" "$RG/vfkit-app-a.cmd" && grep -q "virtio-vsock,port=7999,socketURL=$W/run/app-a-7999.sock,connect" "$RG/vfkit-app-a.cmd" && grep -q "virtio-vsock,port=2049,socketURL=$W/run/app-b-nfs.sock\( \|$\)" "$RG/vfkit-app-b.cmd" && grep -q "virtio-vsock,port=7999,socketURL=$W/run/app-b-watch.sock\( \|$\)" "$RG/vfkit-app-b.cmd"'
gs_seeded() { for f in gitsync-setup.sh gitsync-fixture.sh gitsync-inspect.py sync.py; do seed_files "$1" | grep -q "^/opt/spike/sync/$f$" || return 1; done; }
check "gitsync: both seeds carry the guest scripts and their role" 'gs_seeded app-a && gs_seeded app-b && seed_env app-a | grep -q "^GITSYNC_ROLE=.sandbox.$" && seed_env app-b | grep -q "^GITSYNC_ROLE=.trusted.$"'
check "gitsync: a VM not ready is a FAIL row, nothing else runs" 'grep -q "^| gitsync.setup | FAIL | app-a is not ready" "$SG" || grep -q "^| gitsync.fixture.copy | FAIL |" "$SG"'
check "gitsync: no host process left" '! pgrep -f "folders.py run --config $W/gitsync/" >/dev/null && ! pgrep -f "gitsync_check.py .*--work $W/gitsync" >/dev/null'
for m in SHARE SYNC NAMES MEM HUMAN; do
  set +e; env GITSYNC=1 "$m=1" bash "$kit/run.sh" < /dev/null > "$tmp/outg-$m.log" 2>&1; rcg=$?; set -e
  check "gitsync: refused together with $m=1" '[ $rcg = 1 ] && grep -q "GITSYNC=1 and $m=1: run one at a time" "$tmp/outg-$m.log"'
done
set +e; GITSYNC=1 SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outg2.log" 2>&1; rcg=$?; set -e
check "gitsync: needs app-a and app-b" '[ $rcg = 1 ] && grep -q "GITSYNC=1 needs app-a (sandbox VM) and app-b (trusted VM)" "$tmp/outg2.log"'
# ONEVM=1 (Issue #29): the zone VM gets the cables of wires a and b, the solo VM wire c; the
# stand-in ssh answers bench.sh (sandbox slower, its build x1.8) and the guests' memory
bash "$kit/run.sh" clean > /dev/null 2>&1
set +e; FAKE_NO_SPIKE_LOG=1 ONEVM=1 bash "$kit/run.sh" < /dev/null > "$tmp/outo1.log" 2>&1; rco1=$?; set -e
RO=$(find "$RS" -mindepth 1 -maxdepth 1 -type d | sort | tail -1)
SO=$RO/summary.md
check "onevm: exit 1 (the bench row FAILs)" '[ $rco1 = 1 ]'
check "onevm: title and prereq row" 'grep -q "^# sekimore-vm spike: both zones as two unprivileged containers in one VM (Issue #29)" "$SO" && grep -q "^| prereq.onevm | INFO |" "$SO" && grep -q "^| prereq.memory | INFO | VMs 10240 MiB (gw, zone 4096, solo 4096)" "$SO"'
check "onevm: zone and solo boot and finish" 'grep -q "^| zone.boot | PASS |" "$SO" && grep -q "^| zone.done | PASS |" "$SO" && grep -q "^| solo.done | PASS |" "$SO"'
check "onevm: no app VMs, no throughput rows" '! grep -q "^| app-\|^| net\.\|^| remote-ssh.docker-info" "$SO"'
check "onevm: the zone VM has wires a and b, the solo VM wire c" '[ "$(grep -o "virtio-net,fd=" "$W/run/zone.cmd" | wc -l)" = 2 ] && grep -q "mac=02:5e:c0:00:01:02" "$W/run/zone.cmd" && grep -q "mac=02:5e:c0:00:02:02" "$W/run/zone.cmd" && grep -q "mac=02:5e:c0:00:03:02" "$W/run/solo.cmd" && grep -q "zone-2222.sock" "$W/run/zone.cmd" && ! grep -q "2222" "$W/run/solo.cmd"'
check "onevm: memory and vCPUs per VM (4096 MiB, 4 each)" 'grep -q -- "--memory 4096" "$W/run/zone.cmd" && grep -q -- "--memory 4096" "$W/run/solo.cmd" && grep -q -- "--cpus 4" "$W/run/zone.cmd" && grep -q -- "--cpus 4" "$W/run/solo.cmd"'
check "onevm: guest rows from the serial log" 'grep -q "^| zones.idmap | PASS |" "$SO" && grep -q "^| solo.git.fsck | PASS |" "$SO"'
check "onevm: Remote-SSH into sandbox" 'grep -q "^| remote-ssh.sandbox | PASS | ssh dev@sandbox" "$SO" && grep -q "Host spike-dev-sandbox" "$RO/ssh_config"'
check "onevm: bench rows with ratios to solo" 'grep -q "^| onevm.bench.git-status | INFO | git status .*sandbox 0.26s (x1.30), trusted 0.22s (x1.10); solo 0.20s" "$SO"'
check "onevm: bench verdict FAILs on sandbox build x1.80" 'grep -q "^| onevm.bench.same | FAIL | .*sandbox build x1.80" "$SO"'
check "onevm: bench outputs kept" '[ -s "$RO/onevm/bench-sandbox.txt" ] && [ -s "$RO/onevm/bench-solo.txt" ]'
check "onevm: VirtualMachine processes recorded per VM" 'grep -q "^| mem.vz-xpc.zone | INFO |" "$SO" && grep -q "^| mem.vz-xpc.solo | INFO |" "$SO"'
check "onevm: memory compared with two VMs" 'grep -q "^| onevm.mem.compare | INFO | footprint: one zone VM with two containers 1463 MB vs two VMs of one container ~ 2 x 1463 = 2926 MB" "$SO" && grep -q "^| onevm.mem.compare.guest | INFO | used in the guest (free): zone VM 1800 MiB vs 2 x 1100 = 2200 MiB" "$SO"'
check "onevm: paste hint" 'grep -q "Paste .*summary.md into Issue #29" "$tmp/outo1.log"'
for m in MEM HUMAN SHARE SYNC NAMES; do
  set +e; env ONEVM=1 $m=1 bash "$kit/run.sh" < /dev/null > "$tmp/outo-$m.log" 2>&1; rc=$?; set -e
  check "onevm: refused together with $m=1" '[ $rc = 1 ] && grep -q "ONEVM=1 runs alone (not with $m=1)" "$tmp/outo-$m.log"'
done
set +e; ONEVM=1 SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outo-w.log" 2>&1; rcow=$?; set -e
check "onevm: refused with SPIKE_WIRES" '[ $rcow = 1 ] && grep -q "ONEVM=1 uses wires a, b and c" "$tmp/outo-w.log"'
# DISK=1 (Issue #34): the zone VM alone with its data disks (virtio-blk, NVMe), the suspend vfkit
# built as SUSPEND=1 builds it; test/fake-disk-check.sh writes to and punches the disk files as the
# guest's fill and fstrim would (nvme without discard), the guest sees a file's size as at boot.
# DISK_CACHE=1: vfkit-diskcache.patch on top (the stand-in tree gets the old side of its hunks too)
# and a third, uncached, data disk
bash "$kit/run.sh" clean > /dev/null 2>&1
python3 - "$kit/vfkit-diskcache.patch" "$vs" <<'PY'
import os, re, sys
cur, out = None, {}
for ln in open(sys.argv[1]).read().split("\n"):
    m = re.match(r"^--- a/(\S+)", ln)
    if m:
        cur = m.group(1)
        continue
    if cur is None or ln.startswith("+++ ") or ln.startswith("@@"):
        continue
    if ln.startswith(" ") or ln.startswith("-"):
        out.setdefault(cur, []).append(ln[1:])
for f, lines in out.items():
    p = os.path.join(sys.argv[2], f)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "a") as fh:
        fh.write("\n".join(lines) + "\n")
PY
tar -czf "$tmp/dl/v0.6.4.tar.gz" -C "$tmp/vfkit-src" vfkit-0.6.4
vf_sum=$(sha256sum "$tmp/dl/v0.6.4.tar.gz" | cut -d' ' -f1)
set +e; FAKE_NO_SPIKE_LOG=1 FAKE_RESTORE_REFUSE=1 DISK=1 DISK_CACHE=1 MEM_VFKIT_SHA256=$vf_sum DISK_FILL_MIB=8 DISK_DATA_GB=1 DISK_GROW_GB=1 DISK_SETTLE=2 DISK_CAP_SECS=1 \
  bash "$kit/run.sh" < /dev/null > "$tmp/outd1.log" 2>&1; rcd1=$?; set -e
RD=$(find "$RS" -mindepth 1 -maxdepth 1 -type d | sort | tail -1)
SD=$RD/summary.md
db=$(find "$W/bin" -name "vfkit-suspend-diskcache-v0.6.4-*" 2>/dev/null | head -n 1)
check "disk: exit 1 (nvme keeps its peak, the live grow is not seen), title, paste hint" '[ $rcd1 = 1 ] && grep -q "^# sekimore-vm spike: disk growth in a zone VM (Issue #34)" "$SD" && grep -q "Paste .*summary.md into Issue #34" "$tmp/outd1.log"'
check "disk: gw and the zone VM only, wires a and b" 'grep -q "^| prereq.memory | INFO | VMs 6144 MiB (gw, zone 4096) of" "$SD" && [ ! -e "$RD/vfkit-solo.cmd" ] && [ "$(head -n 1 "$RD/vfkit-zone.cmd" | grep -o "virtio-net,fd=" | wc -l)" = 2 ] && ! grep -q "mac=02:5e:c0:00:03:01" "$RD/vfkit-gw.cmd"'
check "disk: the zone VM has the data disks (virtio-blk by id, NVMe, DISK_CACHE=1: virtio-blk uncached), sparse" 'head -n 1 "$RD/vfkit-zone.cmd" | grep -q -- "--device virtio-blk,path=$W/vm/zone/data-blk.raw,deviceId=sekimore-blk --device nvme,path=$W/vm/zone/data-nvme.raw --device virtio-blk,path=$W/vm/zone/data-unc.raw,deviceId=sekimore-unc,cache=uncached"'
check "disk: the zone seed: disk-check.sh, no zone-check.sh checks, growpart" 'python3 -c "import json,sys,base64;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);f={x[\"path\"]:base64.b64decode(x[\"content\"]).decode() for x in d[\"write_files\"]};assert \"/opt/spike/disk/disk-check.sh\" in f;e=f[\"/etc/spike/env\"];assert \"ZONE_CHECKS=\x270\x27\" in e and \"ZONE_EXTRA_PKGS=\x27cloud-guest-utils\x27\" in e, e" "$W/vm/zone/seed/user-data"'
check "disk: the zone VM runs the suspend vfkit (built), gw the stock one" '[ -x "$db" ] && grep -q "^| disk.suspend.vfkit | PASS | the zone VM runs vfkit v0.6.4 + vfkit-suspend.patch + vfkit-diskcache.patch" "$SD" && head -n 1 "$RD/vfkit-zone.cmd" | grep -q "^$db .*--restful-uri unix://$W/run/zone-rest.sock --machine-id $W/vm/zone/machine-id" && ! grep -q "^$db" "$RD/vfkit-gw.cmd"'
check "disk: guest rows (info, prep) come through" 'grep -q "^| disk.dev.nvme | INFO | /dev/nvme0n1: discard_max_bytes 0" "$SD" && grep -q "^| disk.prep.blk | PASS |" "$SD"'
check "disk: TRIM back to the file: root, blk, loop PASS with the numbers" 'grep -q "^| disk.trim.root | PASS | 8 MiB written: the file [0-9]* -> [0-9]* MiB allocated (+8), [0-9]* after the delete, [0-9]* after fstrim (8 MiB back)" "$SD" && grep -q "^| disk.trim.blk | PASS | 8 MiB written: the file 0 -> 8 MiB allocated (+8), 8 after the delete, 0 after fstrim" "$SD" && grep -q "^| disk.trim.loop | PASS | .*; the loop file in the VM 1 -> 9 -> 9 -> 1 MiB" "$SD" && grep -q "^| disk.trim.unc | PASS | 8 MiB written: the file 0 -> 8" "$SD"'
check "disk: TRIM: nvme stays at its peak (FAIL)" 'grep -q "^| disk.trim.nvme | FAIL | 8 MiB written: the file 0 -> 8 MiB allocated (+8), 8 after the delete, 8 after fstrim (0 MiB back): stays at its peak" "$SD"'
check "disk: caps and overflow rows" 'grep -q "^| disk.caps.docker | PASS |" "$SD" && grep -q "^| disk.overflow.full | PASS |" "$SD" && grep -q "^| disk.overflow.recover | PASS |" "$SD"'
check "disk: grow live: not seen (an answer, INFO); nvme after a rescan; no root rescan row" 'grep -q "^| disk.grow.blk.live | INFO | the guest sees 1024 MiB, the file is 2048 MiB" "$SD" && grep -q "^| disk.grow.nvme.rescan | PASS | the guest sees 2048 MiB" "$SD" && grep -q "^| disk.grow.blk.rescan | INFO |" "$SD" && ! grep -q "^| disk.grow.root.rescan " "$SD"'
check "disk: restart on the same cables, without a new EFI store; then every size seen" 'grep -q "^| disk.restart | PASS | poweroff in the guest" "$SD" && grep -q "zone: boot again" "$RD/launcher.log" && grep -q "restarted zone pid" "$RD/launcher.log" && sed -n 2p "$RD/vfkit-zone.cmd" | grep -q "efi-vars --device" && ! sed -n 2p "$RD/vfkit-zone.cmd" | grep -q "restore-from" && for t in root blk nvme; do grep -q "^| disk.grow.$t.restart | PASS |" "$SD" || exit 1; done'
check "disk: the restarted zone VM has both cables again" '[ $(grep -c "mac 02:5e:c0:00:02:02 ok" "$RD/vfkit-zone.log") -ge 2 ]'
check "disk: grow-live rows (pool 20 GiB, sandbox root 6 GiB) before the restart, grow-fs after" 'grep -q "^| disk.grow.pool | PASS | incus storage set default size=20GiB" "$SD" && grep -q "^| disk.grow.container | PASS | root size=6GiB" "$SD" && grep -q "^| disk.grow.root | INFO |" "$SD" && [ "$(grep -n -e "^| disk.grow.container " -e "^| disk.restart " "$SD" | head -n 1 | grep -c container)" = 1 ]'
check "disk: across a suspend: saved, grown, restored from the state file" 'grep -q "^| disk.suspend.validate | INFO | vz: true" "$SD" && grep -q "zone: restore from $W/vm/zone/saved.vzvmsave" "$RD/launcher.log" && grep -q "^| disk.grow.suspend | INFO | saved, blk grown by 1 GiB: vz refuses the restore (expected: a disk grows only across a stop and a start; failed to restore with error" "$SD"'
check "disk: the Mac side allocation before and after, every step kept" 'grep -q "^| disk.host.setup | INFO | allocated on the Mac (du): disk.raw [0-9]* MiB of 1024; data-blk.raw 0 MiB of 1024; data-nvme.raw 0 MiB of 1024" "$SD" && grep -q "^| disk.host.end | INFO |" "$SD" && [ -s "$RD/disk/caps.txt" ] && [ -s "$RD/disk/trim-loop-fill.txt" ]'
# a step that hangs is a FAIL row and the run goes on; a fill that fails skips that target; no suspend vfkit
bash "$kit/run.sh" clean > /dev/null 2>&1
set +e; DISK=1 DISK_SUSPEND=0 FAKE_DISK_HANG=1 DISK_OVERFLOW_SECS=-895 FAKE_DISK_FILL_FAIL=blk DISK_FILL_MIB=8 DISK_DATA_GB=1 \
  DISK_SETTLE=1 DISK_CAP_SECS=1 bash "$kit/run.sh" < /dev/null > "$tmp/outd2.log" 2>&1; rcd2=$?; set -e
SD2=$(find "$RS" -mindepth 1 -maxdepth 1 -type d | sort | tail -1)/summary.md
check "disk: a hanging step is a FAIL row within its bound, the run goes on" '[ $rcd2 = 1 ] && grep -q "^| disk.overflow | FAIL | disk-check.sh overflow did not end within 5s" "$SD2" && grep -q "^| disk.restart | PASS |" "$SD2"'
check "disk: a failed fill: its row, no trim row for it, the next target still measured" 'grep -q "^| disk.trim.blk.fill | FAIL | dd: No space left" "$SD2" && ! grep -q "^| disk.trim.blk |" "$SD2" && grep -q "^| disk.trim.loop | PASS |" "$SD2"'
check "disk: the zone VM's setup log fetched (before the restart: a restart starts serial.log afresh)" '[ -s "$(dirname "$SD2")/spike-zone.log" ] && grep -q "^| zone.from-spike-log | PASS |" "$SD2"'
check "disk: DISK_SUSPEND=0: stock vfkit for the zone VM, no suspend grow" 'grep -q "^| disk.suspend.vfkit | INFO | DISK_SUSPEND=0" "$SD2" && grep -q "^| disk.grow.suspend | INFO | not measured" "$SD2" && ! grep -q "machine-id\|restful" "$(dirname "$SD2")/vfkit-zone.cmd"'
for m in SHARE SYNC NAMES MEM HUMAN ONEVM SUSPEND GITSYNC IMAGE; do
  set +e; env DISK=1 $m=1 bash "$kit/run.sh" < /dev/null > "$tmp/outd-$m.log" 2>&1; rc=$?; set -e
  check "disk: refused together with $m=1" '[ $rc = 1 ] && grep -q "DISK=1 runs alone (not with $m=1)" "$tmp/outd-$m.log"'
done
set +e; DISK=1 SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outd-w.log" 2>&1; rcdw=$?; set -e
check "disk: refused with SPIKE_WIRES" '[ $rcdw = 1 ] && grep -q "DISK=1 uses wires a and b" "$tmp/outd-w.log"'
set +e; DISK=1 DISK_CACHE=1 DISK_SUSPEND=0 bash "$kit/run.sh" < /dev/null > "$tmp/outd-c.log" 2>&1; rcdc=$?; set -e
check "disk: DISK_CACHE=1 needs the suspend build" '[ $rcdc = 1 ] && grep -q "DISK_CACHE=1 needs the suspend build" "$tmp/outd-c.log"'
set +e; DISK=1 FAKE_MACOS=13.6 bash "$kit/run.sh" < /dev/null > "$tmp/outd-13.log" 2>&1; rcd13=$?; set -e
check "disk: refused before macOS 14 (NVMe)" '[ $rcd13 = 1 ] && grep -q "DISK=1 needs macOS 14 or newer" "$tmp/outd-13.log"'
# SUSPEND=1, ONEVM=1 and GITSYNC=1 refuse each other (the first check that runs names the other)
set +e; SUSPEND=1 ONEVM=1 bash "$kit/run.sh" < /dev/null > "$tmp/outx1.log" 2>&1; rcx1=$?
SUSPEND=1 GITSYNC=1 bash "$kit/run.sh" < /dev/null > "$tmp/outx2.log" 2>&1; rcx2=$?
ONEVM=1 GITSYNC=1 bash "$kit/run.sh" < /dev/null > "$tmp/outx3.log" 2>&1; rcx3=$?; set -e
check "modes: SUSPEND=1, ONEVM=1 and GITSYNC=1 refuse each other" '[ $rcx1 = 1 ] && grep -q "SUSPEND=1 runs alone (not with ONEVM=1)" "$tmp/outx1.log" && [ $rcx2 = 1 ] && grep -q "SUSPEND=1 runs alone (not with GITSYNC=1)" "$tmp/outx2.log" && [ $rcx3 = 1 ] && grep -q "ONEVM=1 runs alone (not with GITSYNC=1)" "$tmp/outx3.log"'
set +e; IMAGE=1 SUSPEND=1 bash "$kit/run.sh" < /dev/null > "$tmp/outx4.log" 2>&1; rcx4=$?
IMAGE=1 ONEVM=1 bash "$kit/run.sh" < /dev/null > "$tmp/outx5.log" 2>&1; rcx5=$?
IMAGE=1 GITSYNC=1 bash "$kit/run.sh" < /dev/null > "$tmp/outx6.log" 2>&1; rcx6=$?; set -e
check "modes: IMAGE=1 and SUSPEND=1, ONEVM=1, GITSYNC=1 refuse each other" '[ $rcx4 = 1 ] && grep -q "SUSPEND=1 runs alone (not with IMAGE=1)" "$tmp/outx4.log" && [ $rcx5 = 1 ] && grep -q "ONEVM=1 runs alone (not with IMAGE=1)" "$tmp/outx5.log" && [ $rcx6 = 1 ] && grep -q "IMAGE=1 runs alone (not with GITSYNC=1)" "$tmp/outx6.log"'
# WIRE=1 (Issue #43) runs alone (the launcher and the frames: test/wire_test.py; the attacks with
# the real gateway image: test/wire-in-docker.sh)
# A faked run: the VMs do not answer ssh (every attack row FAILs), but the launcher's part is real:
# the gw VM's spare NICs, the probes on a spare cable, the gw VM's restart on the same cables
set +e; FAKE_NO_SPIKE_LOG=1 WIRE=1 WIRE_SPARES=3 WIRE_LISTEN=1 bash "$kit/run.sh" < /dev/null > "$tmp/outw1.log" 2>&1; rcw1=$?; set -e
SW=$(ls -td "$RS"/*/ | head -n 1)summary.md
check "wire: exit 1 (no guest answers), title and prereq rows" '[ $rcw1 = 1 ] && grep -q "^# sekimore-vm spike: attacks on a wire, wires for new projects (Issue #43)" "$SW" && grep -q "^| prereq.wire | INFO | WIRE=1: .* 3 spare NICs" "$SW"'
check "wire: the gw VM has wires a, b and 3 spares; the zone VM wires a and b; no solo VM" '[ "$(head -n 1 "$W/run/gw.cmd" | grep -o "virtio-net,fd=" | wc -l)" = 5 ] && head -n 1 "$W/run/gw.cmd" | grep -q "mac=02:5e:c0:00:0d:01" && [ "$(grep -o "virtio-net,fd=" "$W/run/zone.cmd" | wc -l)" = 2 ] && [ ! -e "$W/run/solo.cmd" ]'
check "wire: the probes on spare s1 (RA and DHCP sent; no gateway answers the ping)" 'grep -q "^| wire.spare.ping | FAIL | the far end of the adopted cable: no ARP reply" "$SW" && grep -q "probe s1 ra: sent 3 ra" "$W/run/launcher.log" && grep -q "probe s1 dhcp: sent 3 dhcp" "$W/run/launcher.log"'
check "wire: the gw VM restarted on the same cables (no new EFI store)" '[ "$(wc -l < "$W/run/gw.cmd")" = 2 ] && tail -n 1 "$W/run/gw.cmd" | grep -q "variable-store=[^ ,]*efi-vars " && [ "$(tail -n 1 "$W/run/gw.cmd" | grep -o "virtio-net,fd=" | wc -l)" = 5 ] && grep -q "gw: boot again" "$W/run/launcher.log"'
RW=$(dirname "$SW")
check "wire: a new gvproxy on the same socket before the gw VM starts again; the first one's log kept" 'grep -q "^| wire.restart.gvproxy | PASS | listening on $W/run/gw-wan.sock" "$SW" && grep -q "listening on" "$RW/gvproxy-1.log" && grep -q "listening on" "$RW/gvproxy.log" && grep -q "frame from gw" "$RW/gvproxy.log"'
check "wire: no gvproxy left after the restart's" '! pgrep -f "fake-gvproxy.py -config $W" >/dev/null'
check "wire: an attack row without frames at the gateway FAILs (proves nothing)" 'grep -q "^| wire.open.ra | FAIL | the frames did not reach" "$SW"'
for m in SHARE SYNC NAMES MEM HUMAN ONEVM SUSPEND GITSYNC IMAGE DISK; do
  set +e; env WIRE=1 $m=1 bash "$kit/run.sh" < /dev/null > "$tmp/outw-$m.log" 2>&1; rc=$?; set -e
  check "wire: refused together with $m=1" '[ $rc = 1 ] && grep -q "runs alone (not with \(WIRE\|$m\)=1)" "$tmp/outw-$m.log"'
done
set +e; WIRE=1 SPIKE_WIRES=a bash "$kit/run.sh" < /dev/null > "$tmp/outw-w.log" 2>&1; rcww=$?
WIRE=1 WIRE_SPARES=x bash "$kit/run.sh" < /dev/null > "$tmp/outw-s.log" 2>&1; rcws=$?; set -e
check "wire: refused with SPIKE_WIRES, and a WIRE_SPARES that is not a number" '[ $rcww = 1 ] && grep -q "WIRE=1 uses wires a and b" "$tmp/outw-w.log" && [ $rcws = 1 ] && grep -q "WIRE_SPARES must be a number" "$tmp/outw-s.log"'

check "wire: the cable rows with socketpair cables (the baseline for CABLE=vsock)" 'grep -q "^| cable.ping.a | PASS | 200 of 200 echo replies" "$SW" && grep -q "^| cable.tcp.a.up4 | PASS | 934 Mbit/s" "$SW" && grep -q "^| idle.cpu | INFO | 2s, .*(socketpair): vfkit-gw" "$SW" && grep -q "^mode	socketpair$" "$RW/cable.tsv" && grep -q "^tcp.a.up	934$" "$RW/cable.tsv" && ! grep -q "^| relay\." "$SW"'

# CABLE=vsock (Issues #43, #59): WIRE=1 with the wires over vsock and a relay per wire. The relay
# is spike/win-cable's real sekivm-cable, built for this Linux host in the golang container (the
# go shim copies it for both targets); fake-vfkit.py plays each guest's forwarder behind vfkit.
case $(uname -m) in x86_64) GA=amd64 ;; aarch64|arm64) GA=arm64 ;; *) GA= ;; esac
relay_bin=$kit/../win-cable/bin/sekivm-cable-linux-$GA
if [ -n "$GA" ] && command -v docker >/dev/null 2>&1 && bash "$kit/../win-cable/test/go.sh" build -trimpath -o "bin/sekivm-cable-linux-$GA" . >/dev/null 2>&1; then
  set +e; FAKE_NO_SPIKE_LOG=1 FAKE_CABLE_RELAY=$relay_bin CABLE=vsock WIRE_LISTEN=1 bash "$kit/run.sh" < /dev/null > "$tmp/outv1.log" 2>&1; rcv1=$?; set -e
  SV=$(ls -td "$RS"/*/ | head -n 1)summary.md; RV=$(dirname "$SV")
  check "vsock: exit 1 (no guest answers), title, prereq rows" '[ $rcv1 = 1 ] && grep -q "^# sekimore-vm spike: the wires over vsock and a relay, attacks on a wire (Issues #43, #59)" "$SV" && grep -q "^| prereq.cable | INFO | CABLE=vsock: wires a and b over vsock ports 1024 and 1026, .* built from spike/win-cable with go1.25.6" "$SV" && grep -q "^| prereq.wire | INFO | WIRE=1, CABLE=vsock:" "$SV"'
  check "vsock: the gw VM has only its WAN NIC, the zone VM none; both have vsock 1024 and 1026 in listen mode" '[ "$(head -n 1 "$W/run/gw.cmd" | grep -o "virtio-net," | wc -l)" = 1 ] && head -n 1 "$W/run/gw.cmd" | grep -q "virtio-net,unixSocketPath=" && ! grep -q "virtio-net" "$W/run/zone.cmd" && head -n 1 "$W/run/gw.cmd" | grep -q "virtio-vsock,port=1024,socketURL=$W/run/cable-gw-a.sock --device virtio-vsock,port=1026,socketURL=$W/run/cable-gw-b.sock" && grep -q "virtio-vsock,port=1024,socketURL=$W/run/cable-zone-a.sock --device virtio-vsock,port=1026,socketURL=$W/run/cable-zone-b.sock" "$W/run/zone.cmd" && ! grep -q "cable-[a-z]*-[ab].sock,connect" "$W/run/gw.cmd" "$W/run/zone.cmd"'
  check "vsock: the relays started, both ends connected" 'grep -q "^| relay.start | PASS |" "$SV" && grep -q "^| relay.a.link | PASS | both ends connected" "$SV" && grep -q "^| relay.b.link | PASS | both ends connected" "$SV"'
  check "vsock: frames cross both wires both ways through the relays" 'grep -q "cable a connection 1 received: frame from zone wire-a" "$RV/vfkit-gw.log" && grep -q "cable b connection 1 received: frame from zone wire-b" "$RV/vfkit-gw.log" && grep -q "cable a connection 1 received: frame from gw wire-a" "$RV/vfkit-zone.log" && grep -q "cable b connection 1 received: frame from gw wire-b" "$RV/vfkit-zone.log"'
  check "vsock: cable rows, the relay's CPU in them" 'grep -q "^| cable.ping.a | PASS |" "$SV" && grep -q "^| cable.ping.b | PASS |" "$SV" && grep "^| cable.tcp.a.up |" "$SV" | grep -q "PASS | 934 Mbit/s.*relay-a [0-9.]*%" && grep "^| idle.cpu |" "$SV" | grep -q "(vsock): .*relay-a [0-9.]*%, relay-b [0-9.]*%; total [0-9.]*%; [1-9][0-9]* frames over the relays meanwhile"'
  check "vsock: no bad frames" 'grep -q "^| relay.bad-frames | PASS | no frame of a bad length: relay a: bad gw 0 zone 0" "$SV"'
  check "vsock: relay.restart: killed, no ping meanwhile, both forwarders back on the new relay" 'grep -q "^| relay.restart | PASS | relay of wire a killed (KILL): no ping while it was down; .*both ends again: gw true, zone true (connects gw/zone: old relay 1/1, new 1/1); sandbox eth0 02:5e:c0:00:01:02" "$SV" && grep -q "cable a connected to the relay (#2)" "$RV/vfkit-zone.log"'
  check "vsock: relay.restart.reconnect: each side's stream end and its time back on the new relay" 'grep -q "^| relay.restart.reconnect | PASS | gw: saw the stream end [0-9.-]*s after the kill, on the new relay [0-9.]*s after it started (no stream for 3.1s, idle timeouts 0); zone: saw the stream end .* (limit 3s) |" "$SV"'
  check "vsock: no wire row skipped (wire a up after relay.restart)" '! grep -q "skipped: wire a down" "$SV"'
  check "vsock: cable.compare against the socketpair dry run above" 'grep -q "^| cable.compare | INFO | vsock vs socketpair (run [0-9-]*): ping a p50 [0-9.]* vs [0-9.]* ms; .*tcp a up 934 vs 934 Mbit/s (100%)" "$SV"'
  check "vsock: no spare NICs: their rows INFO, none of their probes" 'grep -q "^| wire.spare | INFO | not measured: CABLE=vsock has no spare NICs" "$SV" && ! grep -q "^| wire.spare.ping |" "$SV" && ! grep -q "^| wire.restart.spare |" "$SV" && ! grep -q "probe s1" "$W/run/launcher.log"'
  check "vsock: the gw VM restarted with its WAN NIC and vsock ports only; the forwarder back on the relay" '[ "$(wc -l < "$W/run/gw.cmd")" = 2 ] && ! tail -n 1 "$W/run/gw.cmd" | grep -q "virtio-net,fd=" && tail -n 1 "$W/run/gw.cmd" | grep -q "port=1026,socketURL=$W/run/cable-gw-b.sock"'
  zone_ud() { python3 -c "import base64,json,sys;d=json.loads(open(sys.argv[1]).read().split(chr(10),1)[1]);print(json.dumps(d[\"runcmd\"]));[print(base64.b64decode(f[\"content\"]).decode()) for f in d[\"write_files\"] if f[\"path\"]==\"/etc/spike/cable.env\"]" "$W/vm/$1/seed/user-data"; }
  check "vsock: seeds: cable-up.sh first, the wires' env, the binary on the ISO, no NIC in the zone VM's network-config" 'zone_ud zone | head -n 1 | grep -q "^\[\[\"bash\", \"/opt/spike/cable-up.sh\"\], \[\"bash\", \"/opt/spike/onevm/zone-setup.sh\"\]\]" && zone_ud zone | grep -q "^CABLE_WIRES=.wire-a,1024,02:5e:c0:00:01:02,10.100.1.2/24 wire-b,1026,02:5e:c0:00:02:02,.$" && zone_ud zone | grep -q "^CABLE_BOOT=.10.100.1.1.$" && zone_ud gw | grep -q "^CABLE_WIRES=.wire-a,1024,02:5e:c0:00:01:01, wire-b,1026,02:5e:c0:00:02:01,.$" && zone_ud gw | grep -q "^CABLE_BOOT=..$" && cmp -s "$W/vm/zone/seed/sekivm-cable" "$relay_bin" && python3 -c "import json,sys;assert json.load(open(sys.argv[1]))[\"ethernets\"]=={}" "$W/vm/zone/seed/network-config" && ! gw_env | grep -q "^WIRE_SPARES=.[0-9a-f]"'
  check "vsock: the relays stopped with the VMs; their logs and counters kept" '! pgrep -f "sekivm-cable.* relay -a $W" >/dev/null && [ -s "$RV/relay-a.log" ] && [ -s "$RV/relay-b.json" ] && [ ! -e "$W/run/relay-a.pid" ]'
  # wire a stays down after relay.restart: the row says why, the wire a rows are skipped, the gw
  # VM restart (which brings the wire back) still runs
  set +e; FAKE_WIRE_A_DOWN=1 FAKE_NO_SPIKE_LOG=1 FAKE_CABLE_RELAY=$relay_bin CABLE=vsock WIRE_LISTEN=1 bash "$kit/run.sh" < /dev/null > "$tmp/outvd.log" 2>&1; set -e
  SD=$(ls -td "$RS"/*/ | head -n 1)summary.md
  check "vsock, wire a down after relay.restart: FAIL with each forwarder's state and the relay's log" 'grep -q "^| relay.restart | FAIL | sandbox does not reach gw-a within 60s of the new relay; .*gw forwarder: .*zone forwarder: .*relay-a.log: .*listening on" "$SD"'
  check "vsock, wire a down after relay.restart: the wire a rows skipped, none of them FAIL; the gw VM restart still runs" 'grep -q "^| wire.nested.pull | INFO | skipped: wire a down after relay.restart |" "$SD" && grep -q "^| wire.open | INFO | skipped: wire a down after relay.restart" "$SD" && grep -q "^| wire.guarded | INFO | skipped: wire a down after relay.restart" "$SD" && ! grep -q "^| wire\.\(open\|guarded\)\." "$SD" && grep -q "^| wire.gw.cost |" "$SD" && grep -q "^| wire.restart |" "$SD"'
  set +e; CABLE=bogus bash "$kit/run.sh" < /dev/null > "$tmp/outv2.log" 2>&1; rcv2=$?
  CABLE=vsock DISK=1 bash "$kit/run.sh" < /dev/null > "$tmp/outv3.log" 2>&1; rcv3=$?
  FAKE_CABLE_RELAY= CABLE=vsock bash "$kit/run.sh" < /dev/null > "$tmp/outv4.log" 2>&1; rcv4=$?; set -e
  check "vsock: refused: CABLE=bogus, CABLE=vsock with DISK=1; a failed build stops the run" '[ $rcv2 = 1 ] && grep -q "CABLE must be socketpair or vsock: bogus" "$tmp/outv2.log" && [ $rcv3 = 1 ] && grep -q "DISK=1 runs alone (not with WIRE=1)" "$tmp/outv3.log" && [ $rcv4 = 1 ] && grep -q "go build of sekivm-cable for darwin/arm64 failed: go: no FAKE_CABLE_RELAY" "$tmp/outv4.log"'
else
  echo "skip  CABLE=vsock: no docker to build spike/win-cable's relay for this host"
fi

bash "$kit/run.sh" clean > "$tmp/clean.log" 2>&1
check "clean removes the work dir, keeps results" '[ ! -e "$W" ] && [ -n "$(ls "$RS")" ]'
mkdir -p "$tmp/notours" && touch "$tmp/notours/keep"
set +e; SPIKE_WORK=$tmp/notours bash "$kit/run.sh" clean > /dev/null 2>&1; set -e
check "clean refuses a dir without the marker" '[ -f "$tmp/notours/keep" ]'

if [ $fails != 0 ]; then echo "--- run.sh output"; cat "$tmp/out.log"; echo "--- summary"; cat "$tmp/summary.md"; echo "--- sync FAIL rows"; cat "$tmp/sync-fails.txt" 2>/dev/null; echo "--- names FAIL rows"; cat "$tmp/names-fails.txt" 2>/dev/null
  echo "--- MEM=1 summary"; cat "$S8" 2>/dev/null; echo "--- MEM=1 run.sh output (tail)"; tail -n 40 "$tmp/out8.log" 2>/dev/null
  echo "--- IMAGE=1 summary"; cat "$SI" 2>/dev/null; echo "--- IMAGE=1 run.sh output (tail)"; tail -n 40 "$tmp/outi.log" 2>/dev/null
  echo "--- SUSPEND=1 summary"; cat "$SS" 2>/dev/null; echo "--- SUSPEND=1 run.sh output (tail)"; tail -n 60 "$tmp/outs.log" 2>/dev/null
  echo "--- DISK=1 summaries"; grep "^| disk\." "$SD" "$SD2" 2>/dev/null; echo "--- DISK=1 run.sh output (tail)"; tail -n 40 "$tmp/outd1.log" 2>/dev/null; fi
echo "dry run: $fails failed"
[ $fails = 0 ]
