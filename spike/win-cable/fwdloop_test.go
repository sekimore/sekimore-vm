package main

import (
	"io"
	"log"
	"net"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

// fakeTap: Read returns the frames sent on in (an idle TAP blocks), Write passes frames to out.
type fakeTap struct {
	in, out chan []byte
}

func newFakeTap() *fakeTap { return &fakeTap{in: make(chan []byte), out: make(chan []byte, 64)} }

func (f *fakeTap) Read(b []byte) (int, error) { return copy(b, <-f.in), nil }
func (f *fakeTap) Write(b []byte) (int, error) {
	f.out <- append([]byte(nil), b...)
	return len(b), nil
}

// testRelay: a Relay with its keepalives on two unix sockets, which kill stops as a crash would
// (listeners and connections closed).
type testRelay struct {
	r    *Relay
	ls   []net.Listener
	stop chan struct{}
}

func runTestRelay(t *testing.T, pa, pb string) *testRelay {
	t.Helper()
	tr := &testRelay{r: NewRelay("gw", "zone", t.Logf), stop: make(chan struct{})}
	for i, p := range []string{pa, pb} {
		l, err := listenUnix(p)
		if err != nil {
			t.Fatal(err)
		}
		tr.ls = append(tr.ls, l)
		go func(i int, l net.Listener) {
			for {
				c, err := l.Accept()
				if err != nil {
					return
				}
				tr.r.Attach(i, c)
			}
		}(i, l)
	}
	go tr.r.Keepalives(keepaliveEvery, tr.stop)
	t.Cleanup(tr.kill)
	return tr
}

func (tr *testRelay) kill() {
	select {
	case <-tr.stop:
		return
	default:
	}
	close(tr.stop)
	for _, l := range tr.ls {
		l.Close()
	}
	for _, s := range []*side{tr.r.a, tr.r.b} {
		if c := s.current(); c != nil {
			c.Close()
		}
	}
}

// halfOpenProxy: vfkit between a guest and the relay. It accepts on listen and dials target per
// connection; the target's close is not passed on: the accepted connection is closed only when a
// write from it to the target fails (tcpproxy over a vz vsock connection, which has no half-close).
func halfOpenProxy(t *testing.T, listen, target string) {
	t.Helper()
	l, err := net.Listen("unix", listen)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { l.Close() })
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			u, err := net.Dial("unix", target)
			if err != nil {
				c.Close() // no relay: vfkit closes the guest's stream at once
				continue
			}
			go io.Copy(c, u) // the target's EOF ends this copy and nothing else
			go func() {
				io.Copy(u, c)
				c.Close()
				u.Close()
			}()
		}
	}()
}

func startFwd(t *testing.T, dial func() (io.ReadWriteCloser, error)) (*fwdState, *fakeTap) {
	t.Helper()
	st, tap := &fwdState{}, newFakeTap()
	go runFwd(tap, dial, st, log.New(io.Discard, "", 0), func(string) {})
	return st, tap
}

func waitUntil(t *testing.T, what string, limit time.Duration, f func() bool) time.Duration {
	t.Helper()
	t0 := time.Now()
	for time.Since(t0) < limit {
		if f() {
			return time.Since(t0)
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("not within %v: %s", limit, what)
	return 0
}

// The macOS failure: the relay restarts while the gw VM's wire is idle. Behind vfkit the forwarder
// only sees the end of its stream when it writes; its keepalive must make it redial within about
// keepaliveEvery, well before idleTimeout.
func TestFwdRedialsAfterRelayRestartBehindHalfOpenProxy(t *testing.T) {
	d := t.TempDir()
	pa, pb, px := filepath.Join(d, "a"), filepath.Join(d, "b"), filepath.Join(d, "vfkit-a")
	tr := runTestRelay(t, pa, pb)
	halfOpenProxy(t, px, pa)
	st, tap := startFwd(t, func() (io.ReadWriteCloser, error) { return net.Dial("unix", px) })
	waitUntil(t, "gw connected", 5*time.Second, func() bool { return tr.r.Stats().AConnected })
	// quiet for longer than idleTimeout: the relay's keepalives keep the stream
	time.Sleep(idleTimeout + time.Second)
	if n := st.connects.Load(); n != 1 || st.timeouts.Load() != 0 {
		t.Fatalf("a quiet stream with keepalives was dropped: connects %d timeouts %d", n, st.timeouts.Load())
	}

	tr.kill()
	time.Sleep(200 * time.Millisecond)
	tr2 := runTestRelay(t, pa, pb)
	dt := waitUntil(t, "gw on the new relay", idleTimeout, func() bool { return tr2.r.Stats().AConnected })
	t.Logf("gw back on the new relay %v after it started", dt)
	if st.timeouts.Load() != 0 {
		t.Fatalf("back by the idle timeout, not by the keepalive (timeouts %d)", st.timeouts.Load())
	}
	// and the wire works: a frame from the zone side reaches the TAP
	z, err := net.Dial("unix", pb)
	if err != nil {
		t.Fatal(err)
	}
	defer z.Close()
	waitUntil(t, "zone connected", 5*time.Second, func() bool { return tr2.r.Stats().BConnected })
	f := make([]byte, 60)
	f[0] = 0xaa
	z.Write(appendFrame(nil, f))
	select {
	case got := <-tap.out:
		if len(got) != 60 || got[0] != 0xaa {
			t.Fatalf("TAP got %d bytes", len(got))
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no frame on the TAP after the restart")
	}
}

// A stream that neither closes nor carries anything (no keepalive back, writes swallowed): the
// forwarder drops it after idleTimeout and redials at once.
func TestFwdDropsSilentStream(t *testing.T) {
	d := t.TempDir()
	p := filepath.Join(d, "silent")
	l, err := net.Listen("unix", p)
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	var mu sync.Mutex
	var held []net.Conn
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			mu.Lock()
			held = append(held, c)
			mu.Unlock()
			go io.Copy(io.Discard, c)
		}
	}()
	defer func() {
		mu.Lock()
		for _, c := range held {
			c.Close()
		}
		mu.Unlock()
	}()
	st, _ := startFwd(t, func() (io.ReadWriteCloser, error) { return net.Dial("unix", p) })
	waitUntil(t, "first connect", 5*time.Second, func() bool { return st.connects.Load() == 1 })
	dt := waitUntil(t, "a second connect", idleTimeout+2*time.Second, func() bool { return st.connects.Load() == 2 })
	if st.timeouts.Load() != 1 {
		t.Fatalf("timeouts %d, want 1", st.timeouts.Load())
	}
	if dt < idleTimeout-time.Second {
		t.Fatalf("dropped after %v, before idleTimeout %v", dt, idleTimeout)
	}
	if ms := st.lastDownMs.Load(); ms > 500 {
		t.Fatalf("redial %dms after the timeout, want at once", ms)
	}
}

// The forwarder's keepalives never reach the other VM, and do not count as frames.
func TestFwdKeepalivesNotForwarded(t *testing.T) {
	d := t.TempDir()
	pa, pb := filepath.Join(d, "a"), filepath.Join(d, "b")
	tr := runTestRelay(t, pa, pb)
	z, err := net.Dial("unix", pb)
	if err != nil {
		t.Fatal(err)
	}
	defer z.Close()
	startFwd(t, func() (io.ReadWriteCloser, error) { return net.Dial("unix", pa) })
	waitUntil(t, "both", 5*time.Second, func() bool { s := tr.r.Stats(); return s.AConnected && s.BConnected })
	time.Sleep(3 * keepaliveEvery)
	s := tr.r.Stats()
	if s.ABFrames != 0 || s.ABDropped != 0 || s.ABad != 0 {
		t.Fatalf("keepalives counted: %+v", s)
	}
}
