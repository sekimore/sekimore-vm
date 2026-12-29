package main

import (
	"bufio"
	"encoding/binary"
	"fmt"
	"io"
)

// The cable's framing: each Ethernet frame is a 4-byte big-endian length, then the frame (the
// qemu "stream" netdev format, as gvisor-tap-vsock's qemu protocol). A stream socket carries
// frames back to back; a reader must not assume one read returns one frame.
//
// A length of 0 is a keepalive: no frame follows, and nobody forwards it. The forwarder and the
// relay send one on a stream that has been quiet for keepaliveEvery, and the forwarder drops a
// stream on which nothing arrived for idleTimeout (fwdloop.go). On macOS that is what notices a
// relay that went away: vfkit (tcpproxy) closes the guest's vsock connection only after a write
// from the guest fails, so an idle guest would otherwise keep a dead stream forever.

const (
	hdrLen = 4
	// MinFrame is an Ethernet header with no payload. MaxFrame covers a TAP device with
	// MTU 65521 (65535 minus the 14-byte header).
	MinFrame = 14
	MaxFrame = 65535
	// batchMax bounds one write of several frames.
	batchMax = 256 * 1024
)

// keepalive is a length 0 record: no frame.
var keepalive = []byte{0, 0, 0, 0}

// isKeepalive: readFrame returned a keepalive (a header with length 0, no frame).
func isKeepalive(f []byte) bool { return len(f) == hdrLen }

// ErrFrameLen reports a length outside [MinFrame, MaxFrame], other than a keepalive's 0: the peer is broken or hostile,
// and the stream cannot be resynchronised, so the connection must be closed.
type ErrFrameLen struct{ N uint32 }

func (e ErrFrameLen) Error() string {
	return fmt.Sprintf("frame length %d outside [%d, %d] (0: a keepalive)", e.N, MinFrame, MaxFrame)
}

// readFrame reads one frame into buf (cap >= hdrLen+MaxFrame) and returns header+frame; a
// keepalive is the header alone (isKeepalive).
func readFrame(r *bufio.Reader, buf []byte) ([]byte, error) {
	if _, err := io.ReadFull(r, buf[:hdrLen]); err != nil {
		return nil, err
	}
	n := binary.BigEndian.Uint32(buf[:hdrLen])
	if n == 0 {
		return buf[:hdrLen], nil
	}
	if n < MinFrame || n > MaxFrame {
		return nil, ErrFrameLen{n}
	}
	if _, err := io.ReadFull(r, buf[hdrLen:hdrLen+int(n)]); err != nil {
		if err == io.EOF {
			err = io.ErrUnexpectedEOF
		}
		return nil, err
	}
	return buf[:hdrLen+int(n)], nil
}

// appendFrame appends header+frame to dst.
func appendFrame(dst, frame []byte) []byte {
	var h [hdrLen]byte
	binary.BigEndian.PutUint32(h[:], uint32(len(frame)))
	return append(append(dst, h[:]...), frame...)
}
