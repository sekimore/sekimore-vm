package main

import (
	"bufio"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"os"
	"os/signal"
	"sync"
	"sync/atomic"
	"time"
)

// The host relay: the cable between two VMs. Each VM's forwarder dials out (vsock port 1024,
// which OpenVMM turns into a connect to the host AF_UNIX socket <base>_1024), so the relay
// listens on one socket per VM and copies frames between the two connections. No NAT, no DHCP,
// no host network stack: frames only go to the other VM, or nowhere when it is not connected.
//
// A VM may reconnect at any time (forwarder restart, reboot): the newest connection on a side
// replaces the old one. A frame length outside [MinFrame, MaxFrame] closes that side's
// connection (a guest is not trusted). Keepalives (length 0) are consumed, never forwarded; the
// relay sends one to each side every keepaliveEvery (Keepalives), so a forwarder can tell a
// dead stream from a quiet wire.

type side struct {
	name string
	mu   sync.Mutex // guards conn
	conn net.Conn
	wmu  sync.Mutex // one batch at a time on conn

	connects    atomic.Int64
	bad         atomic.Int64
	connectedMs atomic.Int64 // the newest connection's time, ms after the relay started
}

func (s *side) current() net.Conn {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.conn
}

type dirStats struct {
	Frames  atomic.Int64
	Bytes   atomic.Int64
	Writes  atomic.Int64
	Dropped atomic.Int64 // no peer connected, or the write to it failed
}

type Relay struct {
	a, b   *side
	ab, ba dirStats // a->b, b->a
	logf   func(string, ...any)
	start  time.Time
}

func NewRelay(nameA, nameB string, logf func(string, ...any)) *Relay {
	return &Relay{a: &side{name: nameA}, b: &side{name: nameB}, logf: logf, start: time.Now()}
}

// Keepalives writes a keepalive to each connected side every interval, until stop closes. A side
// with a write under way is skipped (frames are going, or that side is stuck), and each write runs
// on its own, so a side that does not read never holds up the other's keepalives. A failed write
// is left to that side's reader, which sees the connection end.
func (r *Relay) Keepalives(every time.Duration, stop <-chan struct{}) {
	t := time.NewTicker(every)
	defer t.Stop()
	for {
		select {
		case <-stop:
			return
		case <-t.C:
		}
		for _, s := range []*side{r.a, r.b} {
			if c := s.current(); c != nil && s.wmu.TryLock() {
				go func() {
					defer s.wmu.Unlock()
					c.Write(keepalive)
				}()
			}
		}
	}
}

// Attach makes c the current connection of side a (which=0) or b (which=1) and forwards its
// frames to the other side until it fails or is replaced.
func (r *Relay) Attach(which int, c net.Conn) {
	src, dst, st := r.a, r.b, &r.ab
	if which == 1 {
		src, dst, st = r.b, r.a, &r.ba
	}
	src.mu.Lock()
	old := src.conn
	src.conn = c
	src.mu.Unlock()
	if old != nil {
		old.Close()
	}
	src.connects.Add(1)
	src.connectedMs.Store(max(1, time.Since(r.start).Milliseconds()))
	r.logf("%s connected (#%d)", src.name, src.connects.Load())
	go r.forward(src, dst, st, c)
}

func (r *Relay) forward(src, dst *side, st *dirStats, c net.Conn) {
	br := bufio.NewReaderSize(c, 256*1024)
	buf := make([]byte, hdrLen+MaxFrame)
	out := make([]byte, 0, batchMax+hdrLen+MaxFrame)
	var frames, bytes int64
	flush := func() {
		if len(out) == 0 {
			return
		}
		d := dst.current()
		if d == nil {
			st.Dropped.Add(frames)
		} else {
			dst.wmu.Lock()
			_, err := d.Write(out)
			dst.wmu.Unlock()
			if err != nil {
				st.Dropped.Add(frames)
			} else {
				st.Frames.Add(frames)
				st.Bytes.Add(bytes)
				st.Writes.Add(1)
			}
		}
		out, frames, bytes = out[:0], 0, 0
	}
	var err error
	for {
		var f []byte
		f, err = readFrame(br, buf)
		if err != nil {
			break
		}
		if !isKeepalive(f) {
			out = append(out, f...)
			frames++
			bytes += int64(len(f) - hdrLen)
		}
		// write when no complete header is waiting, or the batch is full
		if br.Buffered() < hdrLen || len(out) >= batchMax {
			flush()
		}
	}
	flush()
	var fl ErrFrameLen
	if errors.As(err, &fl) {
		src.bad.Add(1)
		r.logf("%s: %v; closing", src.name, err)
	} else if err != io.EOF {
		r.logf("%s: %v", src.name, err)
	}
	src.mu.Lock()
	if src.conn == c {
		src.conn = nil
		r.logf("%s disconnected", src.name)
	}
	src.mu.Unlock()
	c.Close()
}

type RelayStats struct {
	A, B       string
	AConnected bool     `json:"a_connected"`
	BConnected bool     `json:"b_connected"`
	ABFrames   int64    `json:"ab_frames"`
	ABBytes    int64    `json:"ab_bytes"`
	ABWrites   int64    `json:"ab_writes"`
	ABDropped  int64    `json:"ab_dropped"`
	BAFrames   int64    `json:"ba_frames"`
	BABytes    int64    `json:"ba_bytes"`
	BAWrites   int64    `json:"ba_writes"`
	BADropped  int64    `json:"ba_dropped"`
	ABad       int64    `json:"a_bad"`
	BBad       int64    `json:"b_bad"`
	Connects   [2]int64 `json:"connects"`
	// the newest connection of each side, ms after this relay started (0: none yet)
	AConnectedMs int64 `json:"a_connected_ms"`
	BConnectedMs int64 `json:"b_connected_ms"`
}

func (r *Relay) Stats() RelayStats {
	return RelayStats{
		A: r.a.name, B: r.b.name,
		AConnected: r.a.current() != nil, BConnected: r.b.current() != nil,
		ABFrames: r.ab.Frames.Load(), ABBytes: r.ab.Bytes.Load(), ABWrites: r.ab.Writes.Load(), ABDropped: r.ab.Dropped.Load(),
		BAFrames: r.ba.Frames.Load(), BABytes: r.ba.Bytes.Load(), BAWrites: r.ba.Writes.Load(), BADropped: r.ba.Dropped.Load(),
		ABad: r.a.bad.Load(), BBad: r.b.bad.Load(),
		Connects:     [2]int64{r.a.connects.Load(), r.b.connects.Load()},
		AConnectedMs: r.a.connectedMs.Load(), BConnectedMs: r.b.connectedMs.Load(),
	}
}

// listenUnix removes a stale socket file (left after a crash, on Windows as on Linux) and listens.
// The paths are the kit's own, under its work directory.
func listenUnix(path string) (net.Listener, error) {
	os.Remove(path) // not Lstat first: how Windows reports a socket file is untested
	return net.Listen("unix", path)
}

func cmdRelay(args []string) error {
	fs := flag.NewFlagSet("relay", flag.ExitOnError)
	a := fs.String("a", "", "AF_UNIX socket path for side A (e.g. <gw base>_1024)")
	b := fs.String("b", "", "AF_UNIX socket path for side B (e.g. <zone base>_1024)")
	na := fs.String("name-a", "gw", "name of side A in logs and stats")
	nb := fs.String("name-b", "zone", "name of side B")
	statsPath := fs.String("stats", "", "write counters here as JSON every second")
	fs.Parse(args)
	if *a == "" || *b == "" {
		return fmt.Errorf("relay: -a and -b are required")
	}
	lg := log.New(os.Stderr, "relay: ", log.LstdFlags|log.Lmicroseconds)
	r := NewRelay(*na, *nb, lg.Printf)
	go r.Keepalives(keepaliveEvery, nil)
	for i, p := range []string{*a, *b} {
		l, err := listenUnix(p)
		if err != nil {
			return fmt.Errorf("listen %s: %w", p, err)
		}
		lg.Printf("listening on %s", p)
		go func(i int, l net.Listener) {
			for {
				c, err := l.Accept()
				if err != nil {
					lg.Printf("accept: %v", err)
					time.Sleep(100 * time.Millisecond)
					continue
				}
				r.Attach(i, c)
			}
		}(i, l)
	}
	write := func() {
		if *statsPath == "" {
			return
		}
		j, _ := json.Marshal(r.Stats())
		tmp := *statsPath + ".tmp"
		if os.WriteFile(tmp, append(j, '\n'), 0o644) == nil {
			os.Rename(tmp, *statsPath)
		}
	}
	sig := make(chan os.Signal, 1)
	signal.Notify(sig, os.Interrupt)
	t := time.NewTicker(time.Second)
	for {
		select {
		case <-t.C:
			write()
		case <-sig:
			write()
			s := r.Stats()
			lg.Printf("stopping: %s->%s %d frames %d bytes, %s->%s %d frames %d bytes", s.A, s.B, s.ABFrames, s.ABBytes, s.B, s.A, s.BAFrames, s.BABytes)
			return nil
		}
	}
}
