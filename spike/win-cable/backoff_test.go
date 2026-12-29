package main

import (
	"testing"
	"time"
)

func TestRedialBackoff(t *testing.T) {
	// failed dials: doubling, capped
	b := minBackoff
	var seen []time.Duration
	for i := 0; i < 8; i++ {
		b = redialBackoff(b, 0, false)
		seen = append(seen, b)
	}
	want := []time.Duration{200, 400, 800, 1000, 1000, 1000, 1000, 1000}
	for i, w := range want {
		if seen[i] != w*time.Millisecond {
			t.Fatalf("failed dial %d: backoff %v, want %v (all: %v)", i, seen[i], w*time.Millisecond, seen)
		}
	}
	// vfkit with no relay: the connect succeeds and the stream ends at once; it must back off too
	if got := redialBackoff(400*time.Millisecond, 5*time.Millisecond, true); got != 800*time.Millisecond {
		t.Fatalf("short-lived stream: %v, want 800ms", got)
	}
	// a stream that carried the cable for a while: start again from the minimum
	if got := redialBackoff(maxBackoff, 30*time.Second, true); got != minBackoff {
		t.Fatalf("long-lived stream: %v, want %v", got, minBackoff)
	}
}
