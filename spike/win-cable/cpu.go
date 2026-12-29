package main

import (
	"fmt"
	"sort"
	"strings"
	"time"
)

// CPU time of the host processes (both openvmm.exe, the relay) during a throughput run, as a
// percentage of one logical CPU (200% = two CPUs busy).

// cpuSample sums the CPU time of each name's processes (openvmm runs the VM in a worker child).
func cpuSample(pids map[string][]int) map[string]time.Duration {
	s := map[string]time.Duration{}
	for name, ps := range pids {
		for _, pid := range ps {
			if d, err := processCPU(pid); err == nil {
				s[name] += d
			}
		}
	}
	return s
}

func cpuPercent(a, b map[string]time.Duration, wall time.Duration) string {
	if len(a) == 0 || wall <= 0 {
		return "not sampled"
	}
	var names []string
	for n := range a {
		names = append(names, n)
	}
	sort.Strings(names)
	var parts []string
	for _, n := range names {
		if e, ok := b[n]; ok {
			parts = append(parts, fmt.Sprintf("%s %.0f%%", n, 100*float64(e-a[n])/float64(wall)))
		}
	}
	return strings.Join(parts, ", ")
}
