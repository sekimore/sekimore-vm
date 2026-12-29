package main

import (
	"bytes"
	"errors"
	"flag"
	"fmt"
	"io"
	"math/rand/v2"
	"net"
	"time"
)

// xfer: a TCP transfer whose every byte is checked. The sender writes a ChaCha8 stream from a
// seed; the receiver regenerates it and compares, so a corrupt, lost or reordered frame that TCP
// did not catch shows up as a mismatch offset.

func xferStream(seed uint64) io.Reader {
	var s [32]byte
	for i := 0; i < 8; i++ {
		s[i] = byte(seed >> (8 * i))
	}
	return rand.NewChaCha8(s)
}

func cmdXfer(args []string) error {
	if len(args) == 0 {
		return errors.New("usage: xfer send|recv ...")
	}
	fs := flag.NewFlagSet("xfer", flag.ExitOnError)
	addr := fs.String("addr", ":5301", "recv: listen address; send: target address")
	n := fs.Int64("bytes", 256<<20, "bytes to transfer")
	seed := fs.Uint64("seed", 7, "stream seed")
	tmo := fs.Int("timeout", 120, "seconds")
	fs.Parse(args[1:])
	dl := time.Now().Add(time.Duration(*tmo) * time.Second)
	switch args[0] {
	case "send":
		c, err := net.DialTimeout("tcp", *addr, 10*time.Second)
		if err != nil {
			return err
		}
		defer c.Close()
		c.SetDeadline(dl)
		t0 := time.Now()
		if _, err := io.CopyN(c, xferStream(*seed), *n); err != nil {
			return err
		}
		c.(*net.TCPConn).CloseWrite()
		io.Copy(io.Discard, c) // wait for the receiver's close
		fmt.Printf("sent %d bytes in %.2fs\n", *n, time.Since(t0).Seconds())
		return nil
	case "recv":
		l, err := net.Listen("tcp", *addr)
		if err != nil {
			return err
		}
		l.(*net.TCPListener).SetDeadline(dl)
		c, err := l.Accept()
		l.Close()
		if err != nil {
			return err
		}
		defer c.Close()
		c.SetDeadline(dl)
		return xferCheck(c, *n, *seed)
	}
	return fmt.Errorf("xfer: unknown mode %q", args[0])
}

func xferCheck(r io.Reader, n int64, seed uint64) error {
	want := xferStream(seed)
	got := make([]byte, 256*1024)
	exp := make([]byte, len(got))
	var off int64
	t0 := time.Now()
	for {
		k, err := r.Read(got)
		if k > 0 {
			if off+int64(k) > n {
				return fmt.Errorf("mismatch: more than %d bytes", n)
			}
			io.ReadFull(want, exp[:k])
			if !bytes.Equal(got[:k], exp[:k]) {
				for i := 0; i < k; i++ {
					if got[i] != exp[i] {
						return fmt.Errorf("mismatch at offset %d", off+int64(i))
					}
				}
			}
			off += int64(k)
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			return fmt.Errorf("after %d bytes: %w", off, err)
		}
	}
	if off != n {
		return fmt.Errorf("mismatch: got %d of %d bytes", off, n)
	}
	s := time.Since(t0).Seconds()
	fmt.Printf("ok %d bytes %.2fs %.0f Mbit/s\n", off, s, float64(off)*8/s/1e6)
	return nil
}
