package main

import "time"

// The forwarder's redial pacing (fwd_linux.go). A stream that lived at least shortLived was a
// real connection: the next dial is at once and the backoff starts again from minBackoff. A failed
// dial, or a stream that ended sooner (vfkit with no relay behind it), doubles the wait up to
// maxBackoff.
const (
	minBackoff = 100 * time.Millisecond
	maxBackoff = 2 * time.Second
	shortLived = time.Second
)

// redialBackoff returns the wait before the dial after next. connected: the dial succeeded and
// the stream lived for lived.
func redialBackoff(cur, lived time.Duration, connected bool) time.Duration {
	if connected && lived >= shortLived {
		return minBackoff
	}
	if cur *= 2; cur > maxBackoff {
		cur = maxBackoff
	}
	return cur
}
