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

const (
	hdrLen = 4
	// MinFrame is an Ethernet header with no payload. MaxFrame covers a TAP device with
	// MTU 65521 (65535 minus the 14-byte header).
	MinFrame = 14
	MaxFrame = 65535
	// batchMax bounds one write of several frames.
	batchMax = 256 * 1024
)

// ErrFrameLen reports a length outside [MinFrame, MaxFrame]: the peer is broken or hostile,
// and the stream cannot be resynchronised, so the connection must be closed.
type ErrFrameLen struct{ N uint32 }

func (e ErrFrameLen) Error() string {
	return fmt.Sprintf("frame length %d outside [%d, %d]", e.N, MinFrame, MaxFrame)
}

// readFrame reads one frame into buf (cap >= hdrLen+MaxFrame) and returns header+frame.
func readFrame(r *bufio.Reader, buf []byte) ([]byte, error) {
	if _, err := io.ReadFull(r, buf[:hdrLen]); err != nil {
		return nil, err
	}
	n := binary.BigEndian.Uint32(buf[:hdrLen])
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
