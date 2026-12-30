# measurement only, never to be merged
cargo test -p sekimore-vm-sync --test hostile --no-run 2>&1 | tail -2
b=$(ls -t target/debug/deps/hostile-* | grep -v '\.' | head -1)
d=$(mktemp -d)
# as in ci: the whole file at once, several times; then the one test, many at a time
for r in $(seq 6); do SAY=1 "$b" --nocapture > "$d/all.$r" 2>&1 || true; done
for w in $(seq 12); do (for r in $(seq 12); do SAY=1 "$b" --exact everything_deleted_at_once --nocapture > "$d/one.$w.$r" 2>&1 || true; done) & done; wait
grep -c '' /dev/null; echo "runs: $(ls "$d" | wc -l)"
grep -a -h -A1 'panicked' "$d"/* | grep -a -v panicked | cut -c1-500 | sort | uniq -c | head -40
n=0; for f in $(grep -a -l 'gone {' "$d"/*); do n=$((n+1)); [ $n -gt 3 ] && break; echo "=== $f"; grep -a -E '^[0-9.]+(ms|s|µs) ' "$f" | head -60; grep -a 'gone {' "$f" | cut -c1-600; done
