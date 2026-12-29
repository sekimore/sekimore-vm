package main

import (
	"fmt"
	"os"
	"os/exec"
	"syscall"
	"unsafe"
)

const (
	iffTap    = 0x0002
	iffNoPI   = 0x1000
	tunSetIff = 0x400454ca
)

// openTap creates (or attaches to) the TAP device name: raw Ethernet frames, one per read/write.
func openTap(name string) (*os.File, error) {
	fd, err := syscall.Open("/dev/net/tun", syscall.O_RDWR|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, fmt.Errorf("open /dev/net/tun: %w", err)
	}
	var ifr [40]byte
	if len(name) >= 16 {
		syscall.Close(fd)
		return nil, fmt.Errorf("tap name %q too long", name)
	}
	copy(ifr[:], name)
	*(*uint16)(unsafe.Pointer(&ifr[16])) = iffTap | iffNoPI
	if _, _, e := syscall.Syscall(syscall.SYS_IOCTL, uintptr(fd), tunSetIff, uintptr(unsafe.Pointer(&ifr[0]))); e != 0 {
		syscall.Close(fd)
		return nil, fmt.Errorf("TUNSETIFF %s: %w", name, e)
	}
	syscall.SetNonblock(fd, true)
	return os.NewFile(uintptr(fd), "/dev/net/tun"), nil
}

// configureLink sets the MAC, MTU and address and brings the link up (iproute2).
func configureLink(dev, mac, addr string, mtu int) error {
	steps := [][]string{{"link", "set", "dev", dev, "mtu", fmt.Sprint(mtu)}}
	if mac != "" {
		steps = append(steps, []string{"link", "set", "dev", dev, "address", mac})
	}
	if addr != "" {
		steps = append(steps, []string{"addr", "replace", addr, "dev", dev})
	}
	steps = append(steps, []string{"link", "set", "dev", dev, "up"})
	for _, s := range steps {
		if out, err := exec.Command("ip", s...).CombinedOutput(); err != nil {
			return fmt.Errorf("ip %v: %v: %s", s, err, out)
		}
	}
	return nil
}
