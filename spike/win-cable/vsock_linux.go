package main

import (
	"io"
	"os"
	"syscall"
	"time"
	"unsafe"
)

// AF_VSOCK with the standard library only (golang.org/x/sys is not vendored): a hand-built
// struct sockaddr_vm and raw connect/bind/accept4. syscall.Accept cannot be used: it closes
// the new fd when it does not know the address family.

const (
	afVsock        = 40
	vmaddrCIDAny   = 0xFFFFFFFF
	vmaddrCIDHost  = 2
	soVMConnectTmo = 6 // SO_VM_SOCKETS_CONNECT_TIMEOUT (old, struct timeval)
	solVsock       = 287
)

type sockaddrVM struct {
	Family    uint16
	Reserved1 uint16
	Port      uint32
	CID       uint32
	Flags     uint8
	Zero      [3]uint8
}

func vsockAddr(cid, port uint32) (unsafe.Pointer, uintptr) {
	sa := &sockaddrVM{Family: afVsock, Port: port, CID: cid}
	return unsafe.Pointer(sa), unsafe.Sizeof(*sa)
}

func vsockSocket() (int, error) {
	return syscall.Socket(afVsock, syscall.SOCK_STREAM|syscall.SOCK_CLOEXEC, 0)
}

// vsockDialTimeout connects to cid:port. ECONNRESET / ECONNREFUSED mean nothing listens there.
func vsockDialTimeout(cid, port uint32, timeout time.Duration) (io.ReadWriteCloser, error) {
	fd, err := vsockSocket()
	if err != nil {
		return nil, os.NewSyscallError("socket", err)
	}
	if timeout > 0 {
		tv := syscall.NsecToTimeval(timeout.Nanoseconds())
		syscall.Syscall6(syscall.SYS_SETSOCKOPT, uintptr(fd), solVsock, soVMConnectTmo,
			uintptr(unsafe.Pointer(&tv)), unsafe.Sizeof(tv), 0)
	}
	p, n := vsockAddr(cid, port)
	for {
		_, _, e := syscall.Syscall(syscall.SYS_CONNECT, uintptr(fd), uintptr(p), n)
		if e == syscall.EINTR {
			continue
		}
		if e != 0 {
			syscall.Close(fd)
			return nil, os.NewSyscallError("connect", e)
		}
		break
	}
	return pollable(fd), nil
}

func vsockDial(cid, port uint32) (io.ReadWriteCloser, error) {
	return vsockDialTimeout(cid, port, 0)
}

type vsockListener struct{ fd int }

func vsockListen(port uint32) (acceptor, error) {
	fd, err := vsockSocket()
	if err != nil {
		return nil, os.NewSyscallError("socket", err)
	}
	p, n := vsockAddr(vmaddrCIDAny, port)
	if _, _, e := syscall.Syscall(syscall.SYS_BIND, uintptr(fd), uintptr(p), n); e != 0 {
		syscall.Close(fd)
		return nil, os.NewSyscallError("bind", e)
	}
	if err := syscall.Listen(fd, 64); err != nil {
		syscall.Close(fd)
		return nil, os.NewSyscallError("listen", err)
	}
	return &vsockListener{fd}, nil
}

func (l *vsockListener) Accept() (io.ReadWriteCloser, error) {
	var sa sockaddrVM
	n := uint32(unsafe.Sizeof(sa))
	for {
		nfd, _, e := syscall.Syscall6(syscall.SYS_ACCEPT4, uintptr(l.fd), uintptr(unsafe.Pointer(&sa)),
			uintptr(unsafe.Pointer(&n)), syscall.SOCK_CLOEXEC, 0, 0)
		if e == syscall.EINTR || e == syscall.ECONNABORTED {
			continue
		}
		if e != 0 {
			return nil, os.NewSyscallError("accept4", e)
		}
		return pollable(int(nfd)), nil
	}
}

func (l *vsockListener) Close() error { return syscall.Close(l.fd) }

// pollable wraps a connected socket in an *os.File that uses the runtime poller (non-blocking fd),
// so that Close interrupts a blocked Read.
func pollable(fd int) *os.File {
	syscall.SetNonblock(fd, true)
	return os.NewFile(uintptr(fd), "vsock")
}
