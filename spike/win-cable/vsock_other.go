//go:build !linux

package main

import (
	"errors"
	"io"
	"time"
)

var errNoVsock = errors.New("vsock is only implemented on Linux (the guest side)")

func vsockDialTimeout(cid, port uint32, timeout time.Duration) (io.ReadWriteCloser, error) {
	return nil, errNoVsock
}
func vsockDial(cid, port uint32) (io.ReadWriteCloser, error) { return nil, errNoVsock }
func vsockListen(port uint32) (acceptor, error)              { return nil, errNoVsock }
