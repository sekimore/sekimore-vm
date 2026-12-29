// chop: a test-only stand-in for the vsock hop between a guest's forwarder and the relay. It
// listens on one unix socket, dials another per connection, and copies both ways in random
// pieces (1 byte up to 64 KiB, some with a short pause), so frames and their length headers
// arrive split as a vsock stream may deliver them. When the dial fails it closes the accepted
// connection, as vfkit does on macOS when no relay listens.
//
// With -half-open, chop passes on the target's close as vfkit does (tcpproxy over a vz vsock
// connection): the accepted connection stays open until a write from it fails, so a quiet
// forwarder does not see its relay go away unless it writes.
//
//	chop [-half-open] <listen path> <target path>
package main

import (
	"flag"
	"io"
	"log"
	"math/rand/v2"
	"net"
	"os"
	"time"
)

// pump copies src to dst in random pieces. A failed write closes src; the end of src closes dst
// unless keepDst (-half-open, from the target's side).
func pump(dst, src net.Conn, rng *rand.Rand, keepDst bool) {
	buf := make([]byte, 64*1024)
	for {
		n, err := src.Read(buf)
		b := buf[:n]
		for len(b) > 0 {
			k := 1 + rng.IntN(len(b))
			if rng.IntN(8) == 0 {
				k = min(len(b), 1+rng.IntN(5))
			}
			if _, werr := dst.Write(b[:k]); werr != nil {
				src.Close()
				return
			}
			b = b[k:]
			if rng.IntN(200) == 0 {
				time.Sleep(time.Duration(rng.IntN(300)) * time.Microsecond)
			}
		}
		if err != nil {
			if err != io.EOF {
				log.Printf("chop: %v", err)
			}
			if !keepDst {
				dst.Close()
			}
			return
		}
	}
}

func main() {
	halfOpen := flag.Bool("half-open", false, "keep the accepted connection open after the target closes, until a write from it fails (vfkit)")
	flag.Parse()
	if flag.NArg() != 2 {
		log.Fatal("usage: chop [-half-open] <listen path> <target path>")
	}
	listen, target := flag.Arg(0), flag.Arg(1)
	os.Remove(listen)
	l, err := net.Listen("unix", listen)
	if err != nil {
		log.Fatal(err)
	}
	for i := uint64(0); ; i++ {
		c, err := l.Accept()
		if err != nil {
			log.Fatal(err)
		}
		t, err := net.Dial("unix", target)
		if err != nil {
			log.Printf("chop: dial %s: %v", target, err)
			c.Close()
			continue
		}
		go pump(t, c, rand.New(rand.NewPCG(i, 1)), false)
		go pump(c, t, rand.New(rand.NewPCG(i, 2)), *halfOpen)
	}
}
