# Runs a part of the tests and watches the machine: before it is out of processes, memory or disk,
# it shows who took them and ends the tests it started.
set -u
stop="--test guard_stop"
case $V in
  cli-new) a="-p sekimore-vm" n=5 ;;
  full-new*) a="" n=2 ;;
  stop-after) a="-p sekimore-vm --bins --test approve --test boot_files --test console --test enter --test folders $stop" n=5 ;;
  stop-before) a="-p sekimore-vm $stop --test live --test secrets --test signing --test ssh --test vfkit_cli --test vfkit_fake" n=5 ;;
esac
case $V in *new*) mv crates/cli/tests/guard_stop.rs .github/ ;; esac
(
  for i in $(seq $n); do
    echo "round $i $(date -u +%T)"
    cargo test --no-fail-fast $a -- --nocapture || echo "ROUND FAILED"
  done
) > run.log 2>&1 &
t=$!
begin=$SECONDS; k=0; why=
while kill -0 $t 2>/dev/null; do
  sleep 2; k=$((k + 1))
  procs=$(ps -axo pid= | wc -l | tr -d ' ')
  free=$(vm_stat | awk '/Pages free|Pages inactive|Pages speculative/ {gsub(/\./,"",$NF); s+=$NF} END {print int(s*16/1024)}')
  swap=$(sysctl -n vm.swapusage | awk '{print int($6)}')
  disk=$(df -m / | awk 'NR==2 {print $4}')
  if [ $((k % 5)) -eq 0 ]; then echo "$(date -u +%T) procs $procs free $free MiB swap $swap MiB disk $disk MiB | $(grep -a '^test \|Running' run.log | tail -1 | cut -c1-110)"; fi
  [ "$procs" -gt 1200 ] && why="processes: $procs"
  [ "$free" -lt 250 ] && why="memory: $free MiB free"
  [ "$swap" -gt 4000 ] && why="swap: $swap MiB"
  [ "$disk" -lt 3000 ] && why="disk: $disk MiB free"
  [ $((SECONDS - begin)) -gt 660 ] && why="11 minutes"
  if [ -n "$why" ]; then
    echo "STOPPED for $why"
    ps -axo pid,ppid,stat,rss,etime,command | sort -k4 -n -r | head -40 | cut -c1-200
    ps -axo command= | cut -c1-100 | sort | uniq -c | sort -rn | head -15
    ps -axo pid=,ppid= > all.txt
    # its own descendants
    ids=$t; new=$t
    while [ -n "$new" ]; do
      new=$(for p in $new; do awk -v p="$p" '$2 == p {print $1}' all.txt; done)
      ids="$ids $new"
    done
    kill -9 $ids 2>/dev/null
    tail -c 6000 run.log
    exit 1
  fi
done
grep -a "^round\|FAILED\|panicked\|^test result" run.log
! grep -aq "FAILED" run.log
