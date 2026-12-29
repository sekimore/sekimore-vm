package main

import (
	"bufio"
	"encoding/base64"
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// onevm (Issue #38): the measured boot of the one-VM zone design on OpenVMM, after run.ps1 has
// provisioned both disks. The gw VM keeps a NIC (consomme, its WAN) and runs one sekimore-gw
// gateway container per wire; the zone VM has no NIC, two cables (wire a: sandbox, wire b:
// trusted), and spike/vz-wiring's zone-setup.sh / zone-check.sh make the two Incus containers
// and check them. Then, from the host: the folder sync, memory, idle CPU, TRIM, pause/resume.
// Then probes, each in its own boot so one failure does not hide the others: Linux direct boot,
// save-snapshot / restore (without and with vsock), a VHDX data disk (TRIM).

// wire: one cable between the gw VM and the zone VM, a relay of its own on the host
type wire struct {
	name string // a, b
	n    int    // the 10.100.<n>.0/24 subnet
	port int    // the vsock port both VMs' forwarders connect to
	ct   string // the container on the zone side
}

var onevmWires = []wire{{"a", 1, 1024, "sandbox"}, {"b", 2, 1026, "trusted"}}

const (
	syncPort   = 1030
	wanMac     = "02:5e:c0:00:00:01"
	syncRootVM = "/srv/work"
)

const (
	defaultGwImage = "ghcr.io/amakata/sekimore-gw:0.3.2-beta.15@sha256:665378dcfb054f80df753c2a6d13602920331be7657c8796d1aad96af463059f"
	defaultAllow   = "deb.debian.org security.debian.org registry-1.docker.io auth.docker.io production.cloudflare.docker.com " +
		"production.cloudfront.docker.com docker-images-prod.6aa30f8b08e16409b46e0173d6de2f56.r2.cloudflarestorage.com " +
		"pypi.org .pythonhosted.org github.com registry.npmjs.org"
)

// wireMac: the TAP's MAC of wire n, side 1 in the gw VM, side 2 in the zone VM (as kit.py's)
func wireMac(n int, side int) string { return fmt.Sprintf("02:5e:c0:00:%02x:%02x", n, side) }

type onevm struct {
	m         *measurer
	self      string
	openvmm   string
	firmware  string
	work, res string
	vmRoot    string
	pidDir    string
	run       string
	gwMem     string
	znMem     string
	gwCpus    int
	znCpus    int
	vsockBus  string
	extra     []string
	gwImage   string
	allow     string
	trustedOK string
	hosts     string
	hostPort  int
	setupTmo  time.Duration
	idle      int
	skip      map[string]bool
	fork      bool // the sekimore/openvmm fork: vsock snapshots, raw-disk discard; its rows judge
	balloon   bool // the zone VM gets virtio-balloon (free page reporting); the fork's openvmm.exe only
	notes     *os.File
	gw, zn    *vmProc
	vms       []*vmProc // every openvmm this run started, for crash notes
	vmsMu     sync.Mutex
	relays    []*bgProc
	uefiCtl   time.Duration // the zone VM's UEFI boot, start to control channel
	kernel    string        // pulled from the zone VM for the direct-boot probe
	initrd    string
	cmdline   string
}

func cmdOnevm(args []string) error {
	fs := flag.NewFlagSet("onevm", flag.ExitOnError)
	o := &onevm{}
	fs.StringVar(&o.openvmm, "openvmm", "", "openvmm.exe")
	fs.StringVar(&o.firmware, "firmware", "", "MSVM.fd")
	fs.StringVar(&o.work, "work", "", "the work dir (run\\ holds the VMs' vsock sockets)")
	fs.StringVar(&o.vmRoot, "vm-root", "", "the VMs' folders (<vm>\\disk.raw); default <work>\\vm-onevm")
	fs.StringVar(&o.pidDir, "pid-dir", "", "write pid-<name>.txt files here (run.ps1 stops leftovers with them)")
	fs.StringVar(&o.res, "results", "", "this run's results folder")
	out := fs.String("out", "", "append rows here")
	notes := fs.String("notes", "", "append the openvmm command lines here (markdown)")
	fs.StringVar(&o.gwMem, "gw-mem", "2G", "")
	fs.StringVar(&o.znMem, "zone-mem", "6G", "")
	fs.IntVar(&o.gwCpus, "gw-cpus", 2, "")
	fs.IntVar(&o.znCpus, "zone-cpus", 4, "")
	fs.StringVar(&o.vsockBus, "vsock-bus", "pcie:vsock", "")
	var extra multiFlag
	fs.Var(&extra, "extra", "an extra openvmm argument (repeatable)")
	fs.StringVar(&o.gwImage, "gw-image", defaultGwImage, "the gateway image, ref@sha256:... (spike/vz-wiring/image/pins.json's)")
	fs.StringVar(&o.allow, "allow", defaultAllow, "the gateways' allow_domains, space separated (spike/vz-wiring/kit.py's, ONEVM=1)")
	fs.StringVar(&o.trustedOK, "trusted-only", "www.debian.org", "a domain allowed on trusted's wire only")
	fs.StringVar(&o.hosts, "hosts", "", "addresses the containers must not reach (this host's LAN address first), space separated")
	fs.IntVar(&o.hostPort, "host-port", 445, "a TCP port this host listens on (the containers must not reach it)")
	setup := fs.Int("setup-timeout", 3600, "seconds for gw-setup.sh and zone-setup.sh (with zone-check.sh) together")
	fs.IntVar(&o.idle, "idle", 60, "seconds of idle CPU sampling (0: skip)")
	skip := fs.String("skip", "", "steps to skip: setup,folders,memreturn,trim,pause,direct,snapshot,mem-private,balloon-snap,vhdx")
	fs.BoolVar(&o.fork, "fork", false, "openvmm.exe is the sekimore/openvmm fork: snapshot.vsock, trim.raw are PASS/FAIL")
	fs.BoolVar(&o.balloon, "balloon", false, "give the zone VM --virtio-balloon (the fork's openvmm.exe; upstream rejects it)")
	fs.Parse(args)
	if o.openvmm == "" || o.work == "" || o.res == "" || *out == "" {
		return errors.New("onevm: -openvmm, -work, -results and -out are required")
	}
	o.setupTmo = time.Duration(*setup) * time.Second
	o.extra = extra
	o.run = filepath.Join(o.work, "run")
	if o.vmRoot == "" {
		o.vmRoot = filepath.Join(o.work, "vm-onevm")
	}
	o.skip = map[string]bool{}
	for _, s := range splitList(*skip) {
		o.skip[s] = true
	}
	var err error
	if o.self, err = os.Executable(); err != nil {
		return err
	}
	f, err := os.OpenFile(*out, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	defer f.Close()
	if *notes != "" {
		if o.notes, err = os.OpenFile(*notes, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644); err != nil {
			return err
		}
		defer o.notes.Close()
	}
	o.m = &measurer{port: 1025, out: f, pids: map[string][]int{}, stats: filepath.Join(o.res, "relay-a.json")}
	o.m.crashes = o.crashNotes
	defer o.cleanup()
	defer o.reportCrashes()
	if o.measured() {
		o.probes()
	}
	return o.m.result()
}

// bgProc: a started helper process (a relay) whose exit can be checked without blocking
type bgProc struct {
	cmd  *exec.Cmd
	log  *os.File
	done chan struct{}
}

func startedBg(c *exec.Cmd, log *os.File) *bgProc {
	p := &bgProc{cmd: c, log: log, done: make(chan struct{})}
	go func() { c.Wait(); close(p.done) }()
	return p
}

func (p *bgProc) exited() bool {
	select {
	case <-p.done:
		return true
	default:
		return false
	}
}

func (o *onevm) stopRelays() {
	for _, r := range o.relays {
		r.cmd.Process.Kill()
		select {
		case <-r.done:
		case <-time.After(10 * time.Second):
		}
		if r.log != nil {
			r.log.Close()
		}
	}
	o.relays = nil
}

func (o *onevm) vmDir(vm string) string { return filepath.Join(o.vmRoot, vm) }

// savePid: "pid name" in <pid-dir>/pid-<n>.txt, the format of run.ps1's Save-Pid
func (o *onevm) savePid(n string, pid int, exe string) {
	if o.pidDir == "" {
		return
	}
	name := strings.TrimSuffix(filepath.Base(exe), filepath.Ext(exe))
	os.WriteFile(filepath.Join(o.pidDir, "pid-"+n+".txt"), []byte(fmt.Sprintf("%d %s", pid, name)), 0o644)
}
func (o *onevm) sock(vm string) string { return filepath.Join(o.run, vm+".sock") }

func (o *onevm) spec(vm, phase string) vmSpec {
	s := vmSpec{Name: vm, OpenVmm: o.openvmm, Firmware: o.firmware, VsockBus: o.vsockBus, Extra: o.extra,
		Disks: []string{filepath.Join(o.vmDir(vm), "disk.raw")}, Vsock: o.sock(vm),
		Com1: filepath.Join(o.res, vm+"-com1-"+phase+".log")}
	if vm == "gw" {
		s.Mem, s.Cpus, s.NetMac = o.gwMem, o.gwCpus, wanMac
	} else {
		// the balloon only in the measured boot: the probes boot without it, so a balloon that
		// cannot be saved does not hide what the snapshot probes measure
		s.Mem, s.Cpus, s.Balloon = o.znMem, o.znCpus, o.balloon && phase == "measure"
	}
	return s
}

func (o *onevm) start(s vmSpec, phase string) (*vmProc, error) {
	if o.notes != nil {
		fmt.Fprintf(o.notes, "openvmm (%s, %s):\n```\n%s\n```\n", s.Name, phase, commandLine(o.openvmm, s.args()))
	}
	v, err := startVM(s, filepath.Join(o.res, s.Name+"-openvmm-"+phase))
	if err == nil {
		o.vmsMu.Lock()
		o.vms = append(o.vms, v)
		o.vmsMu.Unlock()
		n := "openvmm-" + s.Name
		if phase != "measure" && phase != "measure-nb" {
			n = "openvmm-probe"
		}
		o.savePid(n, v.cmd.Process.Pid, o.openvmm)
	}
	return v, err
}

// started: the process is still up after a few seconds (OpenVMM took the arguments and made the
// partition without admin)
func (o *onevm) started(v *vmProc, step string) bool {
	select {
	case <-v.done:
		b, _ := os.ReadFile(v.errPath)
		o.m.row(step, "FAIL", "openvmm exited (%s): %s", v.exitText(), tail(string(b), 4))
		return false
	case <-time.After(5 * time.Second):
		o.m.row(step, "PASS", "openvmm running (pids %v) as this non-elevated user", v.pids())
		return true
	}
}

func (o *onevm) ex(vm, cmd string, tmo time.Duration) (string, int, error) {
	return Exec(o.sock(vm), 1025, cmd, tmo)
}

// waitCtl: until the guest's control channel answers
func (o *onevm) waitCtl(vm string, v *vmProc, tmo time.Duration) (time.Duration, error) {
	end := time.Now().Add(tmo)
	for {
		_, code, err := o.ex(vm, "true", 10*time.Second)
		if err == nil && code == 0 {
			return time.Since(v.started), nil
		}
		if v.exited() {
			return 0, fmt.Errorf("openvmm exited (%s)", v.exitText())
		}
		if time.Now().After(end) {
			return 0, fmt.Errorf("no control channel in %s: %v", tmo, errOr(err))
		}
		time.Sleep(2 * time.Second)
	}
}

// crashNotes: one note per openvmm of this run that exited unexpectedly so far
func (o *onevm) crashNotes() []string {
	o.vmsMu.Lock()
	defer o.vmsMu.Unlock()
	var notes []string
	for _, v := range o.vms {
		if n, ok := v.unexpectedExit(); ok {
			notes = append(notes, v.spec.Name+": "+n)
		}
	}
	return notes
}

// reportCrashes: a FAIL row per openvmm that exited unexpectedly, so a crash shows even when no
// check failed because of it
func (o *onevm) reportCrashes() {
	o.vmsMu.Lock()
	vms := append([]*vmProc(nil), o.vms...)
	o.vmsMu.Unlock()
	for _, v := range vms {
		if n, ok := v.unexpectedExit(); ok {
			step := strings.TrimSuffix(filepath.Base(v.errPath), ".err")
			o.m.row(step+".exit", "FAIL", "%s", v.spec.Name+": "+n)
		}
	}
}

func (o *onevm) cleanup() {
	for _, v := range []*vmProc{o.gw, o.zn} {
		if v != nil {
			v.stop(20 * time.Second)
		}
	}
	o.stopRelays()
}

// ---- the measured boot ------------------------------------------------------------------------

func (o *onevm) measured() bool {
	for _, w := range onevmWires {
		r := exec.Command(o.self, "relay", "-a", fmt.Sprintf("%s_%d", o.sock("gw"), w.port),
			"-b", fmt.Sprintf("%s_%d", o.sock("zone"), w.port), "-name-a", "gw", "-name-b", "zone",
			"-stats", filepath.Join(o.res, "relay-"+w.name+".json"))
		lf, _ := os.Create(filepath.Join(o.res, "relay-"+w.name+".err"))
		r.Stdout, r.Stderr = lf, lf
		if err := r.Start(); err != nil {
			o.m.row("relay."+w.name+".start", "FAIL", "%v", err)
			return false
		}
		o.relays = append(o.relays, startedBg(r, lf))
		o.savePid("relay-"+w.name, r.Process.Pid, o.self)
		o.m.pids["relay-"+w.name] = []int{r.Process.Pid}
	}
	time.Sleep(time.Second)
	for i, r := range o.relays {
		if r.exited() {
			b, _ := os.ReadFile(filepath.Join(o.res, "relay-"+onevmWires[i].name+".err"))
			o.m.row("relay.start", "FAIL", "the relay for wire %s exited: %s", onevmWires[i].name, tail(string(b), 3))
			return false
		}
	}
	o.m.row("relay.start", "PASS", "one relay per wire: wire a (sandbox) on vsock %d, wire b (trusted) on vsock %d", onevmWires[0].port, onevmWires[1].port)
	var err error
	if o.gw, err = o.start(o.spec("gw", "measure"), "measure"); err != nil {
		o.m.row("gw.start", "FAIL", "%v", err)
		return false
	}
	if o.zn, err = o.start(o.spec("zone", "measure"), "measure"); err != nil {
		o.m.row("zone.start", "FAIL", "%v", err)
		return false
	}
	// the balloon's flags are the fork's newest: if openvmm refuses them, the run goes on without
	if o.balloon {
		select {
		case <-o.zn.done:
			b, _ := os.ReadFile(o.zn.errPath)
			o.m.row("zone.start.balloon", "FAIL", "openvmm exited with --virtio-balloon (%s): %s; started again without the balloon", o.zn.exitText(), tail(string(b), 4))
			o.balloon = false
			// its own phase (logs, the .exit row); still the measured zone VM for the pid file
			if o.zn, err = o.start(o.spec("zone", "measure-nb"), "measure-nb"); err != nil {
				o.m.row("zone.start", "FAIL", "%v", err)
				return false
			}
		case <-time.After(5 * time.Second):
		}
	}
	if !o.started(o.gw, "gw.start") || !o.started(o.zn, "zone.start") {
		return false
	}
	// both at once: each one's time is from its own start to its own first answer
	type ctlRes struct {
		d   time.Duration
		err error
	}
	gwc, znc := make(chan ctlRes, 1), make(chan ctlRes, 1)
	go func() { d, err := o.waitCtl("gw", o.gw, 300*time.Second); gwc <- ctlRes{d, err} }()
	go func() { d, err := o.waitCtl("zone", o.zn, 300*time.Second); znc <- ctlRes{d, err} }()
	ctl := map[string]ctlRes{"gw": <-gwc, "zone": <-znc}
	for _, x := range []struct {
		vm string
		v  *vmProc
	}{{"gw", o.gw}, {"zone", o.zn}} {
		d, err := ctl[x.vm].d, ctl[x.vm].err
		if err != nil {
			o.m.row(x.vm+".ctl", "FAIL", "%v", err)
			return false
		}
		if x.vm == "zone" {
			o.uefiCtl = d
		}
		u, _, _ := o.ex(x.vm, "uname -rm; free -m | awk '/^Mem:/ { print $2 \" MiB\" }'", 10*time.Second)
		o.m.row(x.vm+".ctl", "PASS", "vsock control channel %.0fs after openvmm started (UEFI boot); %s", d.Seconds(), strings.Join(strings.Fields(u), " "))
	}
	o.m.pids["openvmm-gw"], o.m.pids["openvmm-zone"] = o.gw.pids(), o.zn.pids()
	o.cables()
	o.pullKernel()
	if !o.skip["setup"] {
		o.setup()
	}
	if !o.skip["folders"] {
		o.folders()
	}
	o.memory()
	o.m.idleCPU(o.idle)
	if o.balloon && !o.skip["memreturn"] {
		o.memReturn("mem.return.zone", "zone", o.zn)
	}
	if !o.skip["trim"] {
		o.trimRaw()
	}
	if !o.skip["pause"] {
		o.pause()
	}
	o.halt()
	return true
}

func (o *onevm) cables() {
	for _, vm := range []string{"gw", "zone"} {
		for _, w := range onevmWires {
			var s string
			for t0 := time.Now(); time.Since(t0) < 60*time.Second; time.Sleep(time.Second) {
				s, _, _ = o.ex(vm, "cat /run/sekivm/fwd-"+w.name+".state 2>&1", 10*time.Second)
				if strings.HasPrefix(s, "connected") {
					break
				}
			}
			st := "FAIL"
			if strings.HasPrefix(s, "connected") {
				st = "PASS"
			}
			o.m.row(fmt.Sprintf("%s.cable.%s", vm, w.name), st, "wire %s (vsock %d): %s", w.name, w.port, firstLine(s))
		}
		l, _, _ := o.ex(vm, "cd /sys/class/net && for d in *; do if [ -e $d/device ]; then echo nic:$d; else echo $d; fi; done", 10*time.Second)
		o.m.row(vm+".links", "INFO", "%s", strings.Join(strings.Fields(l), " "))
	}
	for _, w := range onevmWires {
		st, err := readRelayStats(filepath.Join(o.res, "relay-"+w.name+".json"))
		switch {
		case err != nil:
			o.m.row("relay."+w.name+".link", "FAIL", "relay stats: %v", err)
		case st.AConnected && st.BConnected:
			o.m.row("relay."+w.name+".link", "PASS", "wire %s: both VMs connected", w.name)
		default:
			o.m.row("relay."+w.name+".link", "FAIL", "wire %s: gw connected %v, zone connected %v", w.name, st.AConnected, st.BConnected)
		}
	}
}

// pullKernel: the zone VM's own kernel, initrd and command line, for the direct-boot probe
func (o *onevm) pullKernel() {
	if o.skip["direct"] {
		return
	}
	d := filepath.Join(o.work, "direct")
	os.MkdirAll(d, 0o755)
	k, i := filepath.Join(d, "vmlinuz"), filepath.Join(d, "initrd.img")
	// zcat -f: arm64's vmlinuz is gzip and OpenVMM's arm64 loader takes only the raw Image;
	// x86_64's bzImage passes through as it is
	err := pullTo(o.sock("zone"), 1025, "zcat -f /boot/vmlinuz-$(uname -r)", k, 120*time.Second)
	if err == nil {
		err = pullTo(o.sock("zone"), 1025, "cat /boot/initrd.img-$(uname -r)", i, 300*time.Second)
	}
	c, _, cerr := o.ex("zone", "cat /proc/cmdline", 10*time.Second)
	if err == nil {
		err = cerr
	}
	if err != nil {
		o.m.row("direct.pull", "FAIL", "kernel and initrd from the zone VM: %v", err)
		return
	}
	arch, _, _ := o.ex("zone", "uname -m", 10*time.Second)
	o.kernel, o.initrd, o.cmdline = k, i, directCmdline(c, strings.TrimSpace(arch))
}

// directCmdline: the running kernel's command line for a direct boot: without the boot loader's
// BOOT_IMAGE=, with the serial console (COM1: ttyS0, or ttyAMA0 on aarch64) as console
func directCmdline(c, arch string) string {
	con := "console=ttyS0"
	if arch == "aarch64" {
		con = "console=ttyAMA0"
	}
	var out []string
	for _, a := range strings.Fields(c) {
		if strings.HasPrefix(a, "BOOT_IMAGE=") || strings.HasPrefix(a, "console=") {
			continue
		}
		out = append(out, a)
	}
	return strings.Join(append(out, con), " ")
}

// ---- gw-setup.sh and zone-setup.sh (spike/vz-wiring), started over the control channel --------

func shq(s string) string { return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'" }

func envFile(kv [][2]string) string {
	var b strings.Builder
	for _, x := range kv {
		fmt.Fprintf(&b, "%s=%s\n", x[0], shq(x[1]))
	}
	return b.String()
}

func (o *onevm) gwEnv(wan string) string {
	kv := [][2]string{{"SPIKE_VM", "gw"}, {"GW_IMAGE", o.gwImage}, {"WAN_MAC", wan},
		{"WIRES", "a b"}, {"ALLOW_DOMAINS", o.allow}, {"WIRE_b_EXTRA", o.trustedOK}}
	for _, w := range onevmWires {
		kv = append(kv, [2]string{"WIRE_" + w.name + "_N", fmt.Sprint(w.n)}, [2]string{"WIRE_" + w.name + "_MAC", wireMac(w.n, 1)})
	}
	return envFile(kv)
}

func (o *onevm) zoneEnv() string {
	var spec []string
	for _, w := range onevmWires {
		spec = append(spec, fmt.Sprintf("%s,%s,%d", w.ct, wireMac(w.n, 2), w.n))
	}
	return envFile([][2]string{{"SPIKE_VM", "zone"}, {"ZONE_CONTAINERS", strings.Join(spec, " ")},
		{"GW", fmt.Sprintf("10.100.%d.1", onevmWires[0].n)}, {"ALL_WIRES", "1 2"},
		{"HOSTS", o.hosts}, {"MAC_LISTEN_PORT", fmt.Sprint(o.hostPort)},
		{"ALLOWED", "pypi.org"}, {"DENIED", "cloud.debian.org"}, {"TRUSTED_ONLY", o.trustedOK},
		{"DEV_VSOCK", "0"}, {"NESTED_IMAGE", "alpine:3.20"}, {"ZONE_IDMAP", "isolated"},
		{"CT_MEM", "1536MiB"}, {"CT_CPUS", "2"}, {"CT_PROCS", "4096"}, {"CT_DISK", "4GiB"}})
}

// writeGuest writes a file in the guest (base64 over the control channel: any bytes)
func (o *onevm) writeGuest(vm, p, content string) error {
	cmd := fmt.Sprintf("mkdir -p %s && echo %s | base64 -d > %s", shq(path.Dir(p)), base64.StdEncoding.EncodeToString([]byte(content)), shq(p))
	_, code, err := o.ex(vm, cmd, 20*time.Second)
	if err == nil && code != 0 {
		err = fmt.Errorf("exit %d", code)
	}
	return err
}

var reResult = regexp.MustCompile(`^SPIKE RESULT (\S+) (PASS|FAIL|INFO) ?(.*)$`)

// runScript starts a script with systemd-run and copies its "SPIKE RESULT" rows (from
// /var/log/spike.log) until a line matches done, or the unit ends, or the timeout
// runScript: a guest script as a transient unit; its "SPIKE RESULT" lines become rows. Returns the
// line that matched done, or why it did not come (the caller writes the row).
func (o *onevm) runScript(vm string, v *vmProc, unit, script string, done *regexp.Regexp, tmo time.Duration) (string, bool) {
	o.ex(vm, "systemctl reset-failed "+unit+" 2>/dev/null; touch /var/log/spike.log", 10*time.Second)
	n0 := 0
	if s, _, err := o.ex(vm, "wc -l < /var/log/spike.log", 10*time.Second); err == nil {
		n0, _ = strconv.Atoi(strings.TrimSpace(s))
	}
	if s, code, err := o.ex(vm, fmt.Sprintf("systemd-run --unit %s --collect /bin/bash %s", unit, script), 20*time.Second); err != nil || code != 0 {
		return fmt.Sprintf("systemd-run %s: exit %d %v %s", script, code, errOr(err), firstLine(s)), false
	}
	end := time.Now().Add(tmo)
	seen := n0
	for {
		time.Sleep(5 * time.Second)
		if v.exited() {
			return fmt.Sprintf("%s: openvmm exited (%s)", script, v.exitText()), false
		}
		s, _, err := o.ex(vm, fmt.Sprintf("tail -n +%d /var/log/spike.log; echo \"@@ $(systemctl is-active %s)\"", seen+1, unit), 20*time.Second)
		if err != nil {
			if time.Now().After(end) {
				return fmt.Sprintf("%s: control channel lost: %v", script, err), false
			}
			continue
		}
		state := ""
		sc := bufio.NewScanner(strings.NewReader(s))
		sc.Buffer(make([]byte, 1<<20), 1<<20)
		for sc.Scan() {
			l := sc.Text()
			if strings.HasPrefix(l, "@@ ") {
				state = strings.TrimSpace(l[3:])
				continue
			}
			seen++
			if mm := reResult.FindStringSubmatch(l); mm != nil {
				o.m.row(mm[1], mm[2], "%s", mm[3])
			}
			if done.MatchString(l) {
				return l, true
			}
		}
		if state != "active" && state != "activating" {
			return fmt.Sprintf("%s ended (%s) without its last line", script, state), false
		}
		if time.Now().After(end) {
			// stopped, so the probes after it do not measure a busy VM
			o.ex(vm, "systemctl stop "+unit, 60*time.Second)
			return fmt.Sprintf("%s not done in %s (stopped)", script, tmo), false
		}
	}
}

func (o *onevm) setup() {
	t0 := time.Now()
	// gw-setup.sh and zone-setup.sh set up once: run.ps1 provisions these disks again next time
	for _, vm := range []string{"gw", "zone"} {
		os.WriteFile(filepath.Join(o.vmDir(vm), "setup.ran"), []byte(time.Now().Format(time.RFC3339)+"\n"), 0o644)
	}
	wan, _, err := o.ex("gw", "for d in /sys/class/net/*; do [ -e $d/device ] && cat $d/address; done | head -n 1", 10*time.Second)
	wan = strings.TrimSpace(wan)
	if err != nil || wan == "" {
		o.m.row("gw.setup", "FAIL", "no NIC (the WAN) in the gw VM: %v", errOr(err))
		return
	}
	if err := o.writeGuest("gw", "/etc/spike/env", o.gwEnv(wan)); err != nil {
		o.m.row("gw.setup", "FAIL", "writing /etc/spike/env: %v", err)
		return
	}
	l, ok := o.runScript("gw", o.gw, "spike-gw-setup", "/opt/spike/gw-setup.sh", regexp.MustCompile(`^SPIKE gw\.(ready|failed)`), o.setupTmo)
	if !ok || !strings.Contains(l, "gw.ready") {
		o.m.row("gw.setup", "FAIL", "gw-setup.sh: %s; zone-setup.sh needs the gateways: not run", strings.TrimPrefix(l, "SPIKE "))
		return
	}
	o.m.row("gw.setup", "PASS", "gw-setup.sh: gateways for wires a and b up in %.0fs", time.Since(t0).Seconds())
	// the zone VM bootstraps over wire a (as on macOS): its TAP has 10.100.1.2 until zone-setup.sh
	// gives it to sandbox
	boot := fmt.Sprintf("ip route replace default via 10.100.%d.1 dev wire-a && rm -f /etc/resolv.conf && echo 'nameserver 10.100.%d.1' > /etc/resolv.conf", onevmWires[0].n, onevmWires[0].n)
	if _, code, err := o.ex("zone", boot, 10*time.Second); err != nil || code != 0 {
		o.m.row("zone.setup", "FAIL", "bootstrap route over wire a: exit %d %v", code, errOr(err))
		return
	}
	if err := o.writeGuest("zone", "/etc/spike/env", o.zoneEnv()); err != nil {
		o.m.row("zone.setup", "FAIL", "writing /etc/spike/env: %v", err)
		return
	}
	t1 := time.Now()
	left := o.setupTmo - time.Since(t0)
	if left < time.Minute {
		o.m.row("zone.setup", "FAIL", "not run: gw-setup.sh took the -setup-timeout (%s)", o.setupTmo)
		return
	}
	l, ok = o.runScript("zone", o.zn, "spike-zone-setup", "/opt/spike/onevm/zone-setup.sh", regexp.MustCompile(`^SPIKE zone\.done`), left)
	if ok && strings.Contains(l, "status=ok") {
		o.m.row("zone.setup", "PASS", "zone-setup.sh and zone-check.sh done in %.0fs", time.Since(t1).Seconds())
	} else {
		o.m.row("zone.setup", "FAIL", "zone-setup.sh: %s", strings.TrimPrefix(l, "SPIKE "))
	}
	// the containers' logs and Incus's view, for the results folder
	for _, c := range []string{"sandbox", "trusted"} {
		pullTo(o.sock("zone"), 1025, "incus info --show-log "+c+" 2>&1; cat /var/log/spike-start-"+c+".log 2>/dev/null; true",
			filepath.Join(o.res, "zone-incus-"+c+".txt"), 60*time.Second)
	}
	pullTo(o.sock("zone"), 1025, "cat /var/log/spike.log", filepath.Join(o.res, "zone-spike.log"), 60*time.Second)
	pullTo(o.sock("zone"), 1025, "cat /var/log/spike-mmdebstrap.log 2>/dev/null; true", filepath.Join(o.res, "zone-mmdebstrap.log"), 60*time.Second)
	pullTo(o.sock("gw"), 1025, "cat /var/log/spike.log; docker ps -a; for c in gw-a gw-b; do echo \"== docker logs $c\"; docker logs --tail 200 $c 2>&1; done", filepath.Join(o.res, "gw-spike.log"), 60*time.Second)
}
