# measurement only, never to be merged
cargo test -p sekimore-vm-sync --no-run 2>&1 | tail -8
bin() { ls -t target/debug/deps/$1-* target/debug/build/*/*/out/$1-* 2>/dev/null | grep -v '\.' | head -1; }
d=$(mktemp -d)
end=$(($(date +%s) + 2400))
sysctl -n hw.ncpu
for w in $(seq 5); do (r=0; while [ $(date +%s) -lt $end ]; do r=$((r+1)); for b in two_way hostile cut_short rescan; do
  if "$(bin $b)" > "$d/$b.$w.$r" 2>&1; then echo "PASS $b"; else echo "FAIL $b" ; fi >> "$d/sum.$w"; done; done) & done; wait
cat "$d"/sum.* | sort | uniq -c
uptime
grep -a -h -A25 'panicked' "$d"/[thcr]*.* | cut -c1-500 | head -400
