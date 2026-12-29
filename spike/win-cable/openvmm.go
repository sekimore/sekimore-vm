package main

import (
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

// One OpenVMM process for the onevm mode: its command line from a spec, its stdin held open as
// the REPL (pause, resume, save-snapshot, quit), its stdout and stderr in files.

type vmSpec struct {
	Name     string
	OpenVmm  string
	Firmware string   // UEFI firmware (mu_msvm); unused when Kernel is set
	Kernel   string   // Linux direct boot: bzImage
	Initrd   string   //
	Cmdline  string   //
	Disks    []string // virtio-blk files, the first one boots
	Mem      string   // e.g. 4G
	MemFile  string   // file-backed guest RAM (needed by save-snapshot)
	MemPriv  bool     // private guest RAM (--memory size=..,shared=off): DiscardVirtualMemory can release it
	Restore  string   // a snapshot directory to restore from
	Cpus     int
	Vsock    string // --virtio-vsock-path; empty: no vsock device
	VsockBus string
	NetMac   string // a consomme (user-mode NAT) NIC with this MAC; empty: no NIC
	Balloon  bool   // virtio-balloon with free page reporting (the sekimore/openvmm fork only)
	Com1     string // the serial console's file
	Extra    []string
}

func (s vmSpec) args() []string {
	var a []string
	if s.Kernel != "" {
		a = append(a, "-k", s.Kernel, "-r", s.Initrd, "-c", s.Cmdline)
	} else {
		a = append(a, "--uefi", "firmware="+s.Firmware+",default_boot_always_attempt")
	}
	a = append(a, "--no-vmbus", "-p", fmt.Sprint(max(s.Cpus, 1)))
	switch {
	case s.Restore != "":
		a = append(a, "--memory", s.Mem, "--restore", "path="+s.Restore+",kind=same-vm")
	case s.MemFile != "":
		a = append(a, "--memory", "size="+s.Mem+",file="+s.MemFile)
	case s.MemPriv:
		a = append(a, "--memory", "size="+s.Mem+",shared=off")
	default:
		a = append(a, "-m", s.Mem)
	}
	a = append(a, "--pcie-root-complex", "rc0")
	for i := range s.Disks {
		a = append(a, "--pcie-root-port", fmt.Sprintf("rc0:rp%d", i))
	}
	if s.Vsock != "" {
		a = append(a, "--pcie-root-port", "rc0:vsock")
	}
	if s.NetMac != "" {
		a = append(a, "--pcie-root-port", "rc0:net")
	}
	if s.Balloon {
		a = append(a, "--pcie-root-port", "rc0:balloon")
	}
	for i, d := range s.Disks {
		opt := ""
		if strings.HasSuffix(strings.ToLower(d), ".iso") {
			opt = ",ro"
		}
		a = append(a, "--virtio-blk", fmt.Sprintf("file:%s%s,pcie_port=rp%d", d, opt, i))
	}
	if s.Vsock != "" {
		bus := s.VsockBus
		if bus == "" {
			bus = "pcie:vsock"
		}
		a = append(a, "--virtio-vsock-path", s.Vsock, "--virtio-vsock-bus", bus)
	}
	if s.NetMac != "" {
		a = append(a, "--virtio-net", "mac="+strings.ReplaceAll(s.NetMac, ":", "-")+":pcie_port=net:consomme")
	}
	if s.Balloon {
		a = append(a, "--virtio-balloon", "--virtio-balloon-pcie-port", "balloon")
	}
	a = append(a, "--com1", "file="+s.Com1, "--guest-shutdown-action", "exit", "--guest-reset-action", "exit")
	return append(a, s.Extra...)
}

type vmProc struct {
	spec    vmSpec
	cmd     *exec.Cmd
	stdin   io.WriteCloser
	errPath string
	outPath string
	started time.Time
	done    chan struct{}
	mu      sync.Mutex
	exit    error
	ending  bool // the kit asked openvmm to exit (stop, or the kill after waitExit's timeout)
}

// startVM starts openvmm; logBase gets .out and .err
func startVM(s vmSpec, logBase string) (*vmProc, error) {
	o, err := os.Create(logBase + ".out")
	if err != nil {
		return nil, err
	}
	e, err := os.Create(logBase + ".err")
	if err != nil {
		o.Close()
		return nil, err
	}
	cmd := exec.Command(s.OpenVmm, s.args()...)
	cmd.Stdout, cmd.Stderr = o, e
	in, err := cmd.StdinPipe()
	if err != nil {
		o.Close()
		e.Close()
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		o.Close()
		e.Close()
		return nil, err
	}
	v := &vmProc{spec: s, cmd: cmd, stdin: in, errPath: logBase + ".err", outPath: logBase + ".out", started: time.Now(), done: make(chan struct{})}
	go func() {
		err := cmd.Wait()
		o.Close()
		e.Close()
		v.mu.Lock()
		v.exit = err
		v.mu.Unlock()
		close(v.done)
	}()
	return v, nil
}

func (v *vmProc) exited() bool {
	select {
	case <-v.done:
		return true
	default:
		return false
	}
}

func (v *vmProc) exitText() string {
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.exit == nil {
		return "exit 0"
	}
	return v.exit.Error()
}

// pids: openvmm and its children (the VM runs in a worker process)
func (v *vmProc) pids() []int {
	if v.exited() {
		return nil
	}
	p := v.cmd.Process.Pid
	return append([]int{p}, childPids(p)...)
}

// repl sends one line to OpenVMM's interactive console
func (v *vmProc) repl(line string) error {
	if v.exited() {
		return errors.New("openvmm has exited")
	}
	_, err := io.WriteString(v.stdin, line+"\n")
	return err
}

// replPath quotes a path for the REPL, which splits its lines like a POSIX shell: a backslash
// outside single quotes is an escape, so a Windows path must be single-quoted
func replPath(p string) (string, error) {
	if strings.ContainsAny(p, "'\n") {
		return "", fmt.Errorf("path %q cannot be quoted for the REPL", p)
	}
	return "'" + p + "'", nil
}

// waitErr waits until openvmm's stderr matches one of the strings, or it exits, or the timeout;
// returns the matching string ("" on timeout or exit) and the tail of stderr
func (v *vmProc) waitErr(tmo time.Duration, want ...string) (string, string) {
	end := time.Now().Add(tmo)
	for {
		b, _ := os.ReadFile(v.errPath)
		for _, w := range want {
			if strings.Contains(string(b), w) {
				return w, tail(string(b), 3)
			}
		}
		if v.exited() || time.Now().After(end) {
			return "", tail(string(b), 3)
		}
		time.Sleep(250 * time.Millisecond)
	}
}

// unexpectedExit: openvmm exited with an error that the kit did not ask for (a crash); returns
// the exit and the last lines of its stderr
func (v *vmProc) unexpectedExit() (string, bool) {
	if !v.exited() {
		return "", false
	}
	v.mu.Lock()
	failed := v.exit != nil && !v.ending
	v.mu.Unlock()
	if !failed {
		return "", false
	}
	b, _ := os.ReadFile(v.errPath)
	return fmt.Sprintf("openvmm exited unexpectedly (%s); %s: %s", v.exitText(), filepath.Base(v.errPath), tail(string(b), 6)), true
}

func (v *vmProc) markEnding() {
	v.mu.Lock()
	v.ending = true
	v.mu.Unlock()
}

// stop: quit through the REPL, then kill after grace
func (v *vmProc) stop(grace time.Duration) {
	if v.exited() {
		return
	}
	v.markEnding()
	v.repl("quit")
	select {
	case <-v.done:
	case <-time.After(grace):
		v.cmd.Process.Kill()
		<-v.done
	}
}

// waitExit waits for openvmm to exit by itself (a guest poweroff), else kills it. Ending is set
// only right before the kill: an exit during the wait with a non-zero code is a crash
func (v *vmProc) waitExit(tmo time.Duration) bool {
	select {
	case <-v.done:
		return true
	case <-time.After(tmo):
		v.markEnding()
		v.cmd.Process.Kill()
		<-v.done
		return false
	}
}

func tail(s string, n int) string {
	l := strings.Split(strings.TrimRight(s, "\n"), "\n")
	if len(l) > n {
		l = l[len(l)-n:]
	}
	return strings.Join(l, " | ")
}

// commandLine: how the summary shows a command (quoted as Windows would need it)
func commandLine(exe string, a []string) string {
	q := []string{filepath.Base(exe)}
	for _, x := range a {
		if x == "" || strings.ContainsAny(x, " \t\"") {
			x = `"` + strings.ReplaceAll(x, `"`, `\"`) + `"`
		}
		q = append(q, x)
	}
	return strings.Join(q, " ")
}
