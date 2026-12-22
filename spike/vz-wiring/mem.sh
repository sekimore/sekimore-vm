# shellcheck shell=bash
# Host side of MEM=1 (Issue #8), sourced by run.sh (bash 3.2): how much of an idle app VM's
# memory macOS gets back, and how. Three app VMs, one per way:
#   app-a  virtio-balloon; its target is set through the patched vfkit's REST socket
#          (vfkit-balloon.patch, built here; vfkit 0.6.4 adds the device but cannot set it)
#   app-b  the control: nothing
#   app-c  less memory (MEM_SMALL_MEM) and swap on zram in the guest
# mem.py samples each VM's VirtualMachine process (RSS, physical footprint) every MEM_INTERVAL
# seconds from the gw VM's start to the end; the phases below are driven over ssh with
# guest/mem-guest.sh and held MEM_HOLD seconds each.
# Uses run.sh's W R PY HERE KIT APPS and hres / note / pid_of / is_ours / rsh, and share.sh's tmo.

MEM_VFKIT_VERSION=v0.6.4
# sha256 of GitHub's source tarball of the tag
MEM_VFKIT_SHA256=${MEM_VFKIT_SHA256:-ff496bd6ee6772ed070f286c4282a8a2e2f5231d4f8e98b2255b883ba69af42d}
MEM_VFKIT_URL=https://github.com/crc-org/vfkit/archive/refs/tags/$MEM_VFKIT_VERSION.tar.gz
# vfkit v0.6.4's go.mod says go 1.25.6. Its sha256 comes from go.dev's own release list (over
# https, as the Debian image's SHA512SUMS), unless MEM_GO_SHA256 pins it.
MEM_GO_VERSION=${MEM_GO_VERSION:-go1.25.6}
MEM_GO_LIST='https://go.dev/dl/?mode=json&include=all'
MEM_HOLD=${MEM_HOLD:-60}
# how long the guest may take to fill or empty the balloon before the hold starts
MEM_REACH=${MEM_REACH:-180}
MEM_INTERVAL=${MEM_INTERVAL:-5}
MEM_CACHE_MIB=${MEM_CACHE_MIB:-2048}
MEM_BALLOON_MIB=${MEM_BALLOON_MIB:-1024}
MEM_TSV=$W/run/mem-samples.tsv
MEM_REST=$W/run/app-a-rest.sock
BALLOON_VFKIT=

# go_ok <go>: go 1.25.6 or later (vfkit's go.mod)
go_ok() {
  _v=$("$1" version 2>/dev/null | awk '{ print $3; exit }')
  _v=${_v#go}
  [ -n "$_v" ] && awk -v v="$_v" 'BEGIN { split(v, a, "."); a[3] += 0
    exit !(a[1] > 1 || (a[1] == 1 && (a[2] > 25 || (a[2] == 25 && a[3] >= 6)))) }'
}

# mem_go: prints a usable go: on PATH, else the one downloaded earlier into $W/go-sdk, else
# download it there (no admin rights). Errors on stderr.
mem_go() {
  _g=$(command -v go 2>/dev/null)
  if [ -n "$_g" ] && go_ok "$_g"; then echo "$_g"; return 0; fi
  _g=$W/go-sdk/go/bin/go
  if go_ok "$_g"; then echo "$_g"; return 0; fi
  _f=$MEM_GO_VERSION.darwin-arm64.tar.gz
  _want=${MEM_GO_SHA256:-}
  [ -n "$_want" ] || _want=$(curl -fsSL --retry 3 "$MEM_GO_LIST" | "$PY" -c '
import json, sys
v, f = sys.argv[1], sys.argv[2]
print([x["sha256"] for r in json.load(sys.stdin) if r["version"] == v for x in r["files"] if x["filename"] == f][0])' \
    "$MEM_GO_VERSION" "$_f" 2>/dev/null)
  [ -n "$_want" ] || { echo "no sha256 for $_f in $MEM_GO_LIST" >&2; return 1; }
  mkdir -p "$W/bin" || return 1
  curl -fsSL --retry 3 -o "$W/bin/$_f" "https://go.dev/dl/$_f" || { echo "download of $_f failed" >&2; return 1; }
  _got=$(shasum -a 256 "$W/bin/$_f" | cut -d' ' -f1)
  if [ "$_got" != "$_want" ]; then
    rm -f "$W/bin/$_f"; echo "$_f sha256 mismatch: $_got" >&2; return 1
  fi
  if ! { rm -rf "$W/go-sdk" && mkdir -p "$W/go-sdk" && tar -xzf "$W/bin/$_f" -C "$W/go-sdk"; }; then
    echo "extracting $_f failed" >&2; return 1
  fi
  rm -f "$W/bin/$_f"
  go_ok "$_g" || { echo "the downloaded go does not run: $("$_g" version 2>&1 | head -n 1)" >&2; return 1; }
  echo "$_g"
}

# mem_go_build <src dir> <out> <version>: go build of vfkit for arm64, Go's caches under $W
# (clean removes them; -modcacherw: the module cache is read-only otherwise)
# (tmo runs it in a subshell: exec, so that tmo's TERM reaches go itself)
mem_go_build() {
  cd "$1" || return 1
  GOPATH="$W/go" GOMODCACHE="$W/go/mod" GOCACHE="$W/go/cache" GOFLAGS=-modcacherw GOTOOLCHAIN=local \
    CGO_ENABLED=1 CGO_CFLAGS=-mmacosx-version-min=13.0 GOOS=darwin GOARCH=arm64 \
    exec "$GO" build -ldflags "-X github.com/crc-org/vfkit/pkg/cmdline.gitVersion=$3" -o "$2" ./cmd/vfkit
}

# vfkit_build <patch> <name> <log>: vfkit v0.6.4 + the patch -> $W/bin/vfkit-<name>-v0.6.4-<patch
# sha256, 8 chars> (cached per patch), arm64 only, signed ad hoc with vfkit's own entitlements (as
# its Makefile does). Sets VFKIT_OUT and VFKIT_BUILT, or VFKIT_BUILD_ERR (MEM=1, SUSPEND=1).
vfkit_build() {
  VFKIT_OUT=; VFKIT_BUILT=; VFKIT_BUILD_ERR=
  _ps=$(shasum -a 256 "$1" | cut -c1-8)
  _out=$W/bin/vfkit-$2-$MEM_VFKIT_VERSION-$_ps
  if [ -x "$_out" ]; then VFKIT_OUT=$_out; VFKIT_BUILT="cached $_out"; return 0; fi
  _log=$3
  _t=$(date +%s)
  note "building vfkit $MEM_VFKIT_VERSION with $(basename "$1") (log: $_log)"
  GO=$(mem_go 2>>"$_log") || { VFKIT_BUILD_ERR="no go 1.25.6+: $(tail -n 1 "$_log")"; return 1; }
  _src=$W/vfkit-src
  if ! { rm -rf "$_src" && mkdir -p "$_src" "$W/bin"; }; then VFKIT_BUILD_ERR="cannot create $_src"; return 1; fi
  if ! curl -fsSL --retry 3 -o "$_src/src.tar.gz" "$MEM_VFKIT_URL" >> "$_log" 2>&1; then
    VFKIT_BUILD_ERR="download failed: $MEM_VFKIT_URL"; return 1
  fi
  _got=$(shasum -a 256 "$_src/src.tar.gz" | cut -d' ' -f1)
  [ "$_got" = "$MEM_VFKIT_SHA256" ] || { VFKIT_BUILD_ERR="vfkit source sha256 mismatch: $_got"; return 1; }
  tar -xzf "$_src/src.tar.gz" -C "$_src" >> "$_log" 2>&1 || { VFKIT_BUILD_ERR="extracting the vfkit source failed"; return 1; }
  _d=$_src/vfkit-${MEM_VFKIT_VERSION#v}
  (cd "$_d" && patch -p1 < "$1") >> "$_log" 2>&1 || { VFKIT_BUILD_ERR="the patch does not apply (see the log)"; return 1; }
  if ! tmo 1800 "$W/bin/mem-go-build.out" mem_go_build "$_d" "$_out.part" "$MEM_VFKIT_VERSION-$2-$_ps"; then
    cat "$W/bin/mem-go-build.out" >> "$_log"
    VFKIT_BUILD_ERR="go build failed: $(grep -v '^go: downloading' "$W/bin/mem-go-build.out" | tail -n 1 | cut -c1-160)"
    rm -f "$_out.part"; return 1
  fi
  cat "$W/bin/mem-go-build.out" >> "$_log"
  if ! codesign -f --entitlements "$_d/vf.entitlements" -s - "$_out.part" >> "$_log" 2>&1; then
    VFKIT_BUILD_ERR="codesign failed (see the log)"; rm -f "$_out.part"; return 1
  fi
  mv "$_out.part" "$_out" && rm -rf "$_src" "$W/bin/mem-go-build.out"
  VFKIT_OUT=$_out
  VFKIT_BUILT="built in $(( $(date +%s) - _t ))s with $("$GO" version | awk '{ print $3 }')"
}

# mem_build: vfkit v0.6.4 + vfkit-balloon.patch. Log: mem-vfkit-build.log.
mem_build() {
  if vfkit_build "$HERE/vfkit-balloon.patch" balloon "$R/mem-vfkit-build.log"; then
    BALLOON_VFKIT=$VFKIT_OUT; MEM_BUILT=$VFKIT_BUILT
  else
    MEM_BUILD_ERR=$VFKIT_BUILD_ERR; return 1
  fi
}

# mem_prepare: run.sh step 1. MEM_BALLOON_VFKIT= uses a vfkit built earlier; MEM_BUILD=0 skips
# the build (the balloon VM then has the device but no way to change its target).
mem_prepare() {
  case " $APPS " in *" app-a "*) ;; *) die "MEM=1 needs app-a (SPIKE_WIRES includes a)" ;; esac
  MEM_BUILD_ERR=; MEM_BUILT=
  if [ -n "${MEM_BALLOON_VFKIT:-}" ]; then
    [ -x "$MEM_BALLOON_VFKIT" ] || die "MEM_BALLOON_VFKIT=$MEM_BALLOON_VFKIT is not executable"
    BALLOON_VFKIT=$MEM_BALLOON_VFKIT; MEM_BUILT="given: $MEM_BALLOON_VFKIT"
  elif [ "${MEM_BUILD:-1}" = 0 ]; then
    MEM_BUILD_ERR="MEM_BUILD=0"
  else
    mem_build
  fi
  if [ -n "$BALLOON_VFKIT" ]; then
    hres mem.balloon.vfkit PASS "vfkit $MEM_VFKIT_VERSION + vfkit-balloon.patch ($MEM_BUILT): $("$BALLOON_VFKIT" --version 2>&1 | head -n 1)"
  else
    hres mem.balloon.vfkit INFO "no balloon target control ($MEM_BUILD_ERR): app-a gets the device from the stock vfkit, the balloon rows are not measured"
  fi
  _r="app-a: virtio-balloon"
  case " $APPS " in *" app-b "*) _r="$_r; app-b: control (nothing)" ;; esac
  case " $APPS " in *" app-c "*) _r="$_r; app-c: $MEM_SMALL_MEM MiB + zram ${MEM_ZRAM_MIB:-1024} MiB" ;; esac
  hres mem.roles INFO "$_r; the others $APP_MEM MiB; samples every ${MEM_INTERVAL}s, each phase held ${MEM_HOLD}s; each app VM reads ${MEM_CACHE_MIB} MiB at once"
  # the loads run in every app VM at once: with little headroom, macOS's memory pressure moves
  # every VM's footprint together and the control is no control
  _have=$(( $(sysctl -n hw.memsize) / 1048576 ))
  # shellcheck disable=SC2154 # need: run.sh, the VMs' memory (prereq.memory)
  _need=$(( need + 8192 ))
  [ "$_have" -lt "$_need" ] && hres mem.headroom INFO "the Mac has ${_have} MiB, under the VMs' ${need} + 8192 MiB for macOS: footprints may move with memory pressure, not with the phases"
}

# mem_start: the sampler, right after the launcher (run.sh step 4)
mem_start() {
  echo setup > "$W/run/mem-phase"
  rm -f "$W/run/mem-stop"
  "$PY" "$HERE/mem.py" sample --work "$W" --out "$MEM_TSV" --interval "$MEM_INTERVAL" > "$W/run/mem-sampler.log" 2>&1 &
  echo $! > "$W/run/mem-sampler.pid"
}

# mem_cleanup: stop the sampler (finish, clean)
mem_cleanup() {
  [ -d "$W/run" ] || return 0
  touch "$W/run/mem-stop" 2>/dev/null
  _p=$(pid_of mem-sampler)
  if is_ours "$_p" "mem.py sample"; then
    kill -TERM "$_p" 2>/dev/null
    _i=0; while is_ours "$_p" "mem.py sample" && [ $_i -lt 20 ]; do sleep 0.2; _i=$((_i + 1)); done
  fi
  [ -f "$MEM_TSV" ] && [ -d "${R:-}" ] && cp "$MEM_TSV" "$R/mem-samples.tsv"
  return 0
}

# mem_phase <name>: the sampler labels its samples with it from now on
mem_phase() { echo "$1" > "$W/run/mem-phase"; }

# mem_all <phase> <mem-guest.sh args>: in every app VM at once; the output of each in run/mem-<vm>.out
mem_all() {
  _ph=$1; shift
  _pids=
  for _vm in $APPS; do
    rsh "spike-$_vm" "sudo bash /opt/spike/mem-guest.sh $*" > "$W/run/mem-$_vm.out" 2>&1 &
    _pids="$_pids $!"
  done
  for _p in $_pids; do wait "$_p"; done
  for _vm in $APPS; do
    hres "mem.$_vm.$_ph.guest" INFO "$*: $(tail -n 1 "$W/run/mem-$_vm.out" | cut -c1-200)"
  done
}

# mem_rows <phase>: per VM, the host side at the end of the phase and the guest's state
mem_rows() {
  for _vm in gw $APPS; do
    _h=$("$PY" "$HERE/mem.py" row --tsv "$MEM_TSV" --vm "$_vm" --phase "$1")
    [ "$_vm" = gw ] && { hres "mem.gw.$1" INFO "$_h (the gw VM: no load, for reference)"; continue; }
    _g=$(rsh "spike-$_vm" "sudo bash /opt/spike/mem-guest.sh state" 2>&1 | tail -n 1)
    hres "mem.$_vm.$1" INFO "host: $_h. guest MiB: $_g"
  done
}

# mem_hold <phase>: let the sampler watch for MEM_HOLD seconds
mem_hold() { note "  holding $1 for ${MEM_HOLD}s"; sleep "$MEM_HOLD"; }

# mem_rest <curl args>: the patched vfkit's REST API of app-a
mem_rest() { curl -sS -m 30 --unix-socket "$MEM_REST" "$@" 2>&1; }

# mem_field <name>: from a mem-guest.sh state line on stdin, the number after <name>
# ("total 2916, ... balloon 0 MiB" -> 2916 for total); nothing when it is not there
mem_field() { awk -v n="$1" '{ for (i = 1; i < NF; i++) if ($i == n) { print $(i + 1) + 0; exit } }'; }

# mem_guest_balloon: MiB app-a's guest has given to the balloon now
mem_guest_balloon() { rsh spike-app-a "sudo bash /opt/spike/mem-guest.sh state" 2>/dev/null | mem_field balloon; }

# mem_balloon <phase> <target MiB>: set app-a's target, follow the guest's balloon until it holds
# APP_MEM - target (within 64 MiB) or MEM_REACH runs out, then hold MEM_HOLD for the host
mem_balloon() {
  mem_phase "$1"
  _t0=$(date +%s)
  _resp=$(mem_rest -X POST -H 'Content-Type: application/json' \
    -d "{\"targetBytes\": $(( $2 * 1048576 ))}" http://localhost/vm/balloon)
  hres "mem.app-a.$1.set" INFO "target $2 MiB: $(echo "$_resp" | tr -d '\n' | cut -c1-160)"
  _want=$(( APP_MEM - $2 ))
  _reached=; _b=
  while [ $(( $(date +%s) - _t0 )) -lt "$MEM_REACH" ]; do
    _b=$(mem_guest_balloon)
    if [ -n "$_b" ] && [ $(( _b - _want )) -le 64 ] && [ $(( _want - _b )) -le 64 ]; then
      _reached="the guest balloon holds $_b MiB after $(( $(date +%s) - _t0 ))s"; break
    fi
    sleep 2
  done
  hres "mem.app-a.$1.guest-balloon" INFO "${_reached:-the guest balloon holds ${_b:-?} MiB, not within 64 MiB of $_want after ${MEM_REACH}s}"
  mem_hold "$1"
  mem_rows "$1"
}

# mem_run: run.sh step 9
mem_run() {
  note "9. memory: what macOS gets back from idle VMs (MEM=1)"
  if ! alive "$(pid_of mem-sampler)"; then
    hres mem.sampler FAIL "mem.py sample is not running: see run/mem-sampler.log"
    return
  fi
  for _vm in gw $APPS; do
    if [ -s "$W/run/$_vm.xpc" ]; then hres "mem.$_vm.xpc" INFO "VirtualMachine process $(cat "$W/run/$_vm.xpc")"
    else hres "mem.$_vm.xpc" FAIL "the launcher found no VirtualMachine process of its own for $_vm: no host rows for it (see launcher.log)"; fi
  done
  for _vm in $APPS; do
    rsh "spike-$_vm" "sudo bash /opt/spike/mem-guest.sh info" > "$W/run/mem-$_vm.info" 2>&1
    while IFS= read -r _l; do
      case $_l in *": "*) hres "mem.$_vm.guest.${_l%%: *}" INFO "${_l#*: }" ;; esac
    done < "$W/run/mem-$_vm.info"
    [ -s "$W/run/mem-$_vm.info" ] || hres "mem.$_vm.guest" INFO "not measured: ssh spike-$_vm failed"
  done
  for _vm in gw $APPS; do
    hres "mem.$_vm.boot" INFO "$("$PY" "$HERE/mem.py" row --tsv "$MEM_TSV" --vm "$_vm" --phase boot) (first sample after 'SPIKE $_vm.boot')"
    hres "mem.$_vm.setup" INFO "$("$PY" "$HERE/mem.py" peak --tsv "$MEM_TSV" --vm "$_vm" --phase setup) (boot to here: setup, network steps)"
  done
  # (a) idle after the setup; the load file is written uncached first (O_DIRECT, random data:
  # macOS compresses zero pages)
  mem_phase prep
  mem_all prep prep "$MEM_CACHE_MIB"
  mem_phase idle; mem_hold idle; mem_rows idle
  # (b) the page cache filled
  mem_phase cache; mem_all cache load; mem_hold cache; mem_rows cache
  # (c) the cache dropped in the guest: does the host get it back (free page reporting on app-a)?
  mem_phase drop; mem_all drop drop; mem_hold drop; mem_rows drop
  # app-a also ran the compose project and dev's sshd in setup: compare changes, not levels
  hres mem.change.drop INFO "end of cache -> end of drop: $("$PY" "$HERE/mem.py" change --tsv "$MEM_TSV" --from cache --to drop)"
  # (d) the cache filled again, then the balloon takes it: what the guest gives up, what the host gets
  mem_phase reload; mem_all reload load; mem_hold reload; mem_rows reload
  if [ -z "$BALLOON_VFKIT" ]; then
    hres mem.app-a.balloon INFO "not measured: $MEM_BUILD_ERR"
  elif ! _cur=$(mem_rest http://localhost/vm/balloon) || ! echo "$_cur" | grep -q targetBytes; then
    hres mem.app-a.balloon INFO "not measured: GET /vm/balloon: $(echo "$_cur" | tr -d '\n' | cut -c1-160)"
  else
    hres mem.app-a.balloon.before INFO "GET /vm/balloon: $(echo "$_cur" | tr -d '\n' | cut -c1-120)"
    # never below what the guest uses (MemTotal - MemAvailable) + 512 MiB: no OOM kill
    _st=$(rsh spike-app-a "sudo bash /opt/spike/mem-guest.sh state" 2>/dev/null)
    _tot=$(echo "$_st" | mem_field total)
    _av=$(echo "$_st" | mem_field available)
    if [ -z "$_tot" ] || [ -z "$_av" ]; then
      hres mem.app-a.balloon INFO "not measured: no memory state from the guest (${_st:-ssh failed}), so no safe target"
      mem_cleanup; rm -f "$W/run/mem-stop"; return
    fi
    _tg=$MEM_BALLOON_MIB
    [ $(( _tot - _av + 512 )) -gt "$_tg" ] && _tg=$(( _tot - _av + 512 ))
    mem_balloon balloon "$_tg"
    hres mem.change.balloon INFO "end of reload -> end of balloon: $("$PY" "$HERE/mem.py" change --tsv "$MEM_TSV" --from reload --to balloon)"
    # back to the full size: does the host stay low until the guest touches the memory again?
    mem_balloon restore "$APP_MEM"
    hres mem.change.restore INFO "end of balloon -> end of restore: $("$PY" "$HERE/mem.py" change --tsv "$MEM_TSV" --from balloon --to restore)"
  fi
  mem_cleanup
  rm -f "$W/run/mem-stop"
}
