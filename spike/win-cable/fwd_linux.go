package main

import (
	"flag"
	"fmt"
	"io"
	"log"
	"os"
	"sync"
)

// The forwarder in the guest: a TAP device <-> one stream to the host relay (vsock port 1024 to
// the host, CID 2; a unix socket in the tests). The loops are in fwdloop.go.

func cmdFwd(args []string) error {
	fs := flag.NewFlagSet("fwd", flag.ExitOnError)
	connect := fs.String("connect", "vsock:2:1024", "the relay: vsock:<cid>:<port> or unix:<path>")
	dev := fs.String("dev", "cable0", "TAP device name")
	mac := fs.String("mac", "", "MAC address of the TAP device")
	addr := fs.String("addr", "", "address/prefix for the TAP device")
	mtu := fs.Int("mtu", 1500, "MTU")
	state := fs.String("state", "", "write connected/disconnected and counters here")
	fs.Parse(args)
	if *mtu < 68 || *mtu > MaxFrame-14 {
		return fmt.Errorf("fwd: mtu %d out of range", *mtu)
	}
	lg := log.New(os.Stderr, "fwd: ", log.LstdFlags|log.Lmicroseconds)
	tap, err := openTap(*dev)
	if err != nil {
		return err
	}
	if err := configureLink(*dev, *mac, *addr, *mtu); err != nil {
		return err
	}
	st := &fwdState{}
	var smu sync.Mutex // the per-second writer and the loops' writes
	writeState := func(s string) {
		if *state == "" {
			return
		}
		smu.Lock()
		defer smu.Unlock()
		os.WriteFile(*state+".tmp", []byte(st.line(s)), 0o644)
		os.Rename(*state+".tmp", *state)
	}
	writeState("disconnected")
	err = runFwd(tap, func() (io.ReadWriteCloser, error) { return dialEndpoint(*connect) }, st, lg, writeState)
	lg.Fatalf("%v", err)
	return err
}
