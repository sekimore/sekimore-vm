# shellcheck shell=bash
# Host side of the shared-folder candidates for GITSYNC=1 (Issue #25), sourced by run.sh (bash 3.2)
# after gitsync.sh, which calls gitshare_prepare / gitshare_run / gitshare_cleanup. app-a is the
# sandbox VM, app-b the trusted VM. Two candidates for ONE copy of the work folder:
#   virtio-fs  one Mac folder ($W/vm/gitsync-vfs) mounted at /work in both VMs; the fixture at
#              /work/ws (built there: worktrees' .git files hold that path)
#   NFS        the sandbox VM's /srv/work (its own disk) served by its nfsd; the trusted VM mounts
#              it at the same path /srv/work: app-b vsock 2049 (guest-initiated) -> Mac relay
#              (run/app-b-nfs.sock -> run/app-a-2049.sock) -> app-a vsock 2049 -> nfsd
# Timings by guest/sync/gitshare-bench.py in the VMs (the code test/gitnfs-in-docker.sh runs), each
# with its ratio to the same VM's own disk. Rows gitshare.*; every wait is bounded (tmo).
# Knobs: GITSHARE (1; 0 skips all of this), GITSHARE_RUNS (5), GITSHARE_CHURN (60 s), GITSHARE_CASE_IMAGE (1: a case-sensitive APFS
# disk image at vm/gitsync-vfs), GITSHARE_STOP (1: stop, then kill the sandbox VM at the end),
# GITSHARE_OP_TIMEOUT (120 s: any one command in a suite; a hung op is FAIL and the suite goes on),
# GITSHARE_SUITE_TIMEOUT (1200 s: one suite; the ops it did not reach are FAIL).

GSH_B="sudo python3 /opt/spike/sync/gitshare-bench.py"
GSH_NFS="vers=4.2,port=2049,rsize=1048576,wsize=1048576,nconnect=8,hard"
GSH_GIT="--env git:core.untrackedCache=true --env git:feature.manyFiles=true"
GSH_FSMON="$GSH_GIT --env git:core.fsmonitor=/opt/gitnfs/fsmon-hook --env git:core.fsmonitorHookVersion=2"
GSH_COLD="sync; echo 3 > /proc/sys/vm/drop_caches"
GSH_HEAVY="install,install-rm,build"
GSH_GITOPS="status-top-cold,status-top-warm,status-big-cold,status-big-warm,commit,checkout,worktree-add"

# _gs <a|b> <seconds> <command>: the command in that VM (its shell, as debian), output on stdout
_gs() {
  if [ "$1" = a ]; then _gss=$GS_SSH_A; else _gss=$GS_SSH_B; fi
  _gso="$W/run/gitshare-$1-$$-$RANDOM.out"
  tmo "$2" "$_gso" sh -c "$_gss \"\$0\"" "$3"
  _gsr=$?
  cat "$_gso" 2>/dev/null
  rm -f "$_gso"
  return $_gsr
}

gitshare_prepare() {
  rm -f "$W/run/gitshare-case.txt"
  [ "${GITSHARE:-1}" = 1 ] && [ "${GITSHARE_CASE_IMAGE:-1}" = 1 ] || return 0
  # a case-sensitive APFS image mounted at the virtio-fs folder, as this user (no sudo)
  gitshare_cleanup  # an image a run before left attached
  rm -f "$W/vm/gitshare-cs.sparseimage"
  if hdiutil create -quiet -size 8g -type SPARSE -fs "Case-sensitive APFS" -volname gitshare "$W/vm/gitshare-cs" \
     > "$W/run/gitshare-hdiutil.out" 2>&1 \
     && hdiutil attach -quiet -nobrowse -owners on -mountpoint "$W/vm/gitsync-vfs" "$W/vm/gitshare-cs.sparseimage" \
     >> "$W/run/gitshare-hdiutil.out" 2>&1; then
    echo "attached" > "$W/run/gitshare-case.txt"
  else
    echo "failed: $(tail -n 1 "$W/run/gitshare-hdiutil.out" | cut -c1-150)" > "$W/run/gitshare-case.txt"
  fi
  return 0
}

# _gs_vfs_mounted: the disk image is mounted at vm/gitsync-vfs (the mount table has physical paths)
_gs_vfs_mounted() {
  _gsp=$(cd "$W" 2>/dev/null && pwd -P) || return 1
  mount | grep -F " on $_gsp/vm/gitsync-vfs (" > /dev/null
}

gitshare_cleanup() {
  for _f in "$W"/run/gitshare-relay-*.pid; do
    [ -f "$_f" ] && is_ours "$(cat "$_f")" python && kill "$(cat "$_f")" 2>/dev/null
    rm -f "$_f"
  done
  if _gs_vfs_mounted; then
    tmo 60 "$W/run/gitshare-detach.out" hdiutil detach -force "$W/vm/gitsync-vfs"
    _gs_vfs_mounted && tmo 60 "$W/run/gitshare-detach.out" diskutil unmount force "$W/vm/gitsync-vfs"
    _gs_vfs_mounted && echo "WARNING: $W/vm/gitsync-vfs is still mounted: hdiutil detach -force '$W/vm/gitsync-vfs'" >&2
  fi
  return 0
}

# the Mac's relay: each connection on app-b's guest-initiated socket to app-a's connect socket
_gs_relay() {
  rm -f "$1"
  "$PY" - "$1" "$2" > "$W/run/gitshare-relay-$3.out" 2>&1 <<'EOF' &
import os, socket, sys, threading
listen, target = sys.argv[1], sys.argv[2]
def pipe(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d:
                break
            b.sendall(d)
    except OSError:
        pass
    for s in (a, b):
        try:
            s.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
srv.bind(listen)
srv.listen(64)
n = 0
while True:
    c, _ = srv.accept()
    u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        u.connect(target)
    except OSError as e:
        print("connect %s: %s" % (target, e), flush=True)
        c.close()
        continue
    n += 1
    print("connection %d" % n, flush=True)
    threading.Thread(target=pipe, args=(c, u), daemon=True).start()
    threading.Thread(target=pipe, args=(u, c), daemon=True).start()
EOF
  echo $! > "$W/run/gitshare-relay-$3.pid"
}

# _gs_suite <a|b> <label> <root> <disk label or ""> <extra args>: rows with the ratio to that disk
_gs_suite() {
  _out=$(_gs "$1" "${GITSHARE_SUITE_TIMEOUT:-1200}" "$GSH_B suite $3 --label $2 --prefix gitshare --runs ${GITSHARE_RUNS:-5} --op-timeout ${GITSHARE_OP_TIMEOUT:-120} --env NPM_TAR=/srv/local/npm.tar --cold '$GSH_COLD' $5")
  _gsr2=$?
  # a suite killed on the Mac side keeps running in the VM: stop it before the next one
  [ "$_gsr2" -ge 124 ] && _gs "$1" 20 "sudo pkill -f 'gitshare-bench.py suite'" > /dev/null
  echo "$_out" | grep '^gitshare\.time\.' > "$W/run/gitshare-$2.rows"
  # the ops the suite did not reach (it hit GITSHARE_SUITE_TIMEOUT or died): FAIL rows, then on
  _ops=$(echo "$5" | sed -n 's/.*--ops \([^ ]*\).*/\1/p')
  for _op in $(echo "${_ops:-$GSH_GITOPS,$GSH_HEAVY}" | tr ',' ' '); do
    grep -q "^gitshare\.time\.$_op\.$2 " "$W/run/gitshare-$2.rows" || \
      echo "gitshare.time.$_op.$2 FAIL not reached: the suite stopped (exit $_gsr2; 124 = killed after ${GITSHARE_SUITE_TIMEOUT:-1200}s): $(echo "$_out" | tail -n 1 | cut -c1-120)" >> "$W/run/gitshare-$2.rows"
  done
  while read -r _n _st _d; do
    _op=$(echo "$_n" | cut -d. -f3)
    _m=$(echo "$_d" | sed -n 's/^median=\([0-9]*\)ms.*/\1/p')
    _x=""
    if [ -n "$4" ] && [ -n "$_m" ]; then
      _b=$(grep "^gitshare\.time\.$_op\.$4 " "$W/run/gitshare-$4.rows" 2>/dev/null | sed -n 's/.* median=\([0-9]*\)ms.*/\1/p')
      [ -n "$_b" ] && _x=$(awk -v m="$_m" -v b="$_b" 'BEGIN { if (b < 1) b = 1; printf " (%.1fx VM disk)", m / b }')
    fi
    hres "$_n" "$_st" "$_d$_x"
  done < "$W/run/gitshare-$2.rows"
  [ -s "$W/run/gitshare-$2.rows" ] || hres "gitshare.suite.$2" FAIL "no rows: $(echo "$_out" | tail -n 1 | cut -c1-200)"
}

# _gs_visible <kind> <label> <dir> <poll env>: ms from app-a's change to app-b seeing it
_gs_visible() {
  _tok="vis$$-$1-${5:-0}-$RANDOM"
  case $1 in
    edit) _p="--file $3/app/p2/f2.txt --expect $_tok"; _act="echo $_tok >> app/p2/f2.txt" ;;
    status) _p="--cmd 'git -C $3 status --porcelain' $4 --expect app/p5/f$((5 + 12 * ${5:-0})).txt"; _act="echo $_tok >> app/p5/f$((5 + 12 * ${5:-0})).txt" ;;
    add) _p="--cmd 'git -C $3 ls-files -s app/p4/f4.txt'"; _act="echo vis\$RANDOM >> app/p4/f4.txt && git add app/p4/f4.txt" ;;
    commit) _p="--cmd 'git -C $3 rev-parse HEAD'"; _act="echo vis\$RANDOM >> app/p3/f3.txt && git commit -qam vis" ;;
    deleted) _p="--cmd 'test -e $3/app/p6/gone.txt && echo yes' --absent yes"; _act="rm -f app/p6/gone.txt" ;;
  esac
  [ "$1" = deleted ] && _gs a 30 "echo x > $3/app/p6/gone.txt" > /dev/null && sleep 2
  _gvo="$W/run/gitshare-poll.out"
  rm -f "$_gvo"
  tmo 120 "$_gvo" sh -c "$GS_SSH_B \"\$0\"" "$GSH_B poll $_p --timeout 75" &
  _pp=$!
  _i=0; while [ $_i -lt 100 ] && ! grep -q ready "$_gvo" 2>/dev/null; do sleep 0.1; _i=$((_i + 1)); done
  sleep 0.5
  _done=$(_gs a 60 "cd $3 && $_act && date +%s.%N" | tail -n 1)
  wait "$_pp"
  _seen=$(sed -n 's/^seen //p' "$_gvo")
  # the two VMs' clocks: app-b's minus app-a's, from one round trip each (rough)
  if [ -n "$_seen" ] && [ -n "$_done" ]; then
    awk -v s="$_seen" -v d="$_done" -v k="${GSH_SKEW:-0}" 'BEGIN { x = (s - k - d) * 1000; if (x < -200) print "skew"; else { if (x < 0) x = 0; printf "%.0f", x } }'
  else
    echo timeout
  fi
}

_gs_visible_rows() {  # <label> <dir> <poll env> <kinds...>
  _l=$1; _d=$2; _e=$3; shift 3
  for _k in "$@"; do
    _ds=""; _late=0
    for _rn in 1 2 3; do
      _v=$(_gs_visible "$_k" "$_l" "$_d" "$_e" "$_rn")
      _ds="$_ds${_ds:+,}$_v"
      case $_v in ''|*[!0-9]*) _late=$((_late + 1)) ;; *) [ "$_v" -gt 1000 ] && _late=$((_late + 1)) ;; esac
    done
    _st=INFO; [ $_late -gt 0 ] && _st=FAIL
    hres "gitshare.visible.$_k.$_l" "$_st" "delay_ms=$_ds stale>1s=$_late/3 (app-a writes, app-b polls every 10 ms; clock skew ${GSH_SKEW:-0}s removed)"
  done
  _gs a 60 "cd $_d && git reset -q --hard HEAD" > /dev/null
}

_gs_skew() {
  _t0=$("$PY" -c 'import time; print(time.time())')
  _a=$(_gs a 20 "date +%s.%N" | tail -n 1)
  _t1=$("$PY" -c 'import time; print(time.time())')
  _b=$(_gs b 20 "date +%s.%N" | tail -n 1)
  _t2=$("$PY" -c 'import time; print(time.time())')
  # each VM's clock minus the Mac's, at the middle of its ssh call; then app-b's minus app-a's
  GSH_SKEW=$(awk -v a="$_a" -v b="$_b" -v t0="$_t0" -v t1="$_t1" -v t2="$_t2" 'BEGIN { printf "%.3f", (b - (t1 + t2) / 2) - (a - (t0 + t1) / 2) }')
  hres gitshare.clock INFO "app-b minus app-a about ${GSH_SKEW}s (one ssh call each, timed on the Mac; delays below have it removed; error up to half an ssh call)"
}

_gs_same_path() {  # <label> <root>: the worktree's .git file and its target from both VMs
  for _v in a b; do
    _o=$(_gs "$_v" 60 "cd $2/.work/worktrees/w01 && cat .git && git rev-parse --show-toplevel" | tr '\n' ' ')
    case $_o in
      "gitdir: $2/.git/worktrees/w01 $2/.work/worktrees/w01 ") hres "gitshare.$1.same-path.app-$_v" PASS "worktree w01 resolves at $2 ($_o)" ;;
      *) hres "gitshare.$1.same-path.app-$_v" FAIL "worktree w01 does not resolve at $2: $(echo "$_o" | cut -c1-150)" ;;
    esac
  done
}

# _gs_vfs_owner: who owns /work/ws as each VM sees it, and whether git opens it, as debian (ssh),
# as root, and as uid 1000 dropped from root with no groups (the way gitshare-bench.py runs git)
_gs_vfs_owner() {
  for _v in a b; do
    _o=$(_gs "$_v" 60 "o() { stat -c %u:%g /work/ws /work/ws/.git | tr '\n' ' '; GIT_CONFIG_NOSYSTEM=1 git -C /work/ws rev-parse --git-dir 2>&1 | tail -n 1 | cut -c1-60; }; echo \"debian(\$(id -u)): \$(o)\"; echo \"root: \$(sudo bash -c \"\$(declare -f o); o\")\"; echo \"uid 1000 from root: \$(sudo setpriv --reuid=1000 --regid=1000 --clear-groups env HOME=/tmp bash -c \"\$(declare -f o); o\")\"" | tr '\n' ';')
    hres "gitshare.vfs.owner.app-$_v" INFO "$(echo "$_o" | cut -c1-300)"
  done
}

_gs_vfs_checks() {
  _vr=/work/ws
  _oa="$W/run/gitshare-churn-a.out"; _ob="$W/run/gitshare-churn-b.out"
  # O_EXCL across the VMs (index.lock is made this way)
  _at=$(_gs a 20 "date +%s" | tail -n 1)
  _at=$((_at + 8))
  _gs a 30 "mkdir -p $_vr/.excl && rm -f $_vr/.excl/*" > /dev/null
  tmo 120 "$_oa" sh -c "$GS_SSH_A \"\$0\"" "python3 /opt/spike/sync/gitshare-bench.py excl $_vr/.excl/lock --start $_at --rounds 50" &
  _pa=$!
  tmo 120 "$_ob" sh -c "$GS_SSH_B \"\$0\"" "python3 /opt/spike/sync/gitshare-bench.py excl $_vr/.excl/lock --start $(awk -v a="$_at" -v k="${GSH_SKEW:-0}" 'BEGIN { printf "%.3f", a + k }') --rounds 50" &
  _pb=$!
  wait $_pa; wait $_pb
  _xa=$(tail -n 1 "$_oa"); _xb=$(tail -n 1 "$_ob")
  _both=$("$PY" -c 'import sys; a, b = sys.argv[1], sys.argv[2]; print(sum(1 for x, y in zip(a, b) if x == y == "1"), sum(1 for x, y in zip(a, b) if x == y == "0"), len(a))' "$_xa" "$_xb")
  _xboth=$(echo "$_both" | cut -d' ' -f1); _xnone=$(echo "$_both" | cut -d' ' -f2); _xn=$(echo "$_both" | cut -d' ' -f3)
  _st=FAIL; [ "$_xboth" = 0 ] && [ "$_xnone" = 0 ] && [ "$_xn" = 50 ] && [ "${#_xb}" = 50 ] && \
    case $_xa$_xb in *[!01]*) false ;; esac && _st=PASS
  hres gitshare.vfs.excl-create "$_st" "O_CREAT|O_EXCL on 50 names from both VMs at once: app-a won $(echo "$_xa" | tr -cd 1 | wc -c | tr -d ' '), app-b $(echo "$_xb" | tr -cd 1 | wc -c | tr -d ' '), both ${_xboth:-?}, neither ${_xnone:-?}, errors $(echo "$_xa$_xb" | tr -cd E | wc -c | tr -d ' ') of ${_xn:-?}"
  # visibility of the other VM's writes
  _gs_visible_rows vfs "$_vr" "" edit status deleted commit
  # inotify in app-b for app-a's write
  _ob2="$W/run/gitshare-inotify.out"
  tmo 30 "$_ob2" sh -c "$GS_SSH_B \"\$0\"" "python3 /opt/spike/sync/gitshare-bench.py inotify-wait $_vr/app/p1 --timeout 10" &
  _pb=$!
  sleep 3
  _gs a 20 "echo ino >> $_vr/app/p1/f1.txt" > /dev/null
  wait $_pb
  if grep -q '^event' "$_ob2"; then hres gitshare.vfs.inotify-other-vm PASS "inotify in app-b fired for app-a's write"
  elif grep -q '^none' "$_ob2"; then hres gitshare.vfs.inotify-other-vm FAIL "inotify in app-b did not fire within 7 s of app-a's write (a watcher in one VM cannot serve the other)"
  else hres gitshare.vfs.inotify-other-vm FAIL "not measured: $(tail -n 1 "$_ob2" | cut -c1-150)"; fi
  # file system properties seen from the other VM
  _gs a 30 "set -e; cd $_vr; mkdir -p .props; cd .props; rm -rf ./*; echo a > Case; echo b > case; echo n=\$(ls | wc -l); set +e; echo x > exe && chmod 755 exe && ln -s exe link && mkfifo fifo; python3 -c 'import socket; s = socket.socket(socket.AF_UNIX); s.bind(\"sock\")'; ls -l" > "$W/run/gitshare-props-a.out"
  _pb=$(_gs b 30 "cd $_vr/.props && ls | wc -l && stat -c '%n %F %A' exe link fifo sock 2>&1; readlink link" | tr '\n' ' ')
  _n=$(sed -n 's/^n= *//p' "$W/run/gitshare-props-a.out" | head -n 1)
  hres gitshare.vfs.case "$( [ "$_n" = 2 ] && echo PASS || echo FAIL)" "Case and case: $_n file(s) ($(cat "$W/run/gitshare-case.txt" 2>/dev/null || echo 'no case-sensitive image'))"
  hres gitshare.vfs.props INFO "seen from app-b: $(echo "$_pb" | cut -c1-250)"
  # flock across the VMs
  _gs a 10 "touch $_vr/.props/flk" > /dev/null
  tmo 30 "$_oa" sh -c "$GS_SSH_A \"\$0\"" "flock -x $_vr/.props/flk -c 'echo held; sleep 8'" &
  _pa=$!
  sleep 3
  # -E 99: "refused" only when the lock is held, not when the file is missing
  _gs b 10 "flock -n -E 99 $_vr/.props/flk -c true; echo rc=\$?" > "$_ob"
  wait $_pa
  if grep -q held "$_oa" && grep -q 'rc=99' "$_ob"; then hres gitshare.vfs.flock PASS "app-b's flock -n refused while app-a held it"
  elif grep -q held "$_oa" && grep -q 'rc=0' "$_ob"; then hres gitshare.vfs.flock FAIL "app-b took the flock app-a held"
  else hres gitshare.vfs.flock FAIL "not measured: app-a $(tail -n 1 "$_oa" | cut -c1-80); app-b $(tail -n 1 "$_ob" | cut -c1-80)"; fi
  # LAST (it may break the repository the checks above use): concurrent git from both VMs
  _c=${GITSHARE_CHURN:-60}
  tmo $((_c + 300)) "$_oa" sh -c "$GS_SSH_A \"\$0\"" "$GSH_B churn $_vr --side a --seconds $_c --op-timeout 240" &
  _pa=$!
  tmo $((_c + 300)) "$_ob" sh -c "$GS_SSH_B \"\$0\"" "$GSH_B churn $_vr --side b --seconds $_c --op-timeout 240" &
  _pb=$!
  wait $_pa; wait $_pb
  _v=$(_gs a 360 "$GSH_B verify $_vr --op-timeout 300" | tail -n 1)
  _st=FAIL; case $_v in "fsck=ok wrong_refs=0 locks=0"*) _st=PASS ;; esac
  hres gitshare.vfs.concurrent-git "$_st" "${_c}s from both VMs (commit, checkout, rebase, gc, worktree add/remove, status): $_v; app-a $(tail -n 1 "$_oa"); app-b $(tail -n 1 "$_ob")"
}

_gs_nfs_mount() {  # <options>: (re)mount app-a's folder at /srv/work in app-b
  _gs b 120 "sudo sh -c 'mountpoint -q /srv/work && umount /srv/work; mount -t nfs -o $1 127.0.0.1:/ /srv/work && grep \" /srv/work nfs\" /proc/mounts'" | tail -n 1
}

gitshare_run() {
  [ "${GITSHARE:-1}" = 1 ] || return 0
  note "10b. one shared copy: virtio-fs and VM-to-VM NFS (GITSYNC=1)"
  _gs_skew
  # the VM disks: the fixture at /srv/work in both (the baseline of every ratio)
  for _v in a b; do
    _gs "$_v" 600 "sudo sh -c 'rm -rf /srv/work && mkdir /srv/work && chown debian: /srv/work' && tar -C /srv/work -xf /srv/pristine.tar && $GSH_B prepare /srv/work --op-timeout 600" > /dev/null \
      || hres "gitshare.disk.app-$_v" FAIL "could not restore /srv/work from /srv/pristine.tar"
  done
  _gs_suite a disk-a /srv/work "" ""
  _gs_suite b disk-b /srv/work "" ""

  # virtio-fs: the fixture built at /work/ws (its path is in the worktrees' .git files)
  _t=$(date +%s)
  if _gs a 600 "rm -rf /work/ws && bash /opt/spike/sync/gitsync-fixture.sh /work/ws ${GITSYNC_FIXTURE:-real} && $GSH_B prepare /work/ws --op-timeout 600" > "$W/run/gitshare-vfs-fixture.out"; then
    hres gitshare.vfs.fixture PASS "$(grep '^fixture' "$W/run/gitshare-vfs-fixture.out") at /work/ws in $(( $(date +%s) - _t ))s"
    _gs_same_path vfs /work/ws
    _gs_vfs_owner
    for _v in a b; do
      _gs_suite "$_v" "vfs-$_v" /work/ws "disk-$_v" "--ops $GSH_GITOPS,$GSH_HEAVY"
      _gs_suite "$_v" "vfs+git-$_v" /work/ws "disk-$_v" "--ops $GSH_GITOPS $GSH_GIT"
      _gs "$_v" 60 "sudo sh -c 'for g in node_modules target; do mount --bind /srv/local/gen/\$g /work/ws/\$g; done'" > /dev/null
      _gs_suite "$_v" "vfs+gen-$_v" /work/ws "disk-$_v" "--ops $GSH_HEAVY"
      _gs "$_v" 60 "sudo sh -c 'for g in node_modules target; do umount /work/ws/\$g; done'" > /dev/null
    done
    _gs_vfs_checks
  else
    hres gitshare.vfs.fixture FAIL "gitsync-fixture.sh /work/ws: $(tail -n 1 "$W/run/gitshare-vfs-fixture.out" | cut -c1-200)"
  fi

  # NFS: app-a's /srv/work at /srv/work in app-b, through the Mac's relay
  _gs_relay "$W/run/app-b-nfs.sock" "$W/run/app-a-2049.sock" 2049
  [ -S "$W/run/app-a-7999.sock" ] && _gs_relay "$W/run/app-b-watch.sock" "$W/run/app-a-7999.sock" 7999
  _gs a 60 "sudo systemctl stop gitshare-watcher 2>/dev/null; sudo systemd-run --unit=gitshare-watcher python3 /opt/spike/sync/gitshare-bench.py watcher /srv/work --bind 127.0.0.1 --port 7999" > /dev/null
  _m=$(_gs_nfs_mount "$GSH_NFS,actimeo=60")
  if [ -z "$_m" ]; then
    hres gitshare.nfs.mount FAIL "app-b could not mount app-a's /srv/work over the relay ($(tail -n 1 "$W/run/gitshare-relay-2049.out" 2>/dev/null))"
  else
    hres gitshare.nfs.mount PASS "$(echo "$_m" | cut -d' ' -f4 | cut -c1-200)"
    _gs_same_path nfs /srv/work
    _gs_suite b nfs-b /srv/work disk-b "--ops $GSH_GITOPS,$GSH_HEAVY"
    _gs_suite b nfs+git-b /srv/work disk-b "--ops $GSH_GITOPS $GSH_GIT"
    # does the watcher's close reach app-b through socat, vfkit and the Mac's relay? (the hook no
    # longer needs it: the reply ends with an empty entry)
    _eof=$(_gs b 20 "printf 'since x /srv/work\n' | timeout 8 bash -c 'exec 3<>/dev/tcp/127.0.0.1/7999; cat >&3 <&0; cat <&3 > /dev/null'; echo rc=\$?" | tail -n 1)
    hres gitshare.nfs.fsmonitor.eof INFO "the watcher's close seen in app-b through the relays: $_eof (rc=0 yes, rc=124 not within 8 s)"
    if _gs b 20 "cd /srv/work && timeout 15 /opt/gitnfs/fsmon-hook 2 x | tr '\0' '\n' | head -n 1" | grep -q '^gitshare:'; then
      _gs_suite b nfs+fsmon-b /srv/work disk-b "--ops $GSH_GITOPS $GSH_FSMON"
    else
      hres gitshare.nfs.fsmonitor INFO "not measured: no watcher path from app-b to app-a (needs vsock 7999 relayed like 2049: run/app-a-7999.sock and run/app-b-watch.sock)"
    fi
    _gs b 60 "sudo sh -c 'for g in node_modules target; do mount --bind /srv/local/gen/\$g /srv/work/\$g; done'" > /dev/null
    _gs_suite b nfs+gen-b /srv/work disk-b "--ops $GSH_HEAVY"
    _gs b 60 "sudo sh -c 'for g in node_modules target; do umount /srv/work/\$g; done'" > /dev/null
    # how soon app-b sees app-a's change, per mount option
    for _o in "vers=4.2,port=2049,hard" "$GSH_NFS" "$GSH_NFS,actimeo=0" "$GSH_NFS,actimeo=60" "$GSH_NFS,actimeo=60,nocto"; do
      _l=$(echo "$_o" | sed 's/port=2049,//; s/rsize=1048576,wsize=1048576,//; s/,hard//; s/[=,]/-/g')
      _gs_nfs_mount "$_o" > /dev/null
      _gs_visible_rows "nfs.$_l" /srv/work "" edit status add commit
    done
    _gs_nfs_mount "$GSH_NFS,actimeo=60" > /dev/null
    _gs_visible_rows "nfs.fsmonitor" /srv/work "$GSH_FSMON" status
    [ "${GITSHARE_STOP:-1}" = 1 ] && _gs_stop
  fi
  gitshare_cleanup
}

# LAST: the sandbox VM's nfsd stopped, then the sandbox VM killed, as the trusted VM sees it
_gs_stop() {
  _gs a 30 "sudo systemctl stop nfs-server" > /dev/null
  _t=$(date +%s)
  _gs b 40 "timeout 20 ls /srv/work > /dev/null; echo rc=\$?" > "$W/run/gitshare-stop.out"
  hres gitshare.nfs.server-stopped INFO "app-b ls /srv/work with app-a's nfsd stopped: $(tail -n 1 "$W/run/gitshare-stop.out") after $(( $(date +%s) - _t ))s (hard mount: 124 = hung until timeout)"
  _gs a 30 "sudo systemctl start nfs-server" > /dev/null
  _t=$(date +%s)
  _gs b 120 "timeout 100 ls /srv/work > /dev/null; echo rc=\$?" > "$W/run/gitshare-stop.out"
  hres gitshare.nfs.server-restarted INFO "app-b ls after nfsd started again: $(tail -n 1 "$W/run/gitshare-stop.out") in $(( $(date +%s) - _t ))s (grace period 10 s)"
  _p=$(cat "$W/run/app-a.pid" 2>/dev/null)
  if [ -n "$_p" ] && kill -0 "$_p" 2>/dev/null; then
    kill -KILL "$_p"
    _t=$(date +%s)
    _gs b 40 "timeout 20 stat /srv/work/README.md > /dev/null; echo rc=\$?" > "$W/run/gitshare-stop.out"
    hres gitshare.nfs.sandbox-killed INFO "app-b stat with app-a killed: $(tail -n 1 "$W/run/gitshare-stop.out") after $(( $(date +%s) - _t ))s"
    _gs b 60 "sudo timeout 20 umount -f /srv/work || sudo umount -l /srv/work; echo rc=\$?" > "$W/run/gitshare-stop.out"
    hres gitshare.nfs.sandbox-killed.umount INFO "app-b umount -f (or -l): $(tail -n 1 "$W/run/gitshare-stop.out")"
    if _gs b 30 "echo alive" | grep -q alive; then hres gitshare.nfs.sandbox-killed.trusted-alive PASS "app-b still answers ssh"
    else hres gitshare.nfs.sandbox-killed.trusted-alive FAIL "app-b does not answer ssh"; fi
  else
    hres gitshare.nfs.sandbox-killed INFO "not run: no live pid in run/app-a.pid"
  fi
}
