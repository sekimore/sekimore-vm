package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"io"
	"math/rand/v2"
	"net"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

func startRelay(t *testing.T) (*Relay, string, string) {
	t.Helper()
	d := t.TempDir()
	r := NewRelay("gw", "zone", t.Logf)
	pa, pb := filepath.Join(d, "a"), filepath.Join(d, "b")
	for i, p := range []string{pa, pb} {
		l, err := listenUnix(p)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { l.Close() })
		go func(i int, l net.Listener) {
			for {
				c, err := l.Accept()
				if err != nil {
					return
				}
				r.Attach(i, c)
			}
		}(i, l)
	}
	return r, pa, pb
}

func dial(t *testing.T, p string) net.Conn {
	t.Helper()
	c, err := net.Dial("unix", p)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { c.Close() })
	return c
}

func waitFor(t *testing.T, what string, f func() bool) {
	t.Helper()
	for i := 0; i < 200; i++ {
		if f() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("timeout waiting for %s", what)
}

// randFrames: the edge sizes, then random ones; each frame carries its index and is random.
func randFrames(rng *rand.Rand, n int) [][]byte {
	sizes := []int{MinFrame, MinFrame + 1, 60, 1514, 1518, 9014, MaxFrame - 1, MaxFrame}
	var fs [][]byte
	for i := 0; i < n; i++ {
		sz := 0
		if i < len(sizes) {
			sz = sizes[i]
		} else {
			sz = MinFrame + rng.IntN(3000)
			if rng.IntN(20) == 0 {
				sz = MinFrame + rng.IntN(MaxFrame-MinFrame+1)
			}
		}
		f := make([]byte, sz)
		for j := range f {
			f[j] = byte(rng.Uint32())
		}
		binary.BigEndian.PutUint32(f[:4], uint32(i))
		fs = append(fs, f)
	}
	return fs
}

// writeChopped writes the encoded frames in random pieces, so frames straddle writes (as a vsock
// stream may deliver them).
func writeChopped(w io.Writer, rng *rand.Rand, frames [][]byte) error {
	var all []byte
	for _, f := range frames {
		all = appendFrame(all, f)
	}
	for len(all) > 0 {
		k := 1 + rng.IntN(min(len(all), 70000))
		if rng.IntN(4) == 0 {
			k = min(len(all), 1+rng.IntN(7)) // tiny pieces: split headers
		}
		if _, err := w.Write(all[:k]); err != nil {
			return err
		}
		all = all[k:]
	}
	return nil
}

func readN(t *testing.T, c net.Conn, n int) [][]byte {
	t.Helper()
	br := bufio.NewReader(c)
	buf := make([]byte, hdrLen+MaxFrame)
	var got [][]byte
	c.SetReadDeadline(time.Now().Add(20 * time.Second))
	for len(got) < n {
		f, err := readFrame(br, buf)
		if err != nil {
			t.Fatalf("after %d frames: %v", len(got), err)
		}
		got = append(got, append([]byte(nil), f[hdrLen:]...))
	}
	return got
}

func sameFrames(t *testing.T, dir string, want, got [][]byte) {
	t.Helper()
	if len(want) != len(got) {
		t.Fatalf("%s: %d frames, want %d", dir, len(got), len(want))
	}
	for i := range want {
		if !bytes.Equal(want[i], got[i]) {
			t.Fatalf("%s: frame %d differs (len %d vs %d)", dir, i, len(got[i]), len(want[i]))
		}
	}
}

func TestRelayBothWaysChopped(t *testing.T) {
	r, pa, pb := startRelay(t)
	a, b := dial(t, pa), dial(t, pb)
	waitFor(t, "both sides", func() bool { s := r.Stats(); return s.AConnected && s.BConnected })
	rng := rand.New(rand.NewPCG(1, 2))
	fa, fb := randFrames(rng, 3000), randFrames(rng, 3000)
	var wg sync.WaitGroup
	wg.Add(2)
	go func() { defer wg.Done(); writeChopped(a, rand.New(rand.NewPCG(3, 4)), fa) }()
	go func() { defer wg.Done(); writeChopped(b, rand.New(rand.NewPCG(5, 6)), fb) }()
	var gotB, gotA [][]byte
	var rw sync.WaitGroup
	rw.Add(1)
	go func() { defer rw.Done(); gotA = readN(t, a, len(fb)) }()
	gotB = readN(t, b, len(fa))
	rw.Wait()
	wg.Wait()
	sameFrames(t, "gw->zone", fa, gotB)
	sameFrames(t, "zone->gw", fb, gotA)
	s := r.Stats()
	if s.ABFrames != int64(len(fa)) || s.BAFrames != int64(len(fb)) || s.ABDropped+s.BADropped != 0 {
		t.Fatalf("stats %+v", s)
	}
}

func TestRelayBadLengthClosesOnlyThatSide(t *testing.T) {
	for _, n := range []uint32{1, MinFrame - 1, MaxFrame + 1, 0xFFFFFFFF} {
		r, pa, pb := startRelay(t)
		a, b := dial(t, pa), dial(t, pb)
		waitFor(t, "both sides", func() bool { s := r.Stats(); return s.AConnected && s.BConnected })
		var h [4]byte
		binary.BigEndian.PutUint32(h[:], n)
		a.Write(h[:])
		a.Write(make([]byte, 64))
		a.SetReadDeadline(time.Now().Add(5 * time.Second))
		if _, err := a.Read(make([]byte, 1)); err == nil {
			t.Fatalf("len %d: gw side still open", n)
		}
		waitFor(t, "bad counted", func() bool { s := r.Stats(); return s.ABad == 1 && !s.AConnected && s.BConnected })
		// zone still works with a new gw connection
		a2 := dial(t, pa)
		waitFor(t, "gw back", func() bool { return r.Stats().AConnected })
		f := randFrames(rand.New(rand.NewPCG(9, 9)), 10)
		writeChopped(b, rand.New(rand.NewPCG(1, 1)), f)
		sameFrames(t, "zone->gw", f, readN(t, a2, len(f)))
	}
}

func TestRelayReconnectReplacesAndDropsWithoutPeer(t *testing.T) {
	r, pa, pb := startRelay(t)
	a := dial(t, pa)
	waitFor(t, "gw", func() bool { return r.Stats().AConnected })
	f := randFrames(rand.New(rand.NewPCG(7, 7)), 50)
	writeChopped(a, rand.New(rand.NewPCG(2, 2)), f)
	waitFor(t, "dropped", func() bool { return r.Stats().ABDropped == 50 })

	b := dial(t, pb)
	waitFor(t, "zone", func() bool { return r.Stats().BConnected })
	a2 := dial(t, pa) // the gw VM reconnects: the old connection is closed
	waitFor(t, "two gw connects", func() bool { return r.Stats().Connects[0] == 2 })
	a.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := a.Read(make([]byte, 1)); err == nil {
		t.Fatal("old gw connection still open")
	}
	writeChopped(b, rand.New(rand.NewPCG(3, 3)), f)
	sameFrames(t, "zone->new gw", f, readN(t, a2, len(f)))
	writeChopped(a2, rand.New(rand.NewPCG(4, 4)), f)
	sameFrames(t, "new gw->zone", f, readN(t, b, len(f)))
}

// A keepalive (length 0) is consumed: not forwarded, not counted, not bad. Keepalives reach both
// sides; the relay's stats say when each side connected.
func TestRelayKeepalive(t *testing.T) {
	r, pa, pb := startRelay(t)
	a, b := dial(t, pa), dial(t, pb)
	waitFor(t, "both sides", func() bool { s := r.Stats(); return s.AConnected && s.BConnected })
	f := randFrames(rand.New(rand.NewPCG(5, 5)), 1)
	a.Write(appendFrame(append([]byte(nil), keepalive...), f[0]))
	sameFrames(t, "gw->zone", f, readN(t, b, 1))
	s := r.Stats()
	if s.ABFrames != 1 || s.ABad != 0 || !s.AConnected || s.AConnectedMs <= 0 || s.BConnectedMs <= 0 {
		t.Fatalf("stats %+v", s)
	}
	stop := make(chan struct{})
	defer close(stop)
	go r.Keepalives(10*time.Millisecond, stop)
	for _, c := range []net.Conn{a, b} {
		br := bufio.NewReader(c)
		c.SetReadDeadline(time.Now().Add(5 * time.Second))
		got, err := readFrame(br, make([]byte, hdrLen+MaxFrame))
		if err != nil || !isKeepalive(got) {
			t.Fatalf("want a keepalive: %v %v", got, err)
		}
	}
}

// A side that does not read (its socket buffer full, its write stuck) does not hold up the other
// side's keepalives.
func TestRelayKeepaliveNotHeldUpByStuckSide(t *testing.T) {
	r, pa, pb := startRelay(t)
	a, b := dial(t, pa), dial(t, pb)
	_ = a // never read: the relay's writes to gw end up stuck
	waitFor(t, "both sides", func() bool { s := r.Stats(); return s.AConnected && s.BConnected })
	r.a.wmu.Lock() // as a write to gw that does not return
	defer r.a.wmu.Unlock()
	stop := make(chan struct{})
	defer close(stop)
	go r.Keepalives(10*time.Millisecond, stop)
	br := bufio.NewReader(b)
	b.SetReadDeadline(time.Now().Add(5 * time.Second))
	for i := 0; i < 3; i++ {
		got, err := readFrame(br, make([]byte, hdrLen+MaxFrame))
		if err != nil || !isKeepalive(got) {
			t.Fatalf("keepalive %d to zone: %v %v", i, got, err)
		}
	}
}

func TestReadFrameTruncated(t *testing.T) {
	var all []byte
	all = appendFrame(all, make([]byte, 100))
	br := bufio.NewReader(bytes.NewReader(all[:50]))
	if _, err := readFrame(br, make([]byte, hdrLen+MaxFrame)); err != io.ErrUnexpectedEOF {
		t.Fatalf("got %v", err)
	}
}
