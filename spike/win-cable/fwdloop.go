package main

import (
	"bufio"
	"fmt"
	"io"
	"log"
	"sync"
	"sync/atomic"
	"time"
)

// The forwarder's loops (fwd_linux.go opens the TAP and calls runFwd): a TAP device <-> one
// stream to the host relay. Frames from the TAP while no stream is up are dropped, like an
// unplugged cable. The stream is redialled forever.
//
// On macOS vfkit accepts the guest's vsock connect first and dials the relay's unix socket only
// then; with no relay it closes the stream at once. So a connect that succeeds says nothing:
// a stream that ends within shortLived counts as a failed dial and backs off (redialBackoff).
//
// vfkit also does not pass a relay's close on to the guest: its proxy closes the vsock connection
// only once a write from the guest fails. So the forwarder writes a keepalive on a stream that
// has been quiet for keepaliveEvery (which makes vfkit close a dead one), and drops a stream on
// which nothing, not even the relay's keepalive, arrived for idleTimeout (a stream that never
// closes, or a write that never returns). Then it redials at once.
const (
	keepaliveEvery = time.Second
	idleTimeout    = 3 * time.Second
)

type fwdState struct {
	mu   sync.Mutex
	conn io.ReadWriteCloser

	tx, rx, txBytes, rxBytes, dropped atomic.Int64
	connects, timeouts                atomic.Int64
	// the last outage: from the end of the last stream that lived shortLived or more (or the
	// start) to the newest connect; streams vfkit closed at once do not end it
	lastDownMs atomic.Int64
}

// line is the state file's text: connected|disconnected, then the counters.
func (st *fwdState) line(s string) string {
	return fmt.Sprintf("%s connects=%d tx=%d rx=%d tx_bytes=%d rx_bytes=%d dropped=%d timeouts=%d last_down_ms=%d\n", s,
		st.connects.Load(), st.tx.Load(), st.rx.Load(), st.txBytes.Load(), st.rxBytes.Load(), st.dropped.Load(),
		st.timeouts.Load(), st.lastDownMs.Load())
}

func (st *fwdState) current() io.ReadWriteCloser {
	st.mu.Lock()
	defer st.mu.Unlock()
	return st.conn
}

// runFwd forwards between tap (one frame per Read/Write) and streams from dial; it returns only
// when the TAP fails. writeState gets "connected" or "disconnected" on every change and every second.
func runFwd(tap io.ReadWriter, dial func() (io.ReadWriteCloser, error), st *fwdState, lg *log.Logger, writeState func(string)) error {
	tapErr := make(chan error, 1)
	// TAP -> stream: one reader; frames are queued and written in batches by one writer, which
	// also writes the keepalives (one writer: records never interleave).
	frames := make(chan []byte, 512)
	pool := sync.Pool{New: func() any { b := make([]byte, MaxFrame); return &b }}
	go func() {
		for {
			bp := pool.Get().(*[]byte)
			n, err := tap.Read(*bp)
			if err != nil {
				tapErr <- fmt.Errorf("tap read: %w", err)
				return
			}
			if n < MinFrame {
				pool.Put(bp)
				continue
			}
			frames <- (*bp)[:n]
		}
	}()
	go func() {
		out := make([]byte, 0, batchMax+hdrLen+MaxFrame)
		tick := time.NewTicker(keepaliveEvery)
		defer tick.Stop()
		wrote := false
		write := func(c io.ReadWriteCloser, b []byte) bool {
			if _, err := c.Write(b); err != nil {
				c.Close()
				return false
			}
			wrote = true
			return true
		}
		for {
			var f []byte
			select {
			case f = <-frames:
			case <-tick.C:
				if c := st.current(); c != nil && !wrote {
					write(c, keepalive)
				}
				wrote = false
				continue
			}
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
			c := st.current()
			if c == nil || !write(c, out) {
				st.dropped.Add(k)
				continue
			}
			st.tx.Add(k)
			st.txBytes.Add(nb)
		}
	}()
	go func() {
		for range time.Tick(time.Second) {
			if st.current() != nil {
				writeState("connected")
			} else {
				writeState("disconnected")
			}
		}
	}()

	// stream -> TAP, with the dial loop
	go func() {
		backoff := minBackoff
		buf := make([]byte, hdrLen+MaxFrame)
		down := time.Now() // the outage's start
		for {
			c, err := dial()
			if err != nil {
				time.Sleep(backoff)
				backoff = redialBackoff(backoff, 0, false)
				continue
			}
			t0 := time.Now()
			st.connects.Add(1)
			st.lastDownMs.Store(t0.Sub(down).Milliseconds())
			lg.Printf("connected (#%d), %dms after the cable went down", st.connects.Load(), st.lastDownMs.Load())
			st.mu.Lock()
			st.conn = c
			st.mu.Unlock()
			writeState("connected")
			// the watchdog: nothing read for idleTimeout closes the stream (and so ends the reads)
			var seen atomic.Int64
			var idle atomic.Bool
			done := make(chan struct{})
			go func() {
				t := time.NewTicker(idleTimeout / 6)
				defer t.Stop()
				last, at := seen.Load(), time.Now()
				for {
					select {
					case <-done:
						return
					case now := <-t.C:
						if n := seen.Load(); n != last {
							last, at = n, now
						} else if now.Sub(at) >= idleTimeout {
							idle.Store(true)
							c.Close()
							return
						}
					}
				}
			}()
			br := bufio.NewReaderSize(c, 256*1024)
			for {
				f, err := readFrame(br, buf)
				if err != nil {
					if idle.Load() {
						st.timeouts.Add(1)
						lg.Printf("stream: nothing for %v, not even a keepalive; dropped", idleTimeout)
					} else {
						lg.Printf("stream: %v", err)
					}
					break
				}
				seen.Add(1)
				if isKeepalive(f) {
					continue
				}
				if _, err := tap.Write(f[hdrLen:]); err != nil {
					// e.g. the link is down; the frame is lost, the stream stays
					st.dropped.Add(1)
					continue
				}
				st.rx.Add(1)
				st.rxBytes.Add(int64(len(f) - hdrLen))
			}
			close(done)
			st.mu.Lock()
			st.conn = nil
			st.mu.Unlock()
			c.Close()
			writeState("disconnected")
			lived := time.Since(t0)
			if lived >= shortLived {
				down = time.Now()
			} else {
				time.Sleep(backoff)
			}
			backoff = redialBackoff(backoff, lived, true)
		}
	}()
	return <-tapErr
}
