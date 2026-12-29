package main

import (
	"archive/tar"
	"bytes"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
	"unsafe"
)

func TestVmSpecArgs(t *testing.T) {
	s := vmSpec{OpenVmm: "openvmm", Firmware: `C:\fw\MSVM.fd`, Disks: []string{`C:\vm\disk.raw`, `C:\vm\seed.iso`},
		Mem: "6G", Cpus: 4, Vsock: `C:\run\zone.sock`, NetMac: "02:5e:c0:00:00:01", Com1: `C:\r\com1.log`}
	got := strings.Join(s.args(), " ")
	for _, want := range []string{
		`--uefi firmware=C:\fw\MSVM.fd,default_boot_always_attempt --no-vmbus -p 4 -m 6G --pcie-root-complex rc0`,
		`--pcie-root-port rc0:rp0 --pcie-root-port rc0:rp1 --pcie-root-port rc0:vsock --pcie-root-port rc0:net`,
		`--virtio-blk file:C:\vm\disk.raw,pcie_port=rp0 --virtio-blk file:C:\vm\seed.iso,ro,pcie_port=rp1`,
		`--virtio-vsock-path C:\run\zone.sock --virtio-vsock-bus pcie:vsock`,
		`--virtio-net mac=02-5e-c0-00-00-01:pcie_port=net:consomme`,
		`--com1 file=C:\r\com1.log --guest-shutdown-action exit --guest-reset-action exit`,
	} {
		if !strings.Contains(got, want) {
			t.Errorf("args lack %q:\n%s", want, got)
		}
	}
	d := vmSpec{Kernel: "k", Initrd: "i", Cmdline: "root=/dev/vda1 console=ttyS0", Disks: []string{"d"}, Mem: "2G", MemFile: `C:\s\mem.bin`, Com1: "c"}
	a := d.args()
	if strings.Contains(strings.Join(a, " "), "--uefi") || a[0] != "-k" || a[5] != "root=/dev/vda1 console=ttyS0" {
		t.Errorf("direct boot args: %q", a)
	}
	if !strings.Contains(strings.Join(a, " "), `--memory size=2G,file=C:\s\mem.bin`) || strings.Contains(strings.Join(a, " "), "vsock") {
		t.Errorf("memfile / no vsock: %q", a)
	}
	r := vmSpec{Firmware: "f", Disks: []string{"d"}, Mem: "2G", Restore: `C:\s\snap`, Com1: "c"}
	if got := strings.Join(r.args(), " "); !strings.Contains(got, `--memory 2G --restore path=C:\s\snap,kind=same-vm`) || strings.Contains(got, "file=C") {
		t.Errorf("restore args: %s", got)
	}
}

func TestVmSpecBalloon(t *testing.T) {
	s := vmSpec{Firmware: "f", Disks: []string{"d"}, Mem: "6G", Vsock: "v", Com1: "c", Balloon: true}
	got := strings.Join(s.args(), " ")
	for _, want := range []string{
		`--pcie-root-port rc0:vsock --pcie-root-port rc0:balloon --virtio-blk`,
		`--virtio-balloon --virtio-balloon-pcie-port balloon --com1`,
	} {
		if !strings.Contains(got, want) {
			t.Errorf("args lack %q:\n%s", want, got)
		}
	}
	s.Balloon = false
	if got := strings.Join(s.args(), " "); strings.Contains(got, "balloon") {
		t.Errorf("no balloon unless asked (upstream openvmm rejects the flag): %s", got)
	}
	// only the measured boot of the zone VM gets it: the probes stay comparable with upstream runs
	o := &onevm{balloon: true, vmRoot: "r", run: "run", res: "res"}
	if !o.spec("zone", "measure").Balloon || o.spec("gw", "measure").Balloon || o.spec("zone", "snap-vsock").Balloon {
		t.Error("balloon: zone measure only")
	}
	o.balloon = false
	if o.spec("zone", "measure").Balloon {
		t.Error("balloon without -balloon")
	}
}

func TestMemVerdict(t *testing.T) {
	const mib = 1 << 20
	rel, trim, reset := []string{"Reset", "Released"}, []string{"Trimmed"}, []string{"Reset"}
	for _, c := range []struct {
		freed, ws, priv uint64
		outs            []string
		want, note      string
	}{
		{100 * mib, 0, 0, rel, "INFO", "nothing to judge"},                                         // too little freed to judge
		{1500 * mib, 1400 * mib, 0, rel, "PASS", "DiscardVirtualMemory"},                           // the zone VM (-m): Reset Released
		{1500 * mib, 750 * mib, 0, rel, "PASS", ""},                                                // exactly half
		{1500 * mib, 749 * mib, 0, rel, "FAIL", ""},                                                // released, but too little
		{1500 * mib, 0, 0, nil, "FAIL", ""},                                                        // upstream behaviour
		{1500 * mib, 1400 * mib, 0, trim, "INFO", "trimmed from the working set but not released"}, // file-backed RAM
		{1500 * mib, 1400 * mib, 749 * mib, trim, "INFO", "not released"},                          // private down, but under half
		{1500 * mib, 1400 * mib, 750 * mib, trim, "PASS", "private bytes"},                         // private down by half: released
		{1500 * mib, 1400 * mib, 0, reset, "INFO", "no page was released"},                         // MEM_RESET only
		{1500 * mib, 1400 * mib, 0, nil, "INFO", "no page was released"},                           // nothing logged
	} {
		got, note := memVerdict(c.freed, c.ws, c.priv, c.outs)
		if got != c.want || !strings.Contains(note, c.note) {
			t.Errorf("memVerdict(%d MiB, ws -%d MiB, private -%d MiB, %v) = %s %q, want %s %q",
				c.freed/mib, c.ws/mib, c.priv/mib, c.outs, got, note, c.want, c.note)
		}
	}
	if n, err := parseKB("2048\n"); err != nil || n != 2<<20 {
		t.Errorf("parseKB: %d %v", n, err)
	}
	if _, err := parseKB("awk: cannot open"); err == nil {
		t.Error("parseKB must refuse text")
	}
}

func TestReconnectVerdict(t *testing.T) {
	if st, _ := reconnectVerdict("abc", "abc", nil); st != "PASS" {
		t.Error("same token: PASS")
	}
	if st, why := reconnectVerdict("abc", "", nil); st != "FAIL" || !strings.Contains(why, "not the token") {
		t.Errorf("a fresh boot (no token): %s %s", st, why)
	}
	if st, _ := reconnectVerdict("abc", "", os.ErrDeadlineExceeded); st != "FAIL" {
		t.Error("no answer: FAIL")
	}
}

func TestReplPath(t *testing.T) {
	q, err := replPath(`C:\Users\A B\AppData\Local\sekivm-spike\snap\vsock`)
	if err != nil || q != `'C:\Users\A B\AppData\Local\sekivm-spike\snap\vsock'` {
		t.Errorf("replPath: %q %v", q, err)
	}
	if _, err := replPath(`C:\it's`); err == nil {
		t.Error("a quote in the path must be refused")
	}
}

func TestDirectCmdline(t *testing.T) {
	got := directCmdline("BOOT_IMAGE=/boot/vmlinuz-6.12.0-cloud-amd64 root=PARTUUID=abc ro console=tty0 console=ttyS0,115200 earlyprintk=ttyS0\n", "x86_64")
	if got != "root=PARTUUID=abc ro earlyprintk=ttyS0 console=ttyS0" {
		t.Errorf("directCmdline: %q", got)
	}
	if got := directCmdline("root=/dev/vda1 console=tty0", "aarch64"); got != "root=/dev/vda1 console=ttyAMA0" {
		t.Errorf("directCmdline arm64: %q", got)
	}
}

func TestEnvFileQuotes(t *testing.T) {
	got := envFile([][2]string{{"A", "x y"}, {"B", "it's"}, {"C", ""}})
	if got != "A='x y'\nB='it'\\''s'\nC=''\n" {
		t.Errorf("envFile: %q", got)
	}
}

func TestOnevmEnv(t *testing.T) {
	o := &onevm{gwImage: "img@sha256:1", allow: "a.org b.org", trustedOK: "t.org", hosts: "192.0.2.10 192.0.2.1", hostPort: 445}
	g := o.gwEnv("02:5e:c0:00:00:01")
	for _, w := range []string{"WIRES='a b'", "WIRE_a_N='1'", "WIRE_a_MAC='02:5e:c0:00:01:01'", "WIRE_b_MAC='02:5e:c0:00:02:01'", "WIRE_b_EXTRA='t.org'", "WAN_MAC='02:5e:c0:00:00:01'"} {
		if !strings.Contains(g, w+"\n") {
			t.Errorf("gw env lacks %s:\n%s", w, g)
		}
	}
	z := o.zoneEnv()
	for _, w := range []string{"ZONE_CONTAINERS='sandbox,02:5e:c0:00:01:02,1 trusted,02:5e:c0:00:02:02,2'", "GW='10.100.1.1'", "HOSTS='192.0.2.10 192.0.2.1'", "MAC_LISTEN_PORT='445'", "DEV_VSOCK='0'"} {
		if !strings.Contains(z, w+"\n") {
			t.Errorf("zone env lacks %s:\n%s", w, z)
		}
	}
}

// the seed's wires agree with what onevm expects (the gateway's and the zone's MAC per wire)
func TestSeedWiresMatchOnevm(t *testing.T) {
	ws, err := parseWires("a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02")
	if err != nil || len(ws) != 2 {
		t.Fatalf("parseWires: %v %v", ws, err)
	}
	for i, w := range onevmWires {
		if ws[i].name != w.name || ws[i].port != w.port || ws[i].mac != wireMac(w.n, 2) {
			t.Errorf("wire %d: seed %+v, onevm %+v / %s", i, ws[i], w, wireMac(w.n, 2))
		}
	}
	if ws[0].addr != "10.100.1.2/24" || ws[1].addr != "" {
		t.Errorf("addresses: %+v", ws)
	}
	for _, bad := range []string{"a:1024:02:5e", "A:1024:02:5e:c0:00:01:02", "a:0:02:5e:c0:00:01:02", "a:1024:02:5e:c0:00:01:02:10.100.1.2"} {
		if _, err := parseWires(bad); err == nil {
			t.Errorf("parseWires(%q) accepted", bad)
		}
	}
	ud, _ := userData("zone", "", "", 1500, ws)
	if !bytes.Contains(ud, []byte(`WIRES='a:1024:02:5e:c0:00:01:02:10.100.1.2/24 b:1026:02:5e:c0:00:02:02:'`)) {
		t.Errorf("user-data env: %s", ud)
	}
}

func TestTarBundle(t *testing.T) {
	d := t.TempDir()
	os.WriteFile(filepath.Join(d, "x.sh"), []byte("#!/bin/sh\r\necho hi\r\n"), 0o644)
	os.WriteFile(filepath.Join(d, "k"), []byte("key\n"), 0o644)
	b, err := tarBundle([]string{"onevm/x.sh=" + filepath.Join(d, "x.sh"), "onevm/k=" + filepath.Join(d, "k")})
	if err != nil {
		t.Fatal(err)
	}
	tr := tar.NewReader(bytes.NewReader(b))
	h, _ := tr.Next()
	c, _ := io.ReadAll(tr)
	if h.Name != "onevm/x.sh" || h.Mode != 0o755 || string(c) != "#!/bin/sh\necho hi\n" {
		t.Errorf("x.sh: %s %o %q", h.Name, h.Mode, c)
	}
	h, _ = tr.Next()
	if h.Name != "onevm/k" || h.Mode != 0o644 {
		t.Errorf("k: %s %o", h.Name, h.Mode)
	}
	for _, bad := range []string{"/abs=" + filepath.Join(d, "k"), "../x=" + filepath.Join(d, "k"), `a\b=` + filepath.Join(d, "k"), "nodest"} {
		if _, err := tarBundle([]string{bad}); err == nil {
			t.Errorf("tarBundle(%q) accepted", bad)
		}
	}
}

// run.ps1's Get-Bundle names these files: they must exist in the repository
func TestBundleSourcesExist(t *testing.T) {
	for _, p := range []string{"../vz-wiring/guest/common.sh", "../vz-wiring/guest/gw-setup.sh", "../vz-wiring/guest/sync/sync.py",
		"../wiring/wiring-test.sh", "../vz-wiring/guest/onevm/zone-setup.sh", "../vz-wiring/guest/onevm/zone-check.sh", "../vz-wiring/guest/onevm/zone-lib.sh"} {
		if _, err := os.Stat(p); err != nil {
			t.Error(err)
		}
	}
}

func TestLastHB(t *testing.T) {
	f := filepath.Join(t.TempDir(), "com1.log")
	os.WriteFile(f, []byte("boot\nSEKIVM-HB 12.50 1700000000\r\nnoise SEKIVM-HB 13.51 1700000001\n"), 0o644)
	u, g, ok := lastHB(f)
	if !ok || u != 13.51 || g != 1700000001 {
		t.Errorf("lastHB: %v %v %v", u, g, ok)
	}
	if _, _, ok := lastHB(filepath.Join(t.TempDir(), "none")); ok {
		t.Error("no file: no heartbeat")
	}
}

func TestParseSize(t *testing.T) {
	for in, want := range map[string]int64{"123": 123, "64K": 64 << 10, "40G": 40 << 30, "1T": 1 << 40} {
		if v, err := parseSize(in); err != nil || v != want {
			t.Errorf("parseSize(%q) = %d %v", in, v, err)
		}
	}
	for _, bad := range []string{"", "G", "1.5G", "-1G", "12X"} {
		if _, err := parseSize(bad); err == nil {
			t.Errorf("parseSize(%q) accepted", bad)
		}
	}
}

func TestSparseCopy(t *testing.T) {
	d := t.TempDir()
	src := filepath.Join(d, "src.raw")
	b := make([]byte, 8<<20) // 8 MiB, data in two places only
	copy(b[100:], "boot")
	copy(b[5<<20:], "data")
	os.WriteFile(src, b, 0o644)
	st, err := sparseCopy(src, filepath.Join(d, "dst.raw"), 1<<30)
	if err != nil {
		t.Fatal(err)
	}
	got, _ := os.ReadFile(filepath.Join(d, "dst.raw"))
	if st.len != 1<<30 || !bytes.Equal(got[:len(b)], b) || !bytes.Equal(got[len(b):len(b)+4096], make([]byte, 4096)) {
		t.Fatalf("copy: len %d", st.len)
	}
	if st.alloc > 1<<20 {
		t.Errorf("allocated %d bytes: not sparse", st.alloc)
	}
}

func TestCreateVirtualDiskParamsLayout(t *testing.T) {
	var p createVirtualDiskParamsV2
	for name, got := range map[string]uintptr{
		"UniqueID": unsafe.Offsetof(p.UniqueID), "MaximumSize": unsafe.Offsetof(p.MaximumSize),
		"BlockSize": unsafe.Offsetof(p.BlockSize), "ParentPath": unsafe.Offsetof(p.ParentPath),
		"OpenFlags": unsafe.Offsetof(p.OpenFlags), "ParentType": unsafe.Offsetof(p.ParentType),
		"SourceType": unsafe.Offsetof(p.SourceType), "ResiliencyGUID": unsafe.Offsetof(p.ResiliencyGUID),
	} {
		want := map[string]uintptr{"UniqueID": 8, "MaximumSize": 24, "BlockSize": 32, "ParentPath": 48, "OpenFlags": 64,
			"ParentType": 68, "SourceType": 88, "ResiliencyGUID": 108}[name]
		if got != want {
			t.Errorf("%s at %d, want %d (virtdisk.h, 64-bit)", name, got, want)
		}
	}
}

// a stand-in for openvmm.exe: its REPL on stdin, answers on stderr like OpenVMM's
const fakeOpenvmm = `#!/bin/sh
echo "args: $*" >&2
while read -r line; do
  case $line in
    pause) echo "paused" >&2 ;;
    "save-snapshot '/no/such'"*) echo "error: save-snapshot failed: virtio-vsock: save not supported" >&2 ;;
    save-snapshot*) echo "INFO snapshot saved; VM is paused." >&2 ;;
    quit) exit 0 ;;
  esac
done
`

func TestVmProcRepl(t *testing.T) {
	d := t.TempDir()
	exe := filepath.Join(d, "openvmm")
	os.WriteFile(exe, []byte(fakeOpenvmm), 0o755)
	s := vmSpec{Name: "zone", OpenVmm: exe, Firmware: "fw", Disks: []string{"disk"}, Mem: "2G", Com1: "c"}
	v, err := startVM(s, filepath.Join(d, "zone"))
	if err != nil {
		t.Fatal(err)
	}
	if len(v.pids()) == 0 {
		t.Error("no pid")
	}
	q, _ := replPath("/no/such")
	v.repl("save-snapshot " + q)
	if hit, tl := v.waitErr(5*time.Second, "snapshot saved", "save-snapshot failed"); hit != "save-snapshot failed" || !strings.Contains(tl, "virtio-vsock") {
		t.Errorf("failed save: %q %q", hit, tl)
	}
	q, _ = replPath(filepath.Join(d, "snap"))
	v.repl("save-snapshot " + q)
	if hit, _ := v.waitErr(5*time.Second, "snapshot saved"); hit != "snapshot saved" {
		t.Errorf("save: %q", hit)
	}
	v.stop(5 * time.Second)
	if !v.exited() || v.exitText() != "exit 0" {
		t.Errorf("quit: exited %v %s", v.exited(), v.exitText())
	}
	if err := v.repl("pause"); err == nil {
		t.Error("repl after exit must fail")
	}
}

func TestReResult(t *testing.T) {
	m := reResult.FindStringSubmatch("SPIKE RESULT zone.sandbox.start PASS unprivileged (isolated uid map)")
	if m == nil || m[1] != "zone.sandbox.start" || m[2] != "PASS" || m[3] != "unprivileged (isolated uid map)" {
		t.Errorf("reResult: %q", m)
	}
	if reResult.MatchString("SPIKE zone.done uptime=1 status=ok") {
		t.Error("a non-result line matched")
	}
}

func TestBalloonCounters(t *testing.T) {
	// inspect's pretty dump ({:#}); another device's errors counter must not be taken
	dump := "{\n    chipset: {\n        errors: 99,\n    },\n" + strings.Repeat("    pad: 0,\n", 100) +
		"    balloon: {\n        deflated_bytes: 0,\n        discarded_bytes: 1073741824,\n        errors: 0,\n" +
		"        inflated_bytes: 0,\n        reported_bytes: 2147483648,\n        unsupported_bytes: 1073741824,\n    },\n}\n"
	c := parseBalloonCounters(dump)
	if c["reported_bytes"] != 2<<30 || c["discarded_bytes"] != 1<<30 || c["errors"] != 0 || c["unsupported_bytes"] != 1<<30 {
		t.Errorf("parseBalloonCounters: %v", c)
	}
	if parseBalloonCounters("{ chipset: { errors: 3 } }") != nil {
		t.Error("no balloon in the dump: nil")
	}
	got := counterDelta(map[string]uint64{"reported_bytes": 1 << 30}, c)
	if !strings.Contains(got, "reported 2048 MiB (+1024)") || !strings.Contains(got, "errors 0 (+0)") {
		t.Errorf("counterDelta: %s", got)
	}
	if counterDelta(nil, nil) != "no counters in openvmm's inspect output" {
		t.Error("counterDelta without a dump")
	}
}

func TestDiscardOutcomes(t *testing.T) {
	log := "2026-12-22T10:00:00Z  INFO membacking: first guest memory discard of this kind outcome=Trimmed\n" +
		"2026-12-22T10:00:01Z  INFO membacking: first guest memory discard of this kind outcome=Released\n" +
		"2026-12-22T10:00:02Z  INFO membacking: outcome=Trimmed first guest memory discard of this kind\n"
	if got := joinOutcomes(discardOutcomeList(log)); got != "Trimmed Released" {
		t.Errorf("discardOutcomeList: %q", got)
	}
	if joinOutcomes(discardOutcomeList("INFO other outcome=Released\n")) != "none logged" {
		t.Error("an outcome on another line must not count")
	}
}

func TestVmSpecPrivateMem(t *testing.T) {
	s := vmSpec{Firmware: "f", Disks: []string{"d"}, Mem: "6G", Com1: "c", MemPriv: true}
	if got := strings.Join(s.args(), " "); !strings.Contains(got, "--memory size=6G,shared=off") || strings.Contains(got, " -m ") {
		t.Errorf("private memory args: %s", got)
	}
}

// a crash of openvmm in any phase shows in every later FAIL row and in its own row; a quit the kit
// asked for does not
func TestCrashNotes(t *testing.T) {
	d := t.TempDir()
	crash := filepath.Join(d, "crash")
	os.WriteFile(crash, []byte("#!/bin/sh\necho 'early line' >&2\necho \"thread 'basic_device_thread' panicked at connections.rs:1093:17:\" >&2\nexit 3\n"), 0o755)
	quit := filepath.Join(d, "quit")
	os.WriteFile(quit, []byte(fakeOpenvmm), 0o755)
	out := filepath.Join(d, "rows")
	f, _ := os.Create(out)
	o := &onevm{res: d}
	o.m = &measurer{out: f, crashes: o.crashNotes}
	o.m.row("before", "FAIL", "no crash yet")
	q, err := o.start(vmSpec{Name: "gw", OpenVmm: quit, Com1: "c"}, "probe")
	if err != nil {
		t.Fatal(err)
	}
	q.stop(5 * time.Second)
	c, err := o.start(vmSpec{Name: "zone", OpenVmm: crash, Com1: "c"}, "measure")
	if err != nil {
		t.Fatal(err)
	}
	<-c.done
	o.m.row("trim.raw", "FAIL", "host file did not shrink")
	o.m.row("ok", "PASS", "fine")
	o.reportCrashes()
	f.Close()
	b, _ := os.ReadFile(out)
	rows := strings.Split(strings.TrimSpace(string(b)), "\n")
	if len(rows) != 4 {
		t.Fatalf("rows: %q", rows)
	}
	if strings.Contains(rows[0], "[") || strings.Contains(rows[2], "[") {
		t.Errorf("note without a crash or on a PASS row: %q", rows)
	}
	for _, r := range []string{rows[1], rows[3]} {
		if !strings.Contains(r, "zone: openvmm exited unexpectedly (exit status 3)") || !strings.Contains(r, "zone-openvmm-measure.err") || !strings.Contains(r, "connections.rs:1093") {
			t.Errorf("crash not in row: %q", r)
		}
		if strings.Contains(r, "gw:") {
			t.Errorf("requested quit reported as a crash: %q", r)
		}
	}
	if !strings.HasPrefix(rows[3], "zone-openvmm-measure.exit FAIL ") || strings.Count(rows[3], "exited unexpectedly") != 1 {
		t.Errorf("crash row: %q", rows[3])
	}
}

func TestTunedImageNote(t *testing.T) {
	if a, x := tunedImageNote("arm64"), tunedImageNote("amd64"); !strings.Contains(a, "would fit this host") || strings.Contains(x, "would fit") {
		t.Errorf("tunedImageNote: arm64 %q, amd64 %q", a, x)
	}
}

// waitExit: a crash while waiting for the guest's poweroff is a crash; the kill after the timeout
// is not
func TestWaitExitCrash(t *testing.T) {
	d := t.TempDir()
	crash := filepath.Join(d, "crash")
	os.WriteFile(crash, []byte("#!/bin/sh\nsleep 0.3\necho 'panicked' >&2\nexit 3\n"), 0o755)
	hang := filepath.Join(d, "hang")
	os.WriteFile(hang, []byte("#!/bin/sh\nexec sleep 30\n"), 0o755)
	c, err := startVM(vmSpec{Name: "zone", OpenVmm: crash, Com1: "c"}, filepath.Join(d, "c"))
	if err != nil {
		t.Fatal(err)
	}
	if !c.waitExit(5 * time.Second) {
		t.Error("waitExit: the crash is an exit")
	}
	if n, ok := c.unexpectedExit(); !ok || !strings.Contains(n, "exit status 3") {
		t.Errorf("crash during waitExit hidden: %q %v", n, ok)
	}
	h, err := startVM(vmSpec{Name: "zone", OpenVmm: hang, Com1: "c"}, filepath.Join(d, "h"))
	if err != nil {
		t.Fatal(err)
	}
	if h.waitExit(300 * time.Millisecond) {
		t.Error("waitExit: a kill after the timeout")
	}
	if n, ok := h.unexpectedExit(); ok {
		t.Errorf("the kill after the timeout reported as a crash: %q", n)
	}
}
