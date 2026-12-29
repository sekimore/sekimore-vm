package main

import (
	"bytes"
	"encoding/binary"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestExecOverHybridSocket(t *testing.T) {
	d := t.TempDir()
	base := filepath.Join(d, "vm.sock")
	l, err := listenEndpoint("unix:" + base)
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			go serveOne(c, true, nil)
		}
	}()
	out, code, err := Exec(base, 1025, "echo hi; echo err >&2; exit 3", 10*time.Second)
	if err != nil || code != 3 || !strings.Contains(out, "hi\n") || !strings.Contains(out, "err\n") {
		t.Fatalf("out %q code %d err %v", out, code, err)
	}
	_, code, err = Exec(base, 1025, "sleep 5", 1*time.Second)
	if err != nil || code != 124 {
		t.Fatalf("timeout: code %d err %v", code, err)
	}
	// a background child that keeps nothing open must not hold the reply
	t0 := time.Now()
	_, code, err = Exec(base, 1025, "(sleep 30 > /dev/null 2>&1 &) ; echo started", 10*time.Second)
	if err != nil || code != 0 || time.Since(t0) > 5*time.Second {
		t.Fatalf("background: code %d err %v after %v", code, err, time.Since(t0))
	}
}

func TestHybridDialRefused(t *testing.T) {
	d := t.TempDir()
	base := filepath.Join(d, "vm.sock")
	l, _ := net.Listen("unix", base)
	defer l.Close()
	go func() {
		c, err := l.Accept()
		if err == nil {
			c.Close() // as OpenVMM does when the guest port is closed
		}
	}()
	if _, _, err := hybridDial(base, 1025, 2*time.Second); err == nil {
		t.Fatal("no error")
	}
}

// isoFind walks the root directory of an image written by WriteISO.
func isoFind(t *testing.T, img []byte, name string) []byte {
	t.Helper()
	pvd := img[16*sector:]
	if string(pvd[1:6]) != "CD001" || strings.TrimSpace(string(pvd[40:72])) != "CIDATA" {
		t.Fatalf("pvd %q label %q", pvd[1:6], pvd[40:72])
	}
	if int(binary.LittleEndian.Uint32(pvd[80:]))*sector != len(img) {
		t.Fatalf("volume size %d sectors, image %d bytes", binary.LittleEndian.Uint32(pvd[80:]), len(img))
	}
	rootLBA := binary.LittleEndian.Uint32(pvd[156+2:])
	dir := img[rootLBA*sector : (rootLBA+1)*sector]
	for off := 0; off < len(dir) && dir[off] != 0; off += int(dir[off]) {
		r := dir[off:]
		n := string(r[33 : 33+int(r[32])])
		if n == strings.ToUpper(name)+";1" {
			ext := binary.LittleEndian.Uint32(r[2:])
			sz := binary.LittleEndian.Uint32(r[10:])
			if binary.BigEndian.Uint32(r[6:]) != ext || binary.BigEndian.Uint32(r[14:]) != sz {
				t.Fatal("both-endian fields disagree")
			}
			return img[ext*sector : ext*sector+sz]
		}
	}
	t.Fatalf("%s not in the image", name)
	return nil
}

func TestWriteISO(t *testing.T) {
	big := bytes.Repeat([]byte("0123456789abcdef"), 300000)
	var b bytes.Buffer
	if err := WriteISO(&b, "cidata", []isoFile{{"user-data", []byte("#cloud-config\n")}, {"meta-data", nil}, {"sekivm-cable", big}}); err != nil {
		t.Fatal(err)
	}
	img := b.Bytes()
	if len(img)%sector != 0 {
		t.Fatal("not whole sectors")
	}
	if string(isoFind(t, img, "user-data")) != "#cloud-config\n" || len(isoFind(t, img, "meta-data")) != 0 || !bytes.Equal(isoFind(t, img, "sekivm-cable"), big) {
		t.Fatal("contents differ")
	}
}

func TestUserDataIsCloudConfig(t *testing.T) {
	ud, md := userData("zone", "10.9.0.2/24", "02:5e:c0:00:09:02", 1500, nil)
	if !bytes.HasPrefix(ud, []byte("#cloud-config\n{")) || !bytes.Contains(md, []byte("local-hostname: zone")) {
		t.Fatalf("%s\n%s", ud, md)
	}
}

func TestSummaryMasksAndCounts(t *testing.T) {
	d := t.TempDir()
	rows := filepath.Join(d, "rows.txt")
	os.WriteFile(rows, []byte("\ufeffa.b PASS fine at C:\\Users\\someone\\x\r\nc FAIL x|y\r\nd INFO 192.168.1.20\r\njunk\r\n"), 0o644)
	out := filepath.Join(d, "s.md")
	if err := cmdSummary([]string{"-out", out, "-rows", rows, "-mask", `C:\Users\someone=~`, "-mask", "192.168.1.20=<host-lan>"}); err != nil {
		t.Fatal(err)
	}
	s, _ := os.ReadFile(out)
	for _, w := range []string{"| a.b | PASS | fine at ~\\x |", "| c | FAIL | x\\|y |", "<host-lan>", "**1 PASS, 1 FAIL, 1 INFO**"} {
		if !strings.Contains(string(s), w) {
			t.Fatalf("missing %q in\n%s", w, s)
		}
	}
	if strings.Contains(string(s), "someone") {
		t.Fatal("not masked")
	}
}

func TestParsers(t *testing.T) {
	ping := "64 bytes from 10.9.0.1: icmp_seq=1 ttl=64 time=0.210 ms\n64 bytes from 10.9.0.1: icmp_seq=2 ttl=64 time=0.400 ms\n\n--- 10.9.0.1 ping statistics ---\n2 packets transmitted, 2 received, 0% packet loss, time 1001ms\nrtt min/avg/max/mdev = 0.210/0.305/0.400/0.095 ms\n"
	if s := pingSummary(ping); s != "2/2 received, rtt avg 0.305 ms" {
		t.Fatal(s)
	}
	if s := rttPercentiles(ping); !strings.Contains(s, "p50 0.210 ms, p99 0.400 ms") {
		t.Fatal(s)
	}
	tcp := `{"start":{},"end":{"sum_sent":{"bits_per_second":9.5e8,"retransmits":3},"sum_received":{"bits_per_second":9.4e8}}}`
	if r, err := parseIperf(tcp, false); err != nil || r.mbps != 940 || r.retrans != 3 {
		t.Fatal(r, err)
	}
	udp := `{"end":{"sum":{"bits_per_second":1e8,"lost_percent":0.5,"jitter_ms":0.01},"sum_received":{"bits_per_second":9.9e7,"lost_percent":1.5,"jitter_ms":0.02}}}`
	if r, err := parseIperf(udp, true); err != nil || r.loss != 1.5 {
		t.Fatal(r, err)
	}
	if _, err := parseIperf(`{"error":"unable to connect"}`, false); err == nil || !strings.Contains(err.Error(), "unable") {
		t.Fatal(err)
	}
}

func TestLaunchHoldsStdinOpen(t *testing.T) {
	d := t.TempDir()
	pidf, out := filepath.Join(d, "pid"), filepath.Join(d, "out")
	// cat ends at once on a stdin at EOF; with stdin held open, timeout kills it (124)
	code, err := runLaunch([]string{"-pidfile", pidf, "-stdout", out, "-stderr", filepath.Join(d, "err"), "--",
		"sh", "-c", "timeout 1 cat; echo cat=$?; exit 3"})
	if err != nil || code != 3 {
		t.Fatalf("code %d err %v", code, err)
	}
	if b, _ := os.ReadFile(out); strings.TrimSpace(string(b)) != "cat=124" {
		t.Fatalf("stdin was not held open: %q", b)
	}
	if b, _ := os.ReadFile(pidf); len(strings.TrimSpace(string(b))) == 0 {
		t.Fatal("no pid file")
	}
}
