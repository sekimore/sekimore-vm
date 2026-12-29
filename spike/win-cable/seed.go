package main

import (
	"archive/tar"
	"bytes"
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"net"
	"os"
	"regexp"
	"strconv"
	"strings"
	"time"
)

//go:embed guest/provision.sh
var provisionScript []byte

// cmdSeed writes a VM's cloud-init NoCloud seed (ISO 9660, label CIDATA): user-data with the
// provisioning script and the cable settings, meta-data, and the guest's sekivm-cable binary.
// Generated here, not by PowerShell: Windows PowerShell 5.1 writes UTF-16 or adds a BOM, either
// of which breaks #cloud-config.
func cmdSeed(args []string) error {
	fs := flag.NewFlagSet("seed", flag.ExitOnError)
	out := fs.String("out", "", "the ISO to write")
	vm := fs.String("vm", "", "VM name: gw or zone (the hostname)")
	addr := fs.String("addr", "", "the cable's address/prefix in this VM, e.g. 10.9.0.1/24")
	mac := fs.String("mac", "", "the cable's MAC in this VM")
	mtu := fs.Int("mtu", 1500, "the cable's MTU")
	bin := fs.String("bin", "", "the Linux sekivm-cable binary for the guest")
	wires := fs.String("wires", "", "onevm: name:port:mac[:addr/prefix],... one forwarder (TAP wire-<name>) per cable, instead of -addr/-mac's cable0")
	var bundle multiFlag
	fs.Var(&bundle, "bundle", "dest=src: a file for /opt/spike/<dest> in the guest (repeatable; packed as spike.tar)")
	fs.Parse(args)
	if *out == "" || *bin == "" {
		return errors.New("seed: -out and -bin are required")
	}
	if !regexp.MustCompile(`^[a-z][a-z0-9-]{0,30}$`).MatchString(*vm) {
		return fmt.Errorf("seed: bad vm name %q", *vm)
	}
	ws, err := parseWires(*wires)
	if err != nil {
		return fmt.Errorf("seed: -wires: %w", err)
	}
	if len(ws) == 0 {
		if _, _, err := net.ParseCIDR(*addr); err != nil {
			return fmt.Errorf("seed: -addr: %w", err)
		}
		if _, err := net.ParseMAC(*mac); err != nil {
			return fmt.Errorf("seed: -mac: %w", err)
		}
	}
	b, err := os.ReadFile(*bin)
	if err != nil {
		return err
	}
	if len(b) < 4 || string(b[1:4]) != "ELF" {
		return fmt.Errorf("seed: %s is not a Linux (ELF) binary", *bin)
	}
	files := []isoFile{}
	ud, md := userData(*vm, *addr, *mac, *mtu, ws)
	files = append(files, isoFile{"user-data", ud}, isoFile{"meta-data", md}, isoFile{"sekivm-cable", b})
	if len(bundle) > 0 {
		t, err := tarBundle(bundle)
		if err != nil {
			return fmt.Errorf("seed: -bundle: %w", err)
		}
		files = append(files, isoFile{"spike.tar", t})
	}
	f, err := os.Create(*out)
	if err != nil {
		return err
	}
	err = WriteISO(f, "CIDATA", files)
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	return err
}

// userData returns user-data (JSON, which is valid YAML, after the #cloud-config line) and
// meta-data. A new instance-id per seed: cloud-init runs again for a new seed on the same disk.
func userData(vm, addr, mac string, mtu int, ws []seedWire) ([]byte, []byte) {
	env := fmt.Sprintf("VM=%s\nADDR=%s\nMAC=%s\nMTU=%d\n", vm, addr, mac, mtu)
	if len(ws) > 0 {
		var l []string
		for _, w := range ws {
			l = append(l, fmt.Sprintf("%s:%d:%s:%s", w.name, w.port, w.mac, w.addr))
		}
		env = fmt.Sprintf("VM=%s\nMTU=%d\nWIRES='%s'\n", vm, mtu, strings.Join(l, " "))
	}
	cfg := map[string]any{
		"hostname":        vm,
		"ssh_pwauth":      false,
		"disable_root":    true,
		"package_update":  false,
		"package_upgrade": false,
		"write_files": []map[string]string{
			{"path": "/opt/sekivm/provision.sh", "permissions": "0755", "encoding": "b64",
				"content": base64.StdEncoding.EncodeToString(provisionScript)},
			{"path": "/etc/sekivm/cable.env", "permissions": "0644", "content": env},
		},
		"runcmd": [][]string{{"bash", "/opt/sekivm/provision.sh"}},
	}
	j, _ := json.MarshalIndent(cfg, "", "  ")
	ud := append([]byte("#cloud-config\n"), j...)
	ud = append(ud, '\n')
	md := []byte(fmt.Sprintf("instance-id: sekivm-%s-%d\nlocal-hostname: %s\n", vm, time.Now().Unix(), vm))
	return ud, md
}

type seedWire struct {
	name string
	port int
	mac  string
	addr string // empty: the TAP gets no address
}

// parseWires: "a:1024:02:5e:c0:00:01:02:10.100.1.2/24,b:1026:02:5e:c0:00:02:02" (the MAC has
// colons: name, port, then six MAC octets, then an optional address)
func parseWires(s string) ([]seedWire, error) {
	var out []seedWire
	for _, x := range splitList(s) {
		f := strings.Split(x, ":")
		if len(f) != 8 && len(f) != 9 {
			return nil, fmt.Errorf("%q: want name:port:mac[:addr/prefix]", x)
		}
		w := seedWire{name: f[0], mac: strings.Join(f[2:8], ":")}
		if !regexp.MustCompile(`^[a-z][a-z0-9]{0,5}$`).MatchString(w.name) {
			return nil, fmt.Errorf("%q: bad wire name", x)
		}
		p, err := strconv.Atoi(f[1])
		if err != nil || p < 1 || p > 65535 {
			return nil, fmt.Errorf("%q: bad port", x)
		}
		w.port = p
		if _, err := net.ParseMAC(w.mac); err != nil {
			return nil, fmt.Errorf("%q: %w", x, err)
		}
		if len(f) == 9 {
			if _, _, err := net.ParseCIDR(f[8]); err != nil {
				return nil, fmt.Errorf("%q: %w", x, err)
			}
			w.addr = f[8]
		}
		out = append(out, w)
	}
	return out, nil
}

// tarBundle packs dest=src pairs into a tar (dest relative, forward slashes; mode 0755 for
// scripts, 0644 otherwise); its bytes are the same for the same inputs
func tarBundle(pairs []string) ([]byte, error) {
	var buf bytes.Buffer
	tw := tar.NewWriter(&buf)
	for _, p := range pairs {
		dest, src, ok := strings.Cut(p, "=")
		if !ok || dest == "" || strings.HasPrefix(dest, "/") || strings.Contains(dest, "..") || strings.Contains(dest, "\\") {
			return nil, fmt.Errorf("%q: want dest=src, dest relative", p)
		}
		b, err := os.ReadFile(src)
		if err != nil {
			return nil, err
		}
		mode := int64(0o644)
		if strings.HasSuffix(dest, ".sh") || strings.HasSuffix(dest, ".py") {
			mode = 0o755
		}
		// spike/vz-wiring has no .gitattributes: a Windows checkout may give its scripts CRLF
		b = bytes.ReplaceAll(b, []byte("\r\n"), []byte("\n"))
		if err := tw.WriteHeader(&tar.Header{Name: dest, Mode: mode, Size: int64(len(b)), Typeflag: tar.TypeReg,
			ModTime: time.Unix(0, 0), Format: tar.FormatPAX}); err != nil {
			return nil, err
		}
		if _, err := tw.Write(b); err != nil {
			return nil, err
		}
	}
	if err := tw.Close(); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}
