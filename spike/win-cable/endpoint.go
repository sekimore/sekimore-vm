package main

import (
	"fmt"
	"io"
	"net"
	"strconv"
	"strings"
)

// Endpoints: "unix:<path>" (tests, and the host side), "vsock:<cid>:<port>" to dial and
// "vsock:<port>" to listen (guest side, Linux only).

type acceptor interface {
	Accept() (io.ReadWriteCloser, error)
	Close() error
}

type netAcceptor struct{ net.Listener }

func (a netAcceptor) Accept() (io.ReadWriteCloser, error) { return a.Listener.Accept() }

func dialEndpoint(spec string) (io.ReadWriteCloser, error) {
	kind, rest, ok := strings.Cut(spec, ":")
	if !ok {
		return nil, fmt.Errorf("endpoint %q: want unix:<path> or vsock:<cid>:<port>", spec)
	}
	switch kind {
	case "unix":
		return net.Dial("unix", rest)
	case "vsock":
		c, p, ok := strings.Cut(rest, ":")
		if !ok {
			return nil, fmt.Errorf("endpoint %q: want vsock:<cid>:<port>", spec)
		}
		cid, err1 := strconv.ParseUint(c, 10, 32)
		port, err2 := strconv.ParseUint(p, 10, 32)
		if err1 != nil || err2 != nil {
			return nil, fmt.Errorf("endpoint %q: bad cid or port", spec)
		}
		return vsockDial(uint32(cid), uint32(port))
	}
	return nil, fmt.Errorf("endpoint %q: unknown kind %q", spec, kind)
}

func listenEndpoint(spec string) (acceptor, error) {
	kind, rest, ok := strings.Cut(spec, ":")
	if !ok {
		return nil, fmt.Errorf("endpoint %q: want unix:<path> or vsock:<port>", spec)
	}
	switch kind {
	case "unix":
		l, err := listenUnix(rest)
		if err != nil {
			return nil, err
		}
		return netAcceptor{l}, nil
	case "vsock":
		port, err := strconv.ParseUint(rest, 10, 32)
		if err != nil {
			return nil, fmt.Errorf("endpoint %q: bad port", spec)
		}
		return vsockListen(uint32(port))
	}
	return nil, fmt.Errorf("endpoint %q: unknown kind %q", spec, kind)
}
