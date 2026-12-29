package main

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"slices"
	"sort"
	"strconv"
	"strings"
	"time"
)

// ---- folder sync: sync.py's agent in the zone VM (vsock 1030), sekivm-cable folders on the host ----

func (o *onevm) folders() {
	// as sync-setup.sh on macOS: the agent runs as the folder's owner, which zone-setup.sh set
	// (1000, or the shared map's 1000); zone-check.sh's files go first, the fixture is the content
	setup := "mkdir -p /srv/work /srv/sync-trash && find /srv/work /srv/sync-trash -mindepth 1 -delete && u=$(stat -c %u /srv/work) && " +
		"chown \"$u:$u\" /srv/sync-trash && systemctl stop sekivm-sync 2>/dev/null; systemctl reset-failed sekivm-sync 2>/dev/null; " +
		"systemd-run --unit=sekivm-sync --uid=\"$u\" --gid=\"$u\" -p Restart=always -p RestartSec=1 " +
		"/usr/bin/python3 /opt/spike/sync/sync.py agent --vsock " + fmt.Sprint(syncPort) + " --base /srv/work --trash /srv/sync-trash >/dev/null && " +
		"sleep 1 && systemctl is-active sekivm-sync"
	if s, code, err := o.ex("zone", setup, 30*time.Second); err != nil || code != 0 {
		o.m.row("folders.agent", "FAIL", "sync.py agent (vsock %d): exit %d %v %s", syncPort, code, errOr(err), firstLine(s))
		return
	}
	host := filepath.Join(o.work, "sync", "work")
	state := filepath.Join(o.work, "sync", "state")
	os.RemoveAll(filepath.Join(o.work, "sync"))
	if err := os.MkdirAll(host, 0o755); err != nil {
		o.m.row("folders.fixture", "FAIL", "%v", err)
		return
	}
	nfiles, bigSum, err := folderFixture(host)
	if err != nil {
		o.m.row("folders.fixture", "FAIL", "%v", err)
		return
	}
	base := []string{"folders", "-sock", o.sock("zone"), "-port", fmt.Sprint(syncPort), "-root", syncRootVM,
		"-host", host, "-state", state, "-stats", filepath.Join(o.res, "folders-stats.json")}
	t0 := time.Now()
	out, err := runFor(600*time.Second, o.self, append(base, "-once")...)
	if err != nil {
		o.m.row("folders.initial", "FAIL", "folders -once: %v: %s", err, tail(out, 3))
		return
	}
	d := time.Since(t0)
	s, _, _ := o.ex("zone", "find /srv/work -type f | wc -l; sha256sum /srv/work/big.bin | cut -d' ' -f1", 60*time.Second)
	f := strings.Fields(s)
	if len(f) == 2 && f[0] == fmt.Sprint(nfiles) && f[1] == bigSum {
		o.m.row("folders.initial", "PASS", "%d files (one of 64 MiB) host -> zone VM in %.1fs, sha256 of the big one matches", nfiles, d.Seconds())
	} else {
		o.m.row("folders.initial", "FAIL", "in the VM: %q (want %d files, %s)", strings.Join(f, " "), nfiles, bigSum)
	}

	loop := exec.Command(o.self, base...)
	lf, _ := os.Create(filepath.Join(o.res, "folders.err"))
	loop.Stdout, loop.Stderr = lf, lf
	if err := loop.Start(); err != nil {
		o.m.row("folders.run", "FAIL", "%v", err)
		return
	}
	o.m.pids["folders"] = []int{loop.Process.Pid}
	o.savePid("folders", loop.Process.Pid, o.self)
	defer func() { loop.Process.Kill(); loop.Wait(); lf.Close(); delete(o.m.pids, "folders") }()
	time.Sleep(2 * time.Second)

	// host -> VM, and the VM's write seen in sandbox at /work
	var up, down []float64
	for i := 0; i < 5; i++ {
		tok := token()
		p := filepath.Join(host, "latency", fmt.Sprintf("h%d.txt", i))
		os.MkdirAll(filepath.Dir(p), 0o755)
		t := time.Now()
		os.WriteFile(p, []byte(tok), 0o644)
		if o.poll(60*time.Second, func() bool {
			s, _, _ := o.ex("zone", fmt.Sprintf("cat /srv/work/latency/h%d.txt 2>/dev/null", i), 10*time.Second)
			return s == tok
		}) {
			up = append(up, time.Since(t).Seconds())
		}
	}
	o.m.row("folders.host-to-vm", rowOK(len(up) == 5), "a host write seen in the zone VM: %s", latencies(up, 5))
	if s, _, err := o.ex("zone", "incus exec sandbox -- cat /work/latency/h0.txt", 20*time.Second); err == nil && len(s) == 32 {
		o.m.row("folders.in-sandbox", "PASS", "sandbox reads the host's file at /work")
	} else {
		o.m.row("folders.in-sandbox", "INFO", "sandbox does not read /work/latency/h0.txt: %s", firstLine(s))
	}
	// VM -> host: written by dev in trusted (or as uid 1000 in the VM when there is no container)
	for i := 0; i < 5; i++ {
		tok := token()
		w := fmt.Sprintf("incus exec trusted --user 1000 --group 1000 -- sh -c 'echo -n %s > /work/latency/v%d.txt' 2>/dev/null || "+
			"setpriv --reuid 1000 --regid 1000 --clear-groups sh -c 'echo -n %s > /srv/work/latency/v%d.txt'", tok, i, tok, i)
		t := time.Now()
		if _, code, err := o.ex("zone", w, 20*time.Second); err != nil || code != 0 {
			continue
		}
		p := filepath.Join(host, "latency", fmt.Sprintf("v%d.txt", i))
		if o.poll(60*time.Second, func() bool { b, _ := os.ReadFile(p); return string(b) == tok }) {
			down = append(down, time.Since(t).Seconds())
		}
	}
	o.m.row("folders.vm-to-host", rowOK(len(down) == 5), "a write in trusted's /work seen on the host: %s", latencies(down, 5))
	// names Windows cannot hold, and two names that differ only in case: refused, not written
	o.ex("zone", "mkdir -p /srv/work/refuse && cd /srv/work/refuse && echo x > aux.txt && echo x > 'a:b' && echo x > A.txt && echo y > a.txt && chown -R 1000:1000 .", 10*time.Second)
	// the stats name every refused path: wait until all four are there (not just "nothing yet")
	want := []string{"refuse/aux.txt", "refuse/a:b", "refuse/A.txt", "refuse/a.txt"}
	var missing []string
	for t0 := time.Now(); time.Since(t0) < 60*time.Second; time.Sleep(2 * time.Second) {
		missing = missingRefusals(filepath.Join(o.res, "folders-stats.json"), want)
		if len(missing) == 0 {
			break
		}
	}
	var there []string
	for _, n := range []string{"aux.txt", "a_b", "A.txt", "a.txt"} {
		if _, err := os.Lstat(filepath.Join(host, "refuse", n)); err == nil {
			there = append(there, n)
		}
	}
	switch {
	case len(there) > 0:
		o.m.row("folders.refused", "FAIL", "written on the host: %s", strings.Join(there, " "))
	case len(missing) > 0:
		o.m.row("folders.refused", "FAIL", "not in the stats' refused list after 60s: %s", strings.Join(missing, " "))
	default:
		o.m.row("folders.refused", "PASS", "aux.txt, a:b and A.txt + a.txt made in the VM: refused (in the stats), none written on the host")
	}
	o.ex("zone", "rm -rf /srv/work/refuse", 10*time.Second)
}

// missingRefusals: the paths of want that the folders stats file does not list as refused
func missingRefusals(statsFile string, want []string) []string {
	var st folderStats
	b, err := os.ReadFile(statsFile)
	if err == nil {
		err = json.Unmarshal(b, &st)
	}
	got := map[string]bool{}
	for _, r := range st.Refused {
		got[r.Path] = true
	}
	var miss []string
	for _, w := range want {
		if !got[w] {
			miss = append(miss, w)
		}
	}
	return miss
}

func folderFixture(dir string) (int, string, error) {
	n := 0
	for d := 0; d < 10; d++ {
		sub := filepath.Join(dir, "src", fmt.Sprintf("d%02d", d))
		if err := os.MkdirAll(sub, 0o755); err != nil {
			return 0, "", err
		}
		for i := 0; i < 100; i++ {
			b := make([]byte, 1024)
			rand.Read(b)
			if err := os.WriteFile(filepath.Join(sub, fmt.Sprintf("f%03d.txt", i)), b, 0o644); err != nil {
				return 0, "", err
			}
			n++
		}
	}
	big := make([]byte, 64<<20)
	rand.Read(big)
	if err := os.WriteFile(filepath.Join(dir, "big.bin"), big, 0o644); err != nil {
		return 0, "", err
	}
	h := sha256.Sum256(big)
	return n + 1, hex.EncodeToString(h[:]), nil
}

func token() string {
	b := make([]byte, 16)
	rand.Read(b)
	return hex.EncodeToString(b)
}

func (o *onevm) poll(tmo time.Duration, ok func() bool) bool {
	for end := time.Now().Add(tmo); time.Now().Before(end); time.Sleep(100 * time.Millisecond) {
		if ok() {
			return true
		}
	}
	return false
}

func latencies(v []float64, want int) string {
	if len(v) == 0 {
		return fmt.Sprintf("0 of %d arrived in 60s", want)
	}
	sort.Float64s(v)
	return fmt.Sprintf("%d of %d, median %.2fs, max %.2fs", len(v), want, v[len(v)/2], v[len(v)-1])
}

func rowOK(ok bool) string {
	if ok {
		return "PASS"
	}
	return "FAIL"
}

// runFor runs a command with a time limit and returns its combined output
func runFor(tmo time.Duration, exe string, args ...string) (string, error) {
	c := exec.Command(exe, args...)
	var b strings.Builder
	c.Stdout, c.Stderr = &b, &b
	if err := c.Start(); err != nil {
		return "", err
	}
	done := make(chan error, 1)
	go func() { done <- c.Wait() }()
	select {
	case err := <-done:
		return b.String(), err
	case <-time.After(tmo):
		c.Process.Kill()
		<-done
		return b.String(), fmt.Errorf("killed after %s", tmo)
	}
}

// ---- memory -----------------------------------------------------------------------------------

func (o *onevm) memory() {
	for _, x := range []struct {
		vm string
		v  *vmProc
	}{{"gw", o.gw}, {"zone", o.zn}} {
		var ws, priv uint64
		for _, p := range x.v.pids() {
			if w, pr, err := processMem(p); err == nil {
				ws += w
				priv += pr
			}
		}
		g, _, _ := o.ex(x.vm, "free -m | awk '/^Mem:/ { print \"used \" $3 \" MiB, buff/cache \" $6 \" MiB, available \" $7 \" MiB of \" $2 }'", 10*time.Second)
		o.m.row("mem."+x.vm, "INFO", "host: openvmm working set %d MiB, private %d MiB (VM RAM %s); guest: %s",
			ws>>20, priv>>20, x.v.spec.Mem, strings.TrimSpace(g))
	}
	c, _, _ := o.ex("zone", "for c in sandbox trusted; do v=$(incus query /1.0/instances/$c/state 2>/dev/null | jq -r '.memory.usage // 0'); printf '%s %s MiB; ' $c $(( ${v:-0} / 1048576 )); done", 30*time.Second)
	o.m.row("mem.containers", "INFO", "%s", strings.TrimSpace(c))
}

// balloonProbe: whether the guest has the balloon device, its driver bound, and free page
// reporting negotiated (VIRTIO_BALLOON_F_REPORTING is feature bit 5: the 6th character of
// the device's features file)
const balloonProbe = `modprobe virtio_balloon 2>/dev/null; n=0; dev=; for d in /sys/bus/virtio/devices/*; do ` +
	`[ "$(cat $d/device 2>/dev/null)" = 0x0005 ] && { n=$((n+1)); dev=$d; }; done; printf 'balloon devices %s; ' $n; ` +
	`if [ -n "$dev" ] && [ -e "$dev/driver" ]; then printf 'driver %s bound to %s; reporting feature bit %s; ' ` +
	`"$(basename "$(readlink "$dev/driver")")" "$(basename "$dev")" "$(cut -c6 "$dev/features")"; else printf 'no driver bound; '; fi; ` +
	`grep -h '^CONFIG_PAGE_REPORTING=\|^CONFIG_VIRTIO_BALLOON=' /boot/config-$(uname -r) 2>/dev/null | tr '\n' ' '; ` +
	`[ -r /sys/module/page_reporting/parameters/page_reporting_order ] && printf 'page_reporting_order %s' "$(cat /sys/module/page_reporting/parameters/page_reporting_order)"; true`

const memFreeKB = `awk '/^MemFree:/ { print $2 }' /proc/meminfo`

// memMinFreed: below this the guest freed too little to judge the host side
const memMinFreed = 256 << 20

// memVerdict: free page reporting gave the host back at least half of what the guest freed,
// and openvmm released the pages (a Released discard outcome, or private bytes (commit) down by
// at least half of the freed). A working set that drops while nothing is released is only a
// trim of the working set: INFO, the pages stay committed to openvmm.
func memVerdict(freed, wsDrop, privDrop uint64, outcomes []string) (string, string) {
	switch {
	case freed < memMinFreed:
		return "INFO", fmt.Sprintf("the guest freed under %d MiB: nothing to judge", memMinFreed>>20)
	case wsDrop < freed/2:
		return "FAIL", ""
	case slices.Contains(outcomes, "Released"):
		return "PASS", "released (DiscardVirtualMemory)"
	case privDrop >= freed/2:
		return "PASS", "released (private bytes dropped)"
	case slices.Contains(outcomes, "Trimmed"):
		return "INFO", "the pages were trimmed from the working set but not released (private unchanged)"
	default:
		return "INFO", "the working set dropped but no page was released (no Released outcome, private unchanged)"
	}
}

func vmMem(v *vmProc) (ws, priv uint64) {
	for _, p := range v.pids() {
		if w, pr, err := processMem(p); err == nil {
			ws += w
			priv += pr
		}
	}
	return
}

func parseKB(s string) (uint64, error) {
	n, err := strconv.ParseUint(strings.TrimSpace(s), 10, 64)
	return n << 10, err
}

// memReturn (the balloon): fill 1 GiB of page cache, drop the guest's caches (page cache is not
// free memory, so the balloon does not report it), compact, then poll openvmm's working set for
// up to 60s (reporting runs every ~2s in batches)
func (o *onevm) memReturn(step, vm string, v *vmProc) {
	b, _, err := o.ex(vm, balloonProbe, 30*time.Second)
	if err != nil {
		o.m.row(step+".balloon", "FAIL", "control channel: %v", err)
		return
	}
	o.m.row(step+".balloon", "INFO", "%s", strings.TrimSpace(b))
	out, code, err := o.ex(vm, "dd if=/dev/urandom of=/var/tmp/sekivm-mem.bin bs=1M count=1024 status=none && cat /var/tmp/sekivm-mem.bin > /dev/null && "+memFreeKB, 300*time.Second)
	mf0, perr := parseKB(out)
	if err != nil || code != 0 || perr != nil {
		o.m.row(step, "FAIL", "filling 1 GiB of page cache in the guest: exit %d %v %s", code, errOr(err), firstLine(out))
		return
	}
	time.Sleep(3 * time.Second)
	ws0, pr0 := vmMem(v)
	bc0 := v.balloonCounters()
	out, code, err = o.ex(vm, "rm -f /var/tmp/sekivm-mem.bin; sync; echo 3 > /proc/sys/vm/drop_caches; echo 1 > /proc/sys/vm/compact_memory 2>/dev/null; "+memFreeKB, 120*time.Second)
	mf1, perr := parseKB(out)
	if err != nil || code != 0 || perr != nil {
		o.m.row(step, "FAIL", "drop_caches in the guest: exit %d %v %s", code, errOr(err), firstLine(out))
		return
	}
	var freed uint64
	if mf1 > mf0 {
		freed = mf1 - mf0
	}
	t0 := time.Now()
	ws, pr := ws0, pr0
	// why: how openvmm discarded (its log): a working set that drops while private (commit)
	// stays is only a trim, not a release
	logs := func() string {
		var l string
		for _, f := range []string{v.errPath, v.outPath} {
			if b, err := os.ReadFile(f); err == nil {
				l += string(b)
			}
		}
		return l
	}
	var drop, pdrop uint64
	var outs []string
	st, note := "", ""
	for {
		time.Sleep(2 * time.Second)
		ws, pr = vmMem(v)
		drop, pdrop = 0, 0
		if ws0 > ws {
			drop = ws0 - ws
		}
		if pr0 > pr {
			pdrop = pr0 - pr
		}
		outs = discardOutcomeList(logs())
		st, note = memVerdict(freed, drop, pdrop, outs)
		if st == "PASS" || time.Since(t0) >= 60*time.Second {
			break
		}
	}
	if note != "" {
		note = "; " + note
	}
	o.m.row(step, st, "guest freed %d MiB (MemFree %d -> %d MiB) by drop_caches + compact; openvmm working set %d -> %d MiB (-%d MiB, want at least half of the freed), private (commit) %d -> %d MiB (-%d MiB), %.0fs after; balloon: %s; discard outcomes: %s%s",
		freed>>20, mf0>>20, mf1>>20, ws0>>20, ws>>20, drop>>20, pr0>>20, pr>>20, pdrop>>20, time.Since(t0).Seconds(),
		counterDelta(bc0, v.balloonCounters()), joinOutcomes(outs), note)
}

// the virtio-balloon device's inspect counters (the fork's), by name
var balloonCounterNames = []string{"reported_bytes", "discarded_bytes", "unsupported_bytes", "errors", "inflated_bytes", "deflated_bytes"}

var reInspectNum = regexp.MustCompile(`\b(reported_bytes|discarded_bytes|unsupported_bytes|errors|inflated_bytes|deflated_bytes)\s*:\s*(\d+)`)

// parseBalloonCounters: the counters near reported_bytes in an inspect dump (its path in the
// tree is not fixed, and other devices have an errors counter too: only the neighbourhood
// of the balloon's own reported_bytes counts)
func parseBalloonCounters(dump string) map[string]uint64 {
	i := strings.LastIndex(dump, "reported_bytes")
	if i < 0 {
		return nil
	}
	lo, hi := max(i-800, 0), min(i+800, len(dump))
	c := map[string]uint64{}
	for _, m := range reInspectNum.FindAllStringSubmatch(dump[lo:hi], -1) {
		n, _ := strconv.ParseUint(m[2], 10, 64)
		c[m[1]] = n
	}
	return c
}

// balloonCounters: "x -r" (inspect, recursive) on the REPL; the dump goes to openvmm's stdout
func (v *vmProc) balloonCounters() map[string]uint64 {
	st, err := os.Stat(v.outPath)
	if err != nil || v.repl("x -r") != nil {
		return nil
	}
	off := st.Size()
	var last int64 = -1
	for end := time.Now().Add(10 * time.Second); time.Now().Before(end); time.Sleep(500 * time.Millisecond) {
		st, err := os.Stat(v.outPath)
		if err != nil {
			return nil
		}
		if st.Size() > off && st.Size() == last { // grown, then still for 500 ms: the dump is complete
			break
		}
		last = st.Size()
	}
	b, err := os.ReadFile(v.outPath)
	if err != nil || int64(len(b)) <= off {
		return nil
	}
	return parseBalloonCounters(string(b[off:]))
}

// counterDelta: each counter after, and its change since before, in MiB for bytes
func counterDelta(before, after map[string]uint64) string {
	if after == nil {
		return "no counters in openvmm's inspect output"
	}
	var out []string
	for _, n := range balloonCounterNames {
		a, ok := after[n]
		if !ok {
			continue
		}
		d := int64(a) - int64(before[n])
		if strings.HasSuffix(n, "_bytes") {
			out = append(out, fmt.Sprintf("%s %d MiB (%+d)", strings.TrimSuffix(n, "_bytes"), a>>20, d>>20))
		} else {
			out = append(out, fmt.Sprintf("%s %d (%+d)", n, a, d))
		}
	}
	return strings.Join(out, ", ")
}

var reDiscard = regexp.MustCompile(`first guest memory discard of this kind.*?outcome=(\w+)|outcome=(\w+).*?first guest memory discard of this kind`)

// discardOutcomeList: openvmm logs the first discard of each kind: Released
// (DiscardVirtualMemory), Reset (MEM_RESET), Trimmed (only the working set trimmed)
func discardOutcomeList(log string) []string {
	var out []string
	for _, m := range reDiscard.FindAllStringSubmatch(log, -1) {
		if k := m[1] + m[2]; !slices.Contains(out, k) {
			out = append(out, k)
		}
	}
	return out
}

func joinOutcomes(out []string) string {
	if len(out) == 0 {
		return "none logged"
	}
	return strings.Join(out, " ")
}

// memPrivate (the fork, with the balloon): the zone-sized VM on private guest RAM
// (shared=off, no file), the only backing where DiscardVirtualMemory can release pages
func (o *onevm) memPrivate() {
	s := o.spec("zone", "mem-private")
	s.MemPriv, s.Balloon = true, true
	v, err := o.start(s, "mem-private")
	if err != nil {
		o.m.row("mem.return.private", "FAIL", "%v", err)
		return
	}
	defer v.stop(20 * time.Second)
	if !o.started(v, "mem.return.private.start") {
		return
	}
	if _, err := o.waitCtl("zone", v, 300*time.Second); err != nil {
		o.m.row("mem.return.private", "FAIL", "%v", err)
		return
	}
	o.memReturn("mem.return.private", "zone", v)
	o.ex("zone", "systemctl poweroff", 10*time.Second)
	v.waitExit(120 * time.Second)
}

// ---- TRIM on the zone VM's own disk (a raw file, OpenVMM's disk_file backend) -----------------

func (o *onevm) trimRaw() {
	f := filepath.Join(o.vmDir("zone"), "disk.raw")
	if sp, err := isSparse(f); err == nil {
		o.m.row("trim.raw.sparse", "INFO", "disk.raw has the NTFS sparse flag: %v (sekivm-cable sparsecopy sets it; the fork's openvmm sets it on open)", sp)
	}
	// upstream OpenVMM offers no discard on a raw file: INFO; the fork punches trimmed ranges
	o.trim("trim.raw", "zone", f, "/var/tmp", "/", o.fork)
}

// trimWant: fstrim gave most of the 1 GiB back to the host file (fstrim trims all free
// space, so more may come back than was written)
const trimWant = 768 << 20

// trim: write 1 GiB in the guest, delete it, fstrim, and what the host file holds at each step;
// judge: PASS when the host file's allocation drops by trimWant or more, else FAIL
func (o *onevm) trim(step, vm, file, dir, mnt string, judge bool) {
	disc, _, _ := o.ex(vm, "lsblk -ndo NAME,SIZE,DISC-MAX | tr -s ' ' | tr '\\n' ';'", 10*time.Second)
	h0, err := sizesOf(file)
	if err != nil {
		o.m.row(step, "FAIL", "host file: %v", err)
		return
	}
	if _, code, err := o.ex(vm, fmt.Sprintf("dd if=/dev/urandom of=%s/sekivm-trim.bin bs=1M count=1024 conv=fsync status=none", dir), 300*time.Second); err != nil || code != 0 {
		o.m.row(step, "FAIL", "writing 1 GiB in the guest: exit %d %v", code, errOr(err))
		return
	}
	h1, err1 := sizesOf(file)
	ft, _, _ := o.ex(vm, fmt.Sprintf("rm -f %s/sekivm-trim.bin; sync; fstrim -v %s 2>&1", dir, mnt), 300*time.Second)
	time.Sleep(5 * time.Second)
	h2, err2 := sizesOf(file)
	if err1 != nil || err2 != nil {
		// a zero size read as "everything came back" would be a false PASS
		o.m.row(step, "FAIL", "host file after the write / after fstrim: %v %v", errOr(err1), errOr(err2))
		return
	}
	st := "INFO"
	if judge {
		st = rowOK(h1.alloc-h2.alloc >= trimWant)
	}
	o.m.row(step, st, "guest disks (name size discard-max): %s 1 GiB written: host file allocated %+d MiB; deleted + fstrim (%s): %+d MiB (length %d MiB, allocated %d MiB at the end)",
		strings.TrimSpace(disc), (h1.alloc-h0.alloc)>>20, strings.TrimSpace(firstLine(ft)), (h2.alloc-h1.alloc)>>20, h2.len>>20, h2.alloc>>20)
}

// ---- pause / resume (OpenVMM's REPL) -----------------------------------------------------------

var reGuestClock = regexp.MustCompile(`^\d+\.\d+$`)

// guestOffset: guest clock minus host clock, in seconds
func (o *onevm) guestOffset(vm string) (float64, error) {
	t := time.Now()
	s, _, err := o.ex(vm, "date +%s.%N", 10*time.Second)
	if err != nil {
		return 0, err
	}
	s = strings.TrimSpace(s)
	if !reGuestClock.MatchString(s) {
		return 0, fmt.Errorf("date: %q", s)
	}
	g, _ := strconv.ParseFloat(s, 64)
	mid := t.Add(time.Since(t) / 2)
	return g - float64(mid.UnixNano())/1e9, nil
}

func (o *onevm) pause() {
	off0, _ := o.guestOffset("zone")
	pids := map[string][]int{"openvmm-zone": o.zn.pids()}
	if err := o.zn.repl("pause"); err != nil {
		o.m.row("pause", "FAIL", "REPL: %v", err)
		return
	}
	time.Sleep(2 * time.Second)
	c0 := cpuSample(pids)
	t0 := time.Now()
	_, _, err := o.ex("zone", "true", 5*time.Second)
	time.Sleep(10*time.Second - time.Since(t0))
	cpu := cpuPercent(c0, cpuSample(pids), time.Since(t0))
	ctl := "the control channel answered while paused"
	if err != nil {
		ctl = "no answer from the control channel while paused"
	}
	o.m.row("pause.paused", "INFO", "10s paused: %s; %s", cpu, ctl)
	if err := o.zn.repl("resume"); err != nil {
		o.m.row("pause.resume", "FAIL", "REPL: %v", err)
		return
	}
	t1 := time.Now()
	if !o.poll(60*time.Second, func() bool { _, c, err := o.ex("zone", "true", 5*time.Second); return err == nil && c == 0 }) {
		o.m.row("pause.resume", "FAIL", "no control channel 60s after resume")
		return
	}
	back := time.Since(t1)
	off1, err := o.guestOffset("zone")
	jump := "not measured"
	if err == nil {
		jump = fmt.Sprintf("guest clock %+.1fs against the host (before the pause %+.1fs)", off1, off0)
	}
	p, _, _ := o.ex("zone", "incus exec sandbox -- ping -c 3 -W 2 10.100.1.1 >/tmp/ping 2>&1; r=$?; tail -n 2 /tmp/ping | tr '\\n' ' '; echo \"rc=$r\"", 30*time.Second)
	o.m.row("pause.resume", rowOK(strings.HasSuffix(strings.TrimSpace(p), "rc=0")), "control channel back %.1fs after resume; %s; sandbox -> its gateway: %s", back.Seconds(), jump, strings.TrimSpace(p))
}

func (o *onevm) halt() {
	for _, x := range []struct {
		vm string
		v  *vmProc
	}{{"zone", o.zn}, {"gw", o.gw}} {
		if x.v == nil || x.v.exited() {
			continue
		}
		o.ex(x.vm, "systemctl poweroff", 10*time.Second)
		if !x.v.waitExit(120 * time.Second) {
			o.m.row(x.vm+".halt", "INFO", "openvmm still up 120s after poweroff: killed")
		}
	}
	o.stopRelays()
	o.gw, o.zn = nil, nil
}

// ---- probes: each its own boot of the zone VM's disk ---------------------------------------------

func (o *onevm) probes() {
	if !o.skip["direct"] {
		o.direct()
	}
	o.m.row("image.tuned", "INFO", "%s", tunedImageNote(runtime.GOARCH))
	if !o.skip["snapshot"] {
		o.snapshot(false)
		o.snapshot(true)
	}
	if o.balloon && !o.skip["mem-private"] {
		o.memPrivate()
	}
	if o.balloon && !o.skip["balloon-snap"] {
		o.balloonSnap()
	}
	if !o.skip["vhdx"] {
		o.vhdx()
	}
}

func (o *onevm) direct() {
	if o.kernel == "" {
		o.m.row("direct.boot", "INFO", "not run: no kernel pulled from the zone VM")
		return
	}
	s := o.spec("zone", "direct")
	s.Kernel, s.Initrd, s.Cmdline = o.kernel, o.initrd, o.cmdline
	v, err := o.start(s, "direct")
	if err != nil {
		o.m.row("direct.boot", "FAIL", "%v", err)
		return
	}
	defer v.stop(20 * time.Second)
	if !o.started(v, "direct.start") {
		return
	}
	d, err := o.waitCtl("zone", v, 300*time.Second)
	if err != nil {
		o.m.row("direct.boot", "FAIL", "%v", err)
		return
	}
	o.m.row("direct.boot", "PASS", "Linux direct boot (-k/-r/-c, no UEFI): control channel %.1fs after start (UEFI: %.1fs); cmdline %s", d.Seconds(), o.uefiCtl.Seconds(), o.cmdline)
	o.ex("zone", "systemctl poweroff", 10*time.Second)
	v.waitExit(120 * time.Second)
}

var reHB = regexp.MustCompile(`SEKIVM-HB ([0-9.]+) ([0-9]+)`)

// lastHB: the newest heartbeat in a serial log (uptime, guest unix time)
func lastHB(file string) (float64, int64, bool) {
	b, err := os.ReadFile(file)
	if err != nil {
		return 0, 0, false
	}
	m := reHB.FindAllStringSubmatch(string(b), -1)
	if len(m) == 0 {
		return 0, 0, false
	}
	u, _ := strconv.ParseFloat(m[len(m)-1][1], 64)
	t, _ := strconv.ParseInt(m[len(m)-1][2], 10, 64)
	return u, t, true
}

// snapshot: boot with file-backed RAM, save-snapshot, quit, --restore; the guest's heartbeat on
// COM1 (sekivm-heartbeat.service) says whether it went on where it was. With vsock, a token
// written to the guest's /run (tmpfs) before the save and read back over the control channel
// after the restore says that the channel reconnected to the same guest. Upstream OpenVMM cannot
// save vsock (INFO); the fork can, and then every row is PASS/FAIL.
func (o *onevm) snapshot(vsock bool) {
	name := "novsock"
	if vsock {
		name = "vsock"
	}
	step := "snapshot." + name
	judged := vsock && o.fork
	sd := filepath.Join(o.work, "snap")
	dir := filepath.Join(sd, name)
	mem := filepath.Join(sd, name+"-mem.bin")
	os.RemoveAll(dir)
	os.Remove(mem)
	os.MkdirAll(sd, 0o755)
	defer func() { os.RemoveAll(dir); os.Remove(mem) }()
	s := o.spec("zone", "snap-"+name)
	s.Mem, s.MemFile = "2G", mem
	if !vsock {
		s.Vsock = ""
	}
	v, err := o.start(s, "snap-"+name)
	if err != nil {
		o.m.row(step+".save", "FAIL", "%v", err)
		return
	}
	defer v.stop(20 * time.Second)
	if !o.started(v, step+".start") {
		return
	}
	// saved at 60s of uptime or later: a VM that boots afresh instead of restoring shows a smaller one
	if !o.poll(360*time.Second, func() bool { u, _, ok := lastHB(s.Com1); return ok && u > 60 }) {
		o.m.row(step+".save", "FAIL", "no heartbeat past 60s of uptime on COM1 in 360s (file-backed RAM, %s)", name)
		return
	}
	tok := ""
	if vsock {
		if _, err := o.waitCtl("zone", v, 120*time.Second); err != nil {
			o.m.row(step+".save", "FAIL", "control channel before the save: %v", err)
			return
		}
		tok = token()
		if _, code, err := o.ex("zone", "echo "+tok+" > /run/sekivm-snap.tok", 10*time.Second); err != nil || code != 0 {
			o.m.row(step+".save", "FAIL", "writing the token before the save: exit %d %v", code, errOr(err))
			return
		}
	}
	q, err := replPath(dir)
	if err != nil {
		o.m.row(step+".save", "FAIL", "%v", err)
		return
	}
	t0 := time.Now()
	v.repl("save-snapshot " + q)
	hit, errTail := v.waitErr(300*time.Second, "snapshot saved", "save-snapshot failed")
	savedAt, _, _ := lastHB(s.Com1)
	if hit != "snapshot saved" {
		st := "INFO"
		if judged {
			st = "FAIL"
		}
		o.m.row(step+".save", st, "save-snapshot (%s) did not save: %s", name, errTail)
		return
	}
	o.m.row(step+".save", "PASS", "save-snapshot (%s) in %.1fs at guest uptime %.0fs", name, time.Since(t0).Seconds(), savedAt)
	v.stop(20 * time.Second)
	r := o.spec("zone", "restore-"+name)
	r.Mem, r.Restore = "2G", dir
	if !vsock {
		r.Vsock = ""
	}
	rv, err := o.start(r, "restore-"+name)
	if err != nil {
		o.m.row(step+".restore", "FAIL", "%v", err)
		return
	}
	defer rv.stop(20 * time.Second)
	// the reconnect is timed from openvmm's start, so its poll starts now (started() waits 5s)
	type reconn struct {
		d   time.Duration
		got string
		err error
	}
	rc := make(chan reconn, 1)
	if vsock {
		go func() {
			var last error
			for end := time.Now().Add(120 * time.Second); time.Now().Before(end) && !rv.exited(); time.Sleep(250 * time.Millisecond) {
				out, code, err := o.ex("zone", "cat /run/sekivm-snap.tok", 5*time.Second)
				if err == nil && code == 0 {
					rc <- reconn{d: time.Since(rv.started), got: strings.TrimSpace(out)}
					return
				}
				last = err
				if err == nil {
					last = fmt.Errorf("exit %d: %s", code, firstLine(out))
				}
			}
			rc <- reconn{err: fmt.Errorf("no answer in 120s: %v", errOr(last))}
		}()
	}
	if !o.started(rv, step+".restore-start") {
		return
	}
	var up float64
	var gt int64
	if !o.poll(120*time.Second, func() bool { var ok bool; up, gt, ok = lastHB(r.Com1); return ok }) {
		o.m.row(step+".restore", "FAIL", "no heartbeat on COM1 in 120s after --restore")
		return
	}
	st := "PASS"
	if up < savedAt {
		st = "FAIL" // it booted afresh
	}
	o.m.row(step+".restore", st, "first heartbeat %.1fs after start, guest uptime %.0fs (saved at %.0fs); guest clock %+ds against the host",
		time.Since(rv.started).Seconds(), up, savedAt, gt-time.Now().Unix())
	if vsock {
		x := <-rc
		st, why := reconnectVerdict(tok, x.got, x.err)
		o.m.row(step+".reconnect", st, "%s; %.1fs after openvmm started (the vsock device resets every connection on restore; the host dials anew per command)", why, x.d.Seconds())
	}
}

// reconnectVerdict: the control channel answered after the restore with the token written before
// the save (the same guest, not a fresh boot)
func reconnectVerdict(want, got string, err error) (string, string) {
	switch {
	case err != nil:
		return "FAIL", fmt.Sprintf("control channel after restore: %v", err)
	case got != want:
		return "FAIL", fmt.Sprintf("control channel answered but /run/sekivm-snap.tok is %q, not the token written before the save", firstLine(got))
	default:
		return "PASS", "a fresh vsock round trip over the control channel read back the token written before the save"
	}
}

// balloonSnap (the fork, with the balloon): memory return on file-backed guest RAM (the kind
// save-snapshot needs), then save and restore with the balloon, and memory return on the
// restored VM. A balloon that cannot be saved ends it with an INFO row.
func (o *onevm) balloonSnap() {
	step := "snapshot.balloon"
	sd := filepath.Join(o.work, "snap")
	dir := filepath.Join(sd, "balloon")
	mem := filepath.Join(sd, "balloon-mem.bin")
	os.RemoveAll(dir)
	os.Remove(mem)
	os.MkdirAll(sd, 0o755)
	defer func() { os.RemoveAll(dir); os.Remove(mem) }()
	s := o.spec("zone", "snap-balloon")
	s.Mem, s.MemFile, s.Balloon = "2G", mem, true
	v, err := o.start(s, "snap-balloon")
	if err != nil {
		o.m.row(step+".save", "FAIL", "%v", err)
		return
	}
	defer v.stop(20 * time.Second)
	if !o.started(v, step+".start") {
		return
	}
	if _, err := o.waitCtl("zone", v, 300*time.Second); err != nil {
		o.m.row(step+".save", "FAIL", "%v", err)
		return
	}
	o.memReturn("mem.return.filebacked", "zone", v)
	q, err := replPath(dir)
	if err != nil {
		o.m.row(step+".save", "FAIL", "%v", err)
		return
	}
	t0 := time.Now()
	v.repl("save-snapshot " + q)
	if hit, errTail := v.waitErr(300*time.Second, "snapshot saved", "save-snapshot failed"); hit != "snapshot saved" {
		o.m.row(step+".save", "INFO", "save-snapshot with the balloon did not save (mem.return.restored not run): %s", errTail)
		return
	}
	o.m.row(step+".save", "PASS", "save-snapshot with the balloon in %.1fs", time.Since(t0).Seconds())
	v.stop(20 * time.Second)
	r := o.spec("zone", "restore-balloon")
	r.Mem, r.Restore, r.Balloon = "2G", dir, true
	rv, err := o.start(r, "restore-balloon")
	if err != nil {
		o.m.row(step+".restore", "FAIL", "%v", err)
		return
	}
	defer rv.stop(20 * time.Second)
	if !o.started(rv, step+".restore-start") {
		return
	}
	d, err := o.waitCtl("zone", rv, 120*time.Second)
	if err != nil {
		o.m.row(step+".restore", "FAIL", "%v", err)
		return
	}
	o.m.row(step+".restore", "PASS", "control channel %.1fs after openvmm started with --restore", d.Seconds())
	o.memReturn("mem.return.restored", "zone", rv)
}

// vhdx: a dynamic VHDX data disk (OpenVMM opens .vhdx through the kernel's VHD parser on Windows)
func (o *onevm) vhdx() {
	p := filepath.Join(o.work, "trim-data.vhdx")
	os.Remove(p)
	defer os.Remove(p)
	if err := createVhdx(p, 8<<30); err != nil {
		o.m.row("trim.vhdx", "INFO", "no VHDX made: %v", err)
		return
	}
	s := o.spec("zone", "vhdx")
	s.Disks = append(s.Disks, p)
	v, err := o.start(s, "vhdx")
	if err != nil {
		o.m.row("trim.vhdx", "FAIL", "%v", err)
		return
	}
	defer v.stop(20 * time.Second)
	select {
	case <-v.done:
		b, _ := os.ReadFile(v.errPath)
		o.m.row("trim.vhdx", "INFO", "openvmm did not start with a .vhdx disk as this user: %s", tail(string(b), 3))
		return
	case <-time.After(5 * time.Second):
	}
	if _, err := o.waitCtl("zone", v, 300*time.Second); err != nil {
		o.m.row("trim.vhdx", "FAIL", "%v", err)
		return
	}
	dev, _, _ := o.ex("zone", "lsblk -ndbo NAME,SIZE | awk '$2 == 8589934592 { print $1; exit }'", 10*time.Second)
	dev = strings.TrimSpace(dev)
	if dev == "" {
		o.m.row("trim.vhdx", "FAIL", "no 8 GiB disk in the guest")
		return
	}
	if _, code, err := o.ex("zone", fmt.Sprintf("mkfs.ext4 -q -E nodiscard /dev/%s && mkdir -p /mnt/sekivm-trim && mount -o nodiscard /dev/%s /mnt/sekivm-trim", dev, dev), 120*time.Second); err != nil || code != 0 {
		o.m.row("trim.vhdx", "FAIL", "mkfs/mount /dev/%s: exit %d %v", dev, code, errOr(err))
		return
	}
	// INFO even with the fork: a .vhdx goes through Windows' vhdmp, which the fork does not change
	o.trim("trim.vhdx", "zone", p, "/mnt/sekivm-trim", "/mnt/sekivm-trim", false)
	o.ex("zone", "umount /mnt/sekivm-trim; systemctl poweroff", 30*time.Second)
	v.waitExit(120 * time.Second)
}

// tunedImageNote: why the tuned image (spike/vz-wiring/image) is not used here. It is locked for
// arm64 only and built in a vz builder VM on macOS; its kernel and initrd could direct-boot an arm64
// host's zone VM, once it is built somewhere this kit can fetch it from.
func tunedImageNote(goarch string) string {
	if goarch == "arm64" {
		return "the tuned image (spike/vz-wiring/image) is locked for arm64 and would fit this host, but it is built in a vz builder VM on macOS: not built here; direct boot below uses the zone VM's own Debian kernel and initrd"
	}
	return "the tuned image (spike/vz-wiring/image) is locked for arm64 only and built in a vz builder VM: not built here; direct boot below uses the zone VM's own Debian kernel and initrd"
}
