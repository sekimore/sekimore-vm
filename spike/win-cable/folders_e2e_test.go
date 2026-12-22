package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"io/fs"
	"math/rand"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// TestFoldersAgainstAgent runs "folders" against the real guest agent (spike/vz-wiring/guest/sync/
// sync.py) over a unix socket. It needs python3 and SEKIVM_SYNC_PY (test/folders-in-docker.sh sets
// both); without SEKIVM_SYNC_PY it is skipped.
func TestFoldersAgainstAgent(t *testing.T) {
	syncPy := os.Getenv("SEKIVM_SYNC_PY")
	if syncPy == "" {
		t.Skip("SEKIVM_SYNC_PY not set (test/folders-in-docker.sh runs this)")
	}
	py, err := exec.LookPath("python3")
	if err != nil {
		t.Fatal("python3 is needed:", err)
	}
	d, err := os.MkdirTemp("", "f") // short: a unix socket path has ~108 bytes
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(d)
	sock, vmBase, trash := d+"/a.sock", d+"/vm", d+"/trash"
	root, host, state := vmBase+"/work", d+"/host", d+"/state"
	stats := state + "/stats.json"
	vm := func(p string) string { return filepath.Join(root, p) }
	hp := func(p string) string { return filepath.Join(host, p) }
	write := func(p, s string, mode os.FileMode) {
		t.Helper()
		os.MkdirAll(filepath.Dir(p), 0o755)
		if err := os.WriteFile(p, []byte(s), mode); err != nil {
			t.Fatal(err)
		}
		os.Chmod(p, mode)
	}
	read := func(p string) string { b, _ := os.ReadFile(p); return string(b) }
	exists := func(p string) bool { _, err := os.Lstat(p); return err == nil }
	waitFor := func(what string, limit time.Duration, cond func() bool) time.Duration {
		t.Helper()
		t0 := time.Now()
		for !cond() {
			if time.Since(t0) > limit {
				t.Fatalf("timed out after %v: %s", limit, what)
			}
			time.Sleep(5 * time.Millisecond)
		}
		return time.Since(t0)
	}

	var agent *exec.Cmd
	startAgent := func() {
		t.Helper()
		agent = exec.Command(py, syncPy, "agent", "--unix", sock, "--base", vmBase, "--trash", trash)
		agent.Stderr = os.Stderr
		if err := agent.Start(); err != nil {
			t.Fatal(err)
		}
		waitFor("the agent listens", 10*time.Second, func() bool {
			c, err := net.Dial("unix", sock)
			if err == nil {
				c.Close() // (the next link replaces this one in the agent)
			}
			return err == nil
		})
	}
	stopAgent := func() { agent.Process.Kill(); agent.Wait() }
	defer func() { stopAgent() }()

	type runner struct {
		stop chan struct{}
		done chan error
	}
	cfg := func(once bool, root string) foldersCfg {
		return foldersCfg{
			dial: func() (*syncConn, error) {
				c, err := net.Dial("unix", sock)
				if err != nil {
					return nil, err
				}
				return &syncConn{c: c, r: bufio.NewReader(c), w: c, dl: c.(*net.UnixConn), tmo: 10 * time.Second}, nil
			},
			root: root, host: host, state: state, statsFile: stats, names: defaultExclude,
			wait: time.Second, quiet: time.Second, once: once,
			logf: func(f string, a ...any) { t.Logf("folders: "+f, a...) },
		}
	}
	var cur *runner
	start := func() {
		t.Helper()
		f, err := newFolders(cfg(false, root))
		if err != nil {
			t.Fatal(err)
		}
		cur = &runner{make(chan struct{}), make(chan error, 1)}
		go func(r *runner) { r.done <- f.run(r.stop) }(cur)
	}
	stop := func() {
		t.Helper()
		if cur == nil {
			return
		}
		close(cur.stop)
		select {
		case err := <-cur.done:
			if err != nil {
				t.Fatal("folders:", err)
			}
		case <-time.After(30 * time.Second):
			t.Fatal("folders did not stop")
		}
		cur = nil
	}
	defer func() { stop() }()
	readStats := func() folderStats {
		var s folderStats
		b, _ := os.ReadFile(stats)
		json.Unmarshal(b, &s)
		return s
	}
	rounds := func(n int64) { // n more rounds
		t.Helper()
		r0 := readStats().Rounds
		waitFor("rounds", 30*time.Second, func() bool { return readStats().Rounds >= r0+n })
	}
	findIn := func(dir, name, content string) bool {
		found := false
		filepath.WalkDir(dir, func(p string, e fs.DirEntry, err error) error {
			if err == nil && !e.IsDir() && e.Name() == name && read(p) == content {
				found = true
			}
			return nil
		})
		return found
	}

	// the VM's folder and the host's, before the first sync
	write(vm("vm1.txt"), "vm1 v1", 0o644)
	write(vm("sub/vm2.txt"), "vm2", 0o644)
	write(vm("run.sh"), "#!/bin/sh\necho hi\n", 0o755)
	write(vm(".git/HEAD"), "ref: refs/heads/main\n", 0o644)
	write(vm("aux.txt"), "reserved on Windows", 0o644)
	write(vm("a:b"), "colon", 0o644)
	write(vm("A.txt"), "upper", 0o644)
	write(vm("a.txt"), "lower", 0o644)
	os.Symlink("/etc/passwd", vm("link"))
	write(hp("host1.txt"), "host1 v1", 0o644)
	write(hp("hsub/host2.txt"), "host2", 0o644)
	os.Symlink(vmBase, hp("hlink")) // a link (on Windows also a junction): never followed, never synced
	startAgent()

	t.Run("once with a root outside the agent's base fails", func(t *testing.T) {
		f, err := newFolders(cfg(true, d+"/elsewhere"))
		if err != nil {
			t.Fatal(err)
		}
		if err := f.run(nil); err == nil {
			t.Fatal("no error")
		}
	})

	// the command as Windows runs it: -sock/-port through OpenVMM's hybrid vsock handshake, here a
	// shim that answers "CONNECT <port>" and pipes to the agent's socket
	shim := d + "/h.sock"
	ln, err := net.Listen("unix", shim)
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			go func(c net.Conn) {
				defer c.Close()
				br := bufio.NewReader(c)
				line, err := br.ReadString('\n')
				if err != nil || !strings.HasPrefix(line, "CONNECT ") {
					return
				}
				a, err := net.Dial("unix", sock)
				if err != nil {
					return
				}
				defer a.Close()
				fmt.Fprintf(c, "OK %s\n", strings.TrimSpace(line[8:]))
				go func() { io.Copy(a, br); a.(*net.UnixConn).CloseWrite() }()
				io.Copy(c, a)
			}(c)
		}
	}()
	t.Run("cmd folders -once -sock -port: the initial sync both ways", func(t *testing.T) {
		if err := cmdFolders([]string{"-once", "-sock", shim, "-port", "5000", "-root", root, "-host", host, "-state", state}); err != nil {
			t.Fatal(err)
		}
		if read(hp("vm1.txt")) != "vm1 v1" || read(hp("sub/vm2.txt")) != "vm2" || read(hp("run.sh")) == "" ||
			read(vm("host1.txt")) != "host1 v1" || read(vm("hsub/host2.txt")) != "host2" {
			t.Fatal("not synced in one round")
		}
		if s := readStats(); s.DownFiles != 3 || s.UpFiles != 2 || s.Rounds != 1 || len(s.Refused) != 6 || s.Errors != 0 {
			t.Fatalf("stats (default <state>/stats.json): %+v", s)
		}
	})

	start()
	waitFor("initial sync both ways", 30*time.Second, func() bool {
		return read(hp("vm1.txt")) == "vm1 v1" && read(hp("sub/vm2.txt")) == "vm2" && read(hp("run.sh")) != "" &&
			read(vm("host1.txt")) == "host1 v1" && read(vm("hsub/host2.txt")) == "host2"
	})
	rounds(1)
	s := readStats()
	refused := map[string]string{}
	for _, r := range s.Refused {
		refused[r.Path] = r.Why
	}
	for p, why := range map[string]string{"aux.txt": "windows-name", "a:b": "windows-name", "A.txt": "collision-case",
		"a.txt": "collision-case", "link": "vm-symlink", "hlink": "host-link"} {
		if refused[p] != why {
			t.Errorf("refused[%q] = %q, want %q (%v)", p, refused[p], why, s.Refused)
		}
		if p == "hlink" {
			if exists(vm(p)) {
				t.Error("a host link synced to the VM")
			}
			continue
		}
		if exists(hp(p)) {
			t.Errorf("%q created on the host", p)
		}
		if p != "link" && !exists(vm(p)) {
			t.Errorf("%q touched in the VM", p)
		}
	}
	if exists(hp(".git")) {
		t.Error(".git synced")
	}
	if !s.Connected {
		t.Errorf("stats: %+v", s)
	}

	// latency: from writing a file on one side to it being complete on the other
	write(hp("lat-h.txt"), "from the host", 0o644)
	lh := waitFor("host -> VM", 20*time.Second, func() bool { return read(vm("lat-h.txt")) == "from the host" })
	write(vm("lat-v.txt"), "from the VM", 0o644)
	lv := waitFor("VM -> host", 20*time.Second, func() bool { return read(hp("lat-v.txt")) == "from the VM" })
	t.Logf("INFO latency host->VM %v, VM->host %v (wait %v, quiet %v)", lh.Round(time.Millisecond), lv.Round(time.Millisecond), time.Second, time.Second)

	// edits
	write(vm("vm1.txt"), "vm1 v2", 0o644)
	waitFor("VM edit on the host", 20*time.Second, func() bool { return read(hp("vm1.txt")) == "vm1 v2" })
	if !findIn(state+"/history", "vm1.txt", "vm1 v1") {
		t.Error("the replaced host file is not in history")
	}
	write(hp("host1.txt"), "host1 v2", 0o644)
	waitFor("host edit in the VM", 20*time.Second, func() bool { return read(vm("host1.txt")) == "host1 v2" })
	if !findIn(trash, "host1.txt", "host1 v1") {
		t.Error("the replaced VM file is not in the agent's trash")
	}

	// the exec bit survives a content-identical rewrite on the host (NTFS has none)
	write(hp("run.sh"), "#!/bin/sh\necho hi\n", 0o644)
	os.Chtimes(hp("run.sh"), time.Now(), time.Now().Add(time.Minute))
	rounds(3)
	if st, err := os.Stat(vm("run.sh")); err != nil || st.Mode()&0o100 == 0 {
		t.Errorf("run.sh lost its exec bit in the VM: %v %v", st.Mode(), err)
	}

	// deletes
	os.Remove(hp("hsub/host2.txt"))
	waitFor("host delete in the VM", 20*time.Second, func() bool { return !exists(vm("hsub/host2.txt")) })
	if !findIn(trash, "host2.txt", "host2") {
		t.Error("the VM file deleted is not in the agent's trash")
	}
	os.Remove(vm("sub/vm2.txt"))
	waitFor("VM delete on the host", 20*time.Second, func() bool { return !exists(hp("sub/vm2.txt")) })
	if !findIn(state+"/history", "vm2.txt", "vm2") {
		t.Error("the host file deleted is not in history")
	}
	os.Remove(vm("sub"))
	waitFor("VM rmdir on the host", 20*time.Second, func() bool { return !exists(hp("sub")) })

	// a conflict: both sides edit while folders is stopped
	stop()
	write(vm("vm1.txt"), "vm1 from the VM", 0o644)
	write(hp("vm1.txt"), "vm1 from the host", 0o644)
	start()
	waitFor("the VM's version wins", 20*time.Second, func() bool { return read(hp("vm1.txt")) == "vm1 from the VM" })
	var cp string
	waitFor("the host's version, renamed, reaches the VM", 20*time.Second, func() bool {
		m, _ := filepath.Glob(hp("vm1.sync-conflict-*-host.txt"))
		if len(m) == 1 && read(m[0]) == "vm1 from the host" {
			cp = filepath.Base(m[0])
			return read(vm(cp)) == "vm1 from the host"
		}
		return false
	})
	if readStats().Conflicts != 1 || read(vm("vm1.txt")) != "vm1 from the VM" {
		t.Errorf("conflict: stats %+v", readStats())
	}

	// 50 MiB each way, intact
	big := make([]byte, 50<<20)
	rand.New(rand.NewSource(1)).Read(big)
	want := sha256.Sum256(big)
	sumOf := func(p string) [32]byte { b, _ := os.ReadFile(p); return sha256.Sum256(b) }
	os.WriteFile(vm("big.tmpw"), big, 0o644)
	os.Rename(vm("big.tmpw"), vm("big.bin"))
	t0 := time.Now()
	waitFor("50 MiB VM -> host", 120*time.Second, func() bool { st, err := os.Stat(hp("big.bin")); return err == nil && st.Size() == int64(len(big)) })
	if sumOf(hp("big.bin")) != want {
		t.Error("50 MiB VM -> host: sha256 differs")
	}
	t.Logf("INFO 50 MiB VM->host in %v", time.Since(t0).Round(time.Millisecond))
	big[0] ^= 1
	want = sha256.Sum256(big)
	os.WriteFile(hp("big2.tmpw"), big, 0o644)
	os.Rename(hp("big2.tmpw"), hp("big2.bin"))
	t0 = time.Now()
	waitFor("50 MiB host -> VM", 120*time.Second, func() bool { st, err := os.Stat(vm("big2.bin")); return err == nil && st.Size() == int64(len(big)) })
	if sumOf(vm("big2.bin")) != want {
		t.Error("50 MiB host -> VM: sha256 differs")
	}
	t.Logf("INFO 50 MiB host->VM in %v", time.Since(t0).Round(time.Millisecond))

	// the agent dies and comes back: folders reconnects and carries on
	stopAgent()
	waitFor("stats say disconnected", 20*time.Second, func() bool { return !readStats().Connected })
	write(hp("while-down.txt"), "queued", 0o644)
	startAgent()
	waitFor("stats say connected", 30*time.Second, func() bool { return readStats().Connected })
	waitFor("a host file written while the agent was down", 20*time.Second, func() bool { return read(vm("while-down.txt")) == "queued" })
	write(vm("after.txt"), "after the restart", 0o644)
	waitFor("VM -> host after the restart", 20*time.Second, func() bool { return read(hp("after.txt")) == "after the restart" })

	// nothing left behind: no temp files on either side, the refused paths still absent on the host
	for _, dir := range []string{host, root} {
		filepath.WalkDir(dir, func(p string, e fs.DirEntry, err error) error {
			if err == nil && strings.HasPrefix(e.Name(), syncTmpPrefix) {
				t.Errorf("temp file left: %s", p)
			}
			return nil
		})
	}
	for _, p := range []string{"aux.txt", "a:b", "A.txt", "a.txt", "link"} {
		if exists(hp(p)) {
			t.Errorf("%q on the host", p)
		}
	}
	if s := readStats(); s.Errors != 0 {
		t.Errorf("errors: %+v", s)
	}
}
