package main

import (
	"bufio"
	"flag"
	"fmt"
	"io"
	"log"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

// The forwarder in the guest: a TAP device <-> one stream to the host relay (vsock port 1024 to
// the host, CID 2; a unix socket in the tests). Frames from the TAP while no stream is up are
// dropped, like an unplugged cable. The stream is redialled forever.
//
// On macOS vfkit accepts the guest's vsock connect first and dials the relay's unix socket only
// then; with no relay it closes the stream at once. So a connect that succeeds says nothing:
// a stream that ends within shortLived counts as a failed dial and backs off (redialBackoff).

type fwdState struct {
	mu   sync.Mutex
	conn io.ReadWriteCloser

	tx, rx, txBytes, rxBytes, dropped atomic.Int64
	connects                          atomic.Int64
}

func cmdFwd(args []string) error {
	fs := flag.NewFlagSet("fwd", flag.ExitOnError)
	connect := fs.String("connect", "vsock:2:1024", "the relay: vsock:<cid>:<port> or unix:<path>")
	dev := fs.String("dev", "cable0", "TAP device name")
	mac := fs.String("mac", "", "MAC address of the TAP device")
	addr := fs.String("addr", "", "address/prefix for the TAP device")
	mtu := fs.Int("mtu", 1500, "MTU")
	state := fs.String("state", "", "write connected/disconnected and counters here")
	fs.Parse(args)
	if *mtu < 68 || *mtu > MaxFrame-14 {
		return fmt.Errorf("fwd: mtu %d out of range", *mtu)
	}
	lg := log.New(os.Stderr, "fwd: ", log.LstdFlags|log.Lmicroseconds)
	tap, err := openTap(*dev)
	if err != nil {
		return err
	}
	if err := configureLink(*dev, *mac, *addr, *mtu); err != nil {
		return err
	}
	st := &fwdState{}
	writeState := func(s string) {
		if *state == "" {
			return
		}
		txt := fmt.Sprintf("%s connects=%d tx=%d rx=%d tx_bytes=%d rx_bytes=%d dropped=%d\n", s,
			st.connects.Load(), st.tx.Load(), st.rx.Load(), st.txBytes.Load(), st.rxBytes.Load(), st.dropped.Load())
		os.WriteFile(*state+".tmp", []byte(txt), 0o644)
		os.Rename(*state+".tmp", *state)
	}
	writeState("disconnected")

	// TAP -> stream: one reader; frames are queued and written in batches.
	frames := make(chan []byte, 512)
	pool := sync.Pool{New: func() any { b := make([]byte, MaxFrame); return &b }}
	go func() {
		for {
			bp := pool.Get().(*[]byte)
			n, err := tap.Read(*bp)
			if err != nil {
				lg.Fatalf("tap read: %v", err)
			}
			if n < MinFrame {
				pool.Put(bp)
				continue
			}
			f := (*bp)[:n]
			frames <- f
		}
	}()
	go func() {
		out := make([]byte, 0, batchMax+hdrLen+MaxFrame)
		for f := range frames {
			out = appendFrame(out[:0], f)
			b := f[:cap(f)]
			pool.Put(&b)
			k := int64(1)
			nb := int64(len(f))
		more:
			for len(out) < batchMax {
				select {
				case g := <-frames:
					out = appendFrame(out, g)
					nb += int64(len(g))
					k++
					b := g[:cap(g)]
					pool.Put(&b)
				default:
					break more
				}
			}
			st.mu.Lock()
			c := st.conn
			st.mu.Unlock()
			if c == nil {
				st.dropped.Add(k)
				continue
			}
			if _, err := c.Write(out); err != nil {
				st.dropped.Add(k)
				c.Close()
				continue
			}
			st.tx.Add(k)
			st.txBytes.Add(nb)
		}
	}()
	go func() {
		for range time.Tick(time.Second) {
			st.mu.Lock()
			up := st.conn != nil
			st.mu.Unlock()
			if up {
				writeState("connected")
			} else {
				writeState("disconnected")
			}
		}
	}()

	// stream -> TAP, with the dial loop
	backoff := minBackoff
	buf := make([]byte, hdrLen+MaxFrame)
	for {
		c, err := dialEndpoint(*connect)
		if err != nil {
			time.Sleep(backoff)
			backoff = redialBackoff(backoff, 0, false)
			continue
		}
		t0 := time.Now()
		st.connects.Add(1)
		lg.Printf("connected to %s (#%d)", *connect, st.connects.Load())
		st.mu.Lock()
		st.conn = c
		st.mu.Unlock()
		writeState("connected")
		br := bufio.NewReaderSize(c, 256*1024)
		for {
			f, err := readFrame(br, buf)
			if err != nil {
				lg.Printf("stream: %v", err)
				break
			}
			if _, err := tap.Write(f[hdrLen:]); err != nil {
				// e.g. the link is down; the frame is lost, the stream stays
				st.dropped.Add(1)
				continue
			}
			st.rx.Add(1)
			st.rxBytes.Add(int64(len(f) - hdrLen))
		}
		st.mu.Lock()
		st.conn = nil
		st.mu.Unlock()
		c.Close()
		writeState("disconnected")
		lived := time.Since(t0)
		if lived < shortLived {
			time.Sleep(backoff)
		}
		backoff = redialBackoff(backoff, lived, true)
	}
}
