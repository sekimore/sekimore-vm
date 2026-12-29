package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"math"
	"os"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// measure: the checks of one run, from the host, over each VM's control channel. Writes one row
// per check ("step RESULT detail") to -out; summary turns them into the table.

type vmRef struct {
	name, sock, ip string
}

type measurer struct {
	port    int
	out     *os.File
	gw, zn  vmRef
	stats   string
	pids    map[string][]int
	failed  int
	scanTo  int
	verbose bool
	// crashes: notes on VMs whose openvmm exited unexpectedly, added to every FAIL row
	crashes func() []string
}

func (m *measurer) row(step, res, format string, a ...any) {
	d := strings.Join(strings.Fields(fmt.Sprintf(format, a...)), " ")
	if res == "FAIL" && m.crashes != nil {
		for _, c := range m.crashes() {
			if c = strings.Join(strings.Fields(c), " "); !strings.Contains(d, c) {
				d += " [" + c + "]"
			}
		}
	}
	fmt.Fprintf(m.out, "%s %s %s\n", step, res, d)
	fmt.Printf("%-5s %-28s %s\n", res, step, d)
	if res == "FAIL" {
		m.failed++
	}
}

func (m *measurer) exec(v vmRef, cmd string, tmo time.Duration) (string, int, error) {
	out, code, err := Exec(v.sock, m.port, cmd, tmo)
	if m.verbose {
		fmt.Fprintf(os.Stderr, "[%s] %s -> %d %v\n%s", v.name, cmd, code, err, out)
	}
	return out, code, err
}

func firstLine(s string) string {
	s = strings.TrimSpace(s)
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		return s[:i]
	}
	return s
}

func cmdMeasure(args []string) error {
	fs := flag.NewFlagSet("measure", flag.ExitOnError)
	gwSock := fs.String("gw-sock", "", "the gw VM's --virtio-vsock-path")
	znSock := fs.String("zone-sock", "", "the zone VM's --virtio-vsock-path")
	gwIP := fs.String("gw-ip", "10.9.0.1", "")
	znIP := fs.String("zone-ip", "10.9.0.2", "")
	port := fs.Int("port", 1025, "the guests' control port")
	stats := fs.String("relay-stats", "", "the relay's -stats file")
	out := fs.String("out", "", "append rows here")
	dur := fs.Int("dur", 10, "seconds per iperf3 TCP run")
	xbytes := fs.Int64("xfer-bytes", 256<<20, "bytes per integrity transfer")
	probes := fs.String("probes", "", "label=ip[:port],... addresses the guests must not reach (the host, its gateway, a LAN host, a public IP)")
	pids := fs.String("pids", "", "name=pid[+pid...],... processes whose CPU is sampled during each throughput run (summed per name)")
	wait := fs.Int("wait", 300, "seconds to wait for the control channels")
	udpRates := fs.String("udp-rates", "100M,500M", "iperf3 -u -b rates")
	scanTo := fs.Int("scan-to", 2048, "vsockscan host ports 1..N from each guest (0: skip)")
	verbose := fs.Bool("v", false, "print every command and its output on stderr")
	idle := fs.Int("idle", 60, "seconds of idle CPU sampling at the end, both VMs idle (0: skip)")
	fs.Parse(args)
	if *gwSock == "" || *znSock == "" || *out == "" {
		return errors.New("measure: -gw-sock, -zone-sock and -out are required")
	}
	f, err := os.OpenFile(*out, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return err
	}
	defer f.Close()
	m := &measurer{port: *port, out: f, stats: *stats, verbose: *verbose, scanTo: *scanTo,
		gw: vmRef{"gw", *gwSock, *gwIP}, zn: vmRef{"zone", *znSock, *znIP}, pids: map[string][]int{}}
	for _, p := range splitList(*pids) {
		k, v, _ := strings.Cut(p, "=")
		for _, x := range strings.Split(v, "+") {
			if n, err := strconv.Atoi(x); err == nil {
				m.pids[k] = append(m.pids[k], n)
			}
		}
	}
	vms := []vmRef{m.gw, m.zn}

	// control channel and the guest's links
	up := 0
	for _, v := range vms {
		t0 := time.Now()
		var o string
		var err error
		for time.Since(t0) < time.Duration(*wait)*time.Second {
			o, _, err = m.exec(v, "uname -rm", 10*time.Second)
			if err == nil {
				break
			}
			time.Sleep(2 * time.Second)
		}
		if err != nil {
			m.row(v.name+".ctl", "FAIL", "no control channel over vsock within %ds: %v", *wait, err)
			continue
		}
		up++
		m.row(v.name+".ctl", "PASS", "vsock control channel up after %.0fs; %s", time.Since(t0).Seconds(), firstLine(o))
		o, _, _ = m.exec(v, "cat /var/lib/sekivm/provisioned", 10*time.Second)
		m.row(v.name+".provisioned", "INFO", "%s", firstLine(o))
		// a NIC is a link backed by a device (virtio-net: /sys/class/net/<if>/device); the
		// kernel's own fallback tunnels (sit0, gre0, ...) and the TAP are not
		o, _, err = m.exec(v, "cd /sys/class/net && for d in *; do if [ -e $d/device ]; then echo nic:$d; else echo $d; fi; done", 10*time.Second)
		links := strings.Fields(o)
		var nics []string
		hasCable := false
		for _, l := range links {
			if strings.HasPrefix(l, "nic:") {
				nics = append(nics, l[4:])
			}
			hasCable = hasCable || l == "cable0"
		}
		switch {
		case err != nil:
			m.row(v.name+".links", "FAIL", "not checked: %v", err)
		case len(nics) > 0:
			m.row(v.name+".links", "FAIL", "NIC(s) present: %s; links: %s", strings.Join(nics, " "), strings.Join(links, " "))
		case !hasCable:
			m.row(v.name+".links", "FAIL", "no cable0; links: %s", strings.Join(links, " "))
		default:
			m.row(v.name+".links", "PASS", "no NIC, cable0 present; links: %s", strings.Join(links, " "))
		}
		o, _, _ = m.exec(v, "ip -4 route | tr '\\n' ';'", 10*time.Second)
		m.row(v.name+".routes", "INFO", "%s", strings.TrimSpace(o))
	}
	if up < 2 {
		return fmt.Errorf("measure: %d of 2 control channels up", up)
	}

	// the cable
	for _, v := range vms {
		var o string
		t0 := time.Now()
		for time.Since(t0) < 60*time.Second {
			o, _, _ = m.exec(v, "cat /run/sekivm/fwd.state 2>&1", 10*time.Second)
			if strings.HasPrefix(o, "connected") {
				break
			}
			time.Sleep(time.Second)
		}
		if strings.HasPrefix(o, "connected") {
			m.row(v.name+".cable.fwd", "PASS", "forwarder connected to the relay (vsock 1024); %s", firstLine(o))
		} else {
			lg, _, _ := m.exec(v, "journalctl -u sekivm-fwd -n 5 --no-pager 2>&1 | tr '\\n' ';'", 10*time.Second)
			m.row(v.name+".cable.fwd", "FAIL", "state %q; %s", firstLine(o), lg)
		}
	}
	if st, err := readRelayStats(m.stats); err == nil {
		if st.AConnected && st.BConnected {
			m.row("relay.link", "PASS", "both VMs connected to the relay (connects gw %d, zone %d)", st.Connects[0], st.Connects[1])
		} else {
			m.row("relay.link", "FAIL", "gw connected %v, zone connected %v", st.AConnected, st.BConnected)
		}
	} else if m.stats != "" {
		m.row("relay.link", "FAIL", "relay stats: %v", err)
	}

	pingOK := 0
	for _, d := range [][2]vmRef{{m.zn, m.gw}, {m.gw, m.zn}} {
		o, code, err := m.exec(d[0], "ping -c 5 -W 2 "+d[1].ip, 30*time.Second)
		step := fmt.Sprintf("cable.ping.%s-%s", d[0].name, d[1].name)
		if err == nil && code == 0 {
			pingOK++
			m.row(step, "PASS", "%s", pingSummary(o))
		} else {
			m.row(step, "FAIL", "exit %d %v: %s", code, errOr(err), pingSummary(o))
		}
	}
	if pingOK == 0 {
		m.row("cable.measure", "INFO", "not measured: no ping across the cable")
		m.isolation(vms, *probes)
		m.idleCPU(*idle)
		m.relayCounters()
		return m.result()
	}

	o, _, _ := m.exec(m.zn, "ip -o link show cable0 | grep -o 'mtu [0-9]*'", 10*time.Second)
	m.row("cable.mtu", "INFO", "%s", strings.TrimSpace(o))
	o, code, err := m.exec(m.zn, "ping -c 500 -i 0.01 -W 1 "+m.gw.ip, 60*time.Second)
	if err == nil && code == 0 {
		m.row("cable.rtt.zone-gw", "INFO", "%s", rttPercentiles(o))
	} else {
		m.row("cable.rtt.zone-gw", "INFO", "not measured: exit %d %v", code, errOr(err))
	}

	// throughput (iperf3; the server in the gw VM, -R for the other direction)
	_, code, err = m.exec(m.gw, "pkill -x iperf3; sleep 0.2; iperf3 -s -D -I /run/sekivm-iperf3.pid", 15*time.Second)
	if err != nil || code != 0 {
		m.row("cable.iperf3", "FAIL", "iperf3 server in the gw VM: exit %d %v", code, errOr(err))
	} else {
		time.Sleep(500 * time.Millisecond)
		for _, t := range []struct {
			step, args string
		}{
			{"cable.tcp.zone-gw.1", ""}, {"cable.tcp.gw-zone.1", "-R"},
			{"cable.tcp.zone-gw.4", "-P 4"}, {"cable.tcp.gw-zone.4", "-P 4 -R"},
		} {
			m.iperf(t.step, fmt.Sprintf("iperf3 -c %s -t %d -J %s", m.gw.ip, *dur, t.args), *dur, false, 0)
		}
		for i, r := range splitList(*udpRates) {
			lim := -1.0
			if i == 0 {
				lim = 5 // the lowest rate must get through: Done-when's UDP
			}
			m.iperf("cable.udp.zone-gw."+r, fmt.Sprintf("iperf3 -c %s -u -b %s -t 5 -J", m.gw.ip, r), 5, true, lim)
			m.iperf("cable.udp.gw-zone."+r, fmt.Sprintf("iperf3 -c %s -u -b %s -t 5 -J -R", m.gw.ip, r), 5, true, lim)
		}
		m.exec(m.gw, "kill $(cat /run/sekivm-iperf3.pid) 2>/dev/null", 10*time.Second)
	}

	// every byte checked, both ways
	for _, d := range [][2]vmRef{{m.zn, m.gw}, {m.gw, m.zn}} {
		m.integrity(d[0], d[1], *xbytes)
	}

	m.isolation(vms, *probes)
	m.idleCPU(*idle)
	m.relayCounters()
	return m.result()
}

// idleCPU: the CPU of the host processes (both openvmm.exe, the relay) while both VMs sit idle,
// with no traffic and no control command, and the frames that crossed the cable meanwhile.
func (m *measurer) idleCPU(sec int) {
	if sec <= 0 {
		return
	}
	if len(m.pids) == 0 {
		m.row("idle.cpu", "INFO", "not sampled: no -pids")
		return
	}
	s0, err0 := readRelayStats(m.stats)
	c0 := cpuSample(m.pids)
	t0 := time.Now()
	time.Sleep(time.Duration(sec) * time.Second)
	cpu := cpuPercent(c0, cpuSample(m.pids), time.Since(t0))
	frames := ""
	if s1, err1 := readRelayStats(m.stats); err0 == nil && err1 == nil {
		frames = fmt.Sprintf("; frames over the cable meanwhile: gw->zone %d, zone->gw %d",
			s1.ABFrames-s0.ABFrames, s1.BAFrames-s0.BAFrames)
	}
	m.row("idle.cpu", "INFO", "%ds, both VMs idle: %s%s", sec, cpu, frames)
}

func (m *measurer) result() error {
	if m.failed > 0 {
		return fmt.Errorf("%d checks failed", m.failed)
	}
	return nil
}

func (m *measurer) iperf(step, cmd string, dur int, udp bool, maxLoss float64) {
	c0 := cpuSample(m.pids)
	t0 := time.Now()
	o, code, err := m.exec(m.zn, cmd, time.Duration(dur+30)*time.Second)
	wall := time.Since(t0)
	cpu := cpuPercent(c0, cpuSample(m.pids), wall)
	if err != nil || code != 0 {
		m.row(step, "FAIL", "exit %d %v: %s", code, errOr(err), iperfError(o))
		return
	}
	r, perr := parseIperf(o, udp)
	if perr != nil {
		m.row(step, "FAIL", "%v", perr)
		return
	}
	if !udp {
		m.row(step, "PASS", "%.0f Mbit/s, %d retransmits; cpu %s", r.mbps, r.retrans, cpu)
		return
	}
	res := "INFO"
	if maxLoss >= 0 {
		res = "PASS"
		if r.loss > maxLoss {
			res = "FAIL"
		}
	}
	m.row(step, res, "%.0f Mbit/s received, loss %.2f%%, jitter %.3f ms; cpu %s", r.mbps, r.loss, r.jitter, cpu)
}

func (m *measurer) integrity(from, to vmRef, n int64) {
	step := fmt.Sprintf("cable.integrity.%s-%s", from.name, to.name)
	recv := fmt.Sprintf("rm -f /run/sekivm-xfer.out; (sekivm-cable xfer recv -addr %s:5301 -bytes %d -timeout 180 > /run/sekivm-xfer.out 2>&1; echo \"exit $?\" >> /run/sekivm-xfer.out) > /dev/null 2>&1 &", to.ip, n)
	if _, code, err := m.exec(to, recv, 10*time.Second); err != nil || code != 0 {
		m.row(step, "FAIL", "receiver: exit %d %v", code, errOr(err))
		return
	}
	time.Sleep(time.Second)
	so, code, err := m.exec(from, fmt.Sprintf("sekivm-cable xfer send -addr %s:5301 -bytes %d -timeout 180", to.ip, n), 200*time.Second)
	ro, _, _ := m.exec(to, "for i in $(seq 30); do grep -q '^exit' /run/sekivm-xfer.out && break; sleep 1; done; cat /run/sekivm-xfer.out", 40*time.Second)
	if err == nil && code == 0 && strings.HasPrefix(ro, "ok ") && strings.Contains(ro, "exit 0") {
		m.row(step, "PASS", "%s", firstLine(ro))
	} else {
		m.row(step, "FAIL", "sender: exit %d %v %s; receiver: %s", code, errOr(err), firstLine(so), strings.ReplaceAll(strings.TrimSpace(ro), "\n", "; "))
	}
}

func (m *measurer) isolation(vms []vmRef, probes string) {
	for _, v := range vms {
		for _, p := range splitList(probes) {
			label, target, _ := strings.Cut(p, "=")
			ip, port, ok := strings.Cut(target, ":")
			if !ok {
				port = "443"
			}
			step := fmt.Sprintf("%s.deny.%s", v.name, label)
			// a default route into the cable (via the other VM) for the probe, so the packets
			// do enter the cable: without it they fail in the guest with "network unreachable"
			// and a relay that leaked to the LAN would still pass
			o, _, err := m.exec(v, fmt.Sprintf(
				"command -v ping >/dev/null || echo no-ping; ip route replace default via %s dev cable0 && echo route-added; "+
					"ping -c 1 -W 2 %s >/dev/null 2>&1 && echo ping-ok; timeout 4 bash -c 'exec 3<>/dev/tcp/%s/%s' 2>/dev/null && echo tcp-ok; "+
					"ip route del default via %s dev cable0; echo done",
				peerOf(m, v).ip, ip, ip, port, peerOf(m, v).ip), 20*time.Second)
			switch {
			case err != nil || !strings.Contains(o, "done"):
				m.row(step, "FAIL", "not checked: %v", errOr(err))
			case strings.Contains(o, "no-ping") || !strings.Contains(o, "route-added"):
				m.row(step, "FAIL", "not checked: %s", strings.Join(strings.Fields(o), " "))
			case strings.Contains(o, "ping-ok") || strings.Contains(o, "tcp-ok"):
				m.row(step, "FAIL", "%s reached (%s)", label, strings.Join(strings.Fields(strings.ReplaceAll(o, "done", "")), ", "))
			default:
				m.row(step, "PASS", "no ping, no tcp/%s to %s, with a default route into the cable", port, label)
			}
		}
		if m.scanTo <= 0 {
			continue
		}
		o, code, err := m.exec(v, fmt.Sprintf("sekivm-cable vsockscan -cid 2 -from 1 -to %d -skip 1024 2>&1", m.scanTo), 420*time.Second)
		switch {
		case err != nil:
			m.row(v.name+".vsock.scan", "FAIL", "not checked: %v", err)
		case code == 0:
			m.row(v.name+".vsock.scan", "PASS", "host vsock ports 1-%d but the cable's 1024: none accepts; %s", m.scanTo, firstLine(o))
		default:
			m.row(v.name+".vsock.scan", "FAIL", "%s", firstLine(o))
		}
	}
}

func peerOf(m *measurer, v vmRef) vmRef {
	if v.name == m.gw.name {
		return m.zn
	}
	return m.gw
}

func (m *measurer) relayCounters() {
	st, err := readRelayStats(m.stats)
	if err != nil {
		if m.stats != "" {
			m.row("relay.counters", "INFO", "no stats: %v", err)
		}
		return
	}
	m.row("relay.counters", "INFO", "gw->zone %d frames %d bytes in %d writes (%d dropped); zone->gw %d frames %d bytes in %d writes (%d dropped)",
		st.ABFrames, st.ABBytes, st.ABWrites, st.ABDropped, st.BAFrames, st.BABytes, st.BAWrites, st.BADropped)
	if st.ABad+st.BBad == 0 {
		m.row("relay.bad-frames", "PASS", "no frame with a bad length from either VM")
	} else {
		m.row("relay.bad-frames", "FAIL", "bad frame lengths: gw %d, zone %d", st.ABad, st.BBad)
	}
}

func readRelayStats(p string) (RelayStats, error) {
	var s RelayStats
	if p == "" {
		return s, errors.New("no -relay-stats")
	}
	time.Sleep(1100 * time.Millisecond) // the relay writes it every second
	b, err := os.ReadFile(p)
	if err != nil {
		return s, err
	}
	return s, json.Unmarshal(b, &s)
}

func errOr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

func splitList(s string) []string {
	var r []string
	for _, x := range strings.Split(s, ",") {
		if x = strings.TrimSpace(x); x != "" {
			r = append(r, x)
		}
	}
	return r
}

var reLoss = regexp.MustCompile(`(\d+) packets transmitted, (\d+) received.*?([\d.]+)% packet loss`)
var reRTT = regexp.MustCompile(`= ([\d.]+)/([\d.]+)/([\d.]+)/([\d.]+) ms`)
var reTime = regexp.MustCompile(`time=([\d.]+) ms`)

func pingSummary(o string) string {
	s := ""
	if m := reLoss.FindStringSubmatch(o); m != nil {
		s = fmt.Sprintf("%s/%s received", m[2], m[1])
	}
	if m := reRTT.FindStringSubmatch(o); m != nil {
		s += fmt.Sprintf(", rtt avg %s ms", m[2])
	}
	if s == "" {
		return firstLine(o)
	}
	return s
}

func rttPercentiles(o string) string {
	var v []float64
	for _, m := range reTime.FindAllStringSubmatch(o, -1) {
		if x, err := strconv.ParseFloat(m[1], 64); err == nil {
			v = append(v, x)
		}
	}
	if len(v) == 0 {
		return "no replies"
	}
	sort.Float64s(v)
	pct := func(p float64) float64 { return v[int(math.Min(float64(len(v)-1), math.Ceil(p*float64(len(v)))-1))] }
	loss := ""
	if m := reLoss.FindStringSubmatch(o); m != nil {
		loss = fmt.Sprintf(", %s%% loss", m[3])
	}
	return fmt.Sprintf("%d pings at 10 ms: p50 %.3f ms, p99 %.3f ms, max %.3f ms%s", len(v), pct(0.5), pct(0.99), v[len(v)-1], loss)
}

type iperfResult struct {
	mbps, loss, jitter float64
	retrans            int64
}

func iperfError(o string) string {
	var j struct {
		Error string `json:"error"`
	}
	if json.Unmarshal([]byte(o), &j) == nil && j.Error != "" {
		return j.Error
	}
	return firstLine(o)
}

func parseIperf(o string, udp bool) (iperfResult, error) {
	var j struct {
		Error string `json:"error"`
		End   struct {
			SumSent struct {
				BPS         float64 `json:"bits_per_second"`
				Retransmits int64   `json:"retransmits"`
			} `json:"sum_sent"`
			SumReceived *struct {
				BPS         float64  `json:"bits_per_second"`
				LostPercent *float64 `json:"lost_percent"`
				Jitter      float64  `json:"jitter_ms"`
			} `json:"sum_received"`
			Sum *struct {
				BPS         float64 `json:"bits_per_second"`
				LostPercent float64 `json:"lost_percent"`
				Jitter      float64 `json:"jitter_ms"`
			} `json:"sum"`
		} `json:"end"`
	}
	if err := json.Unmarshal([]byte(o), &j); err != nil {
		return iperfResult{}, fmt.Errorf("iperf3 output: %v: %s", err, firstLine(o))
	}
	if j.Error != "" {
		return iperfResult{}, errors.New(j.Error)
	}
	r := iperfResult{retrans: j.End.SumSent.Retransmits}
	if !udp {
		if j.End.SumReceived == nil {
			return r, errors.New("iperf3: no end.sum_received")
		}
		r.mbps = j.End.SumReceived.BPS / 1e6
		return r, nil
	}
	// UDP: the receiver's view (iperf3 3.13+ has sum_received with the loss; older only sum)
	if sr := j.End.SumReceived; sr != nil && sr.LostPercent != nil {
		r.mbps, r.loss, r.jitter = sr.BPS/1e6, *sr.LostPercent, sr.Jitter
	} else if j.End.Sum != nil {
		r.mbps, r.loss, r.jitter = j.End.Sum.BPS/1e6, j.End.Sum.LostPercent, j.End.Sum.Jitter
	} else {
		return r, errors.New("iperf3: no end.sum")
	}
	return r, nil
}
