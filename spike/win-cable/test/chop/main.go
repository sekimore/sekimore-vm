// chop: a test-only stand-in for the vsock hop between a guest's forwarder and the relay. It
// listens on one unix socket, dials another per connection, and copies both ways in random
// pieces (1 byte up to 64 KiB, some with a short pause), so frames and their length headers
// arrive split as a vsock stream may deliver them. When the dial fails it closes the accepted
// connection, as vfkit does on macOS when no relay listens.
//
//	chop <listen path> <target path>
package main

import (
	"io"
	"log"
	"math/rand/v2"
	"net"
	"os"
	"time"
)

func pump(dst, src net.Conn, rng *rand.Rand) {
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
			dst.Close()
			return
		}
	}
}

func main() {
	if len(os.Args) != 3 {
		log.Fatal("usage: chop <listen path> <target path>")
	}
	os.Remove(os.Args[1])
	l, err := net.Listen("unix", os.Args[1])
	if err != nil {
		log.Fatal(err)
	}
	for i := uint64(0); ; i++ {
		c, err := l.Accept()
		if err != nil {
			log.Fatal(err)
		}
		t, err := net.Dial("unix", os.Args[2])
		if err != nil {
			log.Printf("chop: dial %s: %v", os.Args[2], err)
			c.Close()
			continue
		}
		go pump(t, c, rand.New(rand.NewPCG(i, 1)))
		go pump(c, t, rand.New(rand.NewPCG(i, 2)))
	}
}
