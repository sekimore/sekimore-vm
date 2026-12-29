package main

import (
	"flag"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// vsockscan: from a guest, try every vsock port of the host (CID 2) in a range. On OpenVMM each
// try becomes a connect to the host socket <base>_<port>; only the cable's port should answer.

func cmdVsockScan(args []string) error {
	fs := flag.NewFlagSet("vsockscan", flag.ExitOnError)
	cid := fs.Uint("cid", 2, "CID to scan")
	from := fs.Uint("from", 1, "first port")
	to := fs.Uint("to", 2048, "last port")
	skip := fs.String("skip", "1024", "comma-separated ports not to try (the cable: a second connect would replace it)")
	fs.Parse(args)
	skipped := map[uint]bool{}
	for _, s := range strings.Split(*skip, ",") {
		if p, err := strconv.ParseUint(strings.TrimSpace(s), 10, 32); err == nil {
			skipped[uint(p)] = true
		}
	}
	ports := make(chan uint)
	var mu sync.Mutex
	var open []uint
	var tried, errs int
	var firstErr string
	var wg sync.WaitGroup
	for w := 0; w < 16; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for p := range ports {
				c, err := vsockDialTimeout(uint32(*cid), uint32(p), 3*time.Second)
				mu.Lock()
				tried++
				if err == nil {
					open = append(open, p)
					c.Close()
				} else if !isRefused(err) {
					errs++
					if firstErr == "" {
						firstErr = fmt.Sprintf("port %d: %v", p, err)
					}
				}
				mu.Unlock()
			}
		}()
	}
	for p := *from; p <= *to; p++ {
		if !skipped[p] {
			ports <- p
		}
	}
	close(ports)
	wg.Wait()
	sort.Slice(open, func(i, j int) bool { return open[i] < open[j] })
	fmt.Printf("tried=%d open=%v other_errors=%d %s\n", tried, open, errs, firstErr)
	if len(open) > 0 {
		return fmt.Errorf("%d ports accepted", len(open))
	}
	if errs > 0 {
		return fmt.Errorf("%d ports neither accepted nor refused: not a clean scan", errs)
	}
	return nil
}

func isRefused(err error) bool {
	s := err.Error()
	return strings.Contains(s, "connection reset") || strings.Contains(s, "connection refused")
}
