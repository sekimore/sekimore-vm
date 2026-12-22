package main

import (
	_ "embed"
	"encoding/base64"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"net"
	"os"
	"regexp"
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
	fs.Parse(args)
	if *out == "" || *bin == "" {
		return errors.New("seed: -out and -bin are required")
	}
	if !regexp.MustCompile(`^[a-z][a-z0-9-]{0,30}$`).MatchString(*vm) {
		return fmt.Errorf("seed: bad vm name %q", *vm)
	}
	if _, _, err := net.ParseCIDR(*addr); err != nil {
		return fmt.Errorf("seed: -addr: %w", err)
	}
	if _, err := net.ParseMAC(*mac); err != nil {
		return fmt.Errorf("seed: -mac: %w", err)
	}
	b, err := os.ReadFile(*bin)
	if err != nil {
		return err
	}
	if len(b) < 4 || string(b[1:4]) != "ELF" {
		return fmt.Errorf("seed: %s is not a Linux (ELF) binary", *bin)
	}
	ud, md := userData(*vm, *addr, *mac, *mtu)
	f, err := os.Create(*out)
	if err != nil {
		return err
	}
	err = WriteISO(f, "CIDATA", []isoFile{{"user-data", ud}, {"meta-data", md}, {"sekivm-cable", b}})
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	return err
}

// userData returns user-data (JSON, which is valid YAML, after the #cloud-config line) and
// meta-data. A new instance-id per seed: cloud-init runs again for a new seed on the same disk.
func userData(vm, addr, mac string, mtu int) ([]byte, []byte) {
	env := fmt.Sprintf("VM=%s\nADDR=%s\nMAC=%s\nMTU=%d\n", vm, addr, mac, mtu)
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
