package main

import (
	"bufio"
	"context"
	"encoding/binary"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"time"
)

// The control channel: the host runs commands in a guest, over vsock (no NIC needed, no sshd).
// The guest's "serve" listens on vsock port 1025. The host connects to OpenVMM's socket <base>
// and asks for that port with OpenVMM's hybrid-vsock handshake ("CONNECT 1025\n" -> "OK ...\n").
// Only the host can reach a guest's vsock listener; the other VM cannot.
//
// Request:  u32 timeout (s) | u32 len | command (run with sh -c)
// Response: records 'o' | u32 len | bytes (stdout and stderr, merged), then 'x' | u32 4 | i32 exit code

const ctlMaxCmd = 64 * 1024

func cmdServe(args []string) error {
	fs := flag.NewFlagSet("serve", flag.ExitOnError)
	listen := fs.String("listen", "vsock:1025", "vsock:<port> or unix:<path>")
	hybrid := fs.Bool("hybrid", false, "answer OpenVMM's CONNECT handshake (tests, where a unix socket stands in for <base>)")
	fs.Parse(args)
	lg := log.New(os.Stderr, "serve: ", log.LstdFlags)
	l, err := listenEndpoint(*listen)
	if err != nil {
		return err
	}
	lg.Printf("listening on %s", *listen)
	for {
		c, err := l.Accept()
		if err != nil {
			lg.Printf("accept: %v", err)
			time.Sleep(100 * time.Millisecond)
			continue
		}
		go serveOne(c, *hybrid, lg)
	}
}

func serveOne(c io.ReadWriteCloser, hybrid bool, lg *log.Logger) {
	defer c.Close()
	br := bufio.NewReader(c)
	if hybrid {
		line, err := br.ReadString('\n')
		if err != nil || !strings.HasPrefix(strings.ToUpper(line), "CONNECT ") {
			return
		}
		fmt.Fprintf(c, "OK %s\n", strings.TrimSpace(line[8:]))
	}
	var h [8]byte
	if _, err := io.ReadFull(br, h[:]); err != nil {
		return
	}
	tmo := binary.BigEndian.Uint32(h[:4])
	n := binary.BigEndian.Uint32(h[4:])
	if n > ctlMaxCmd {
		return
	}
	cmdb := make([]byte, n)
	if _, err := io.ReadFull(br, cmdb); err != nil {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(tmo)*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "sh", "-c", string(cmdb))
	cmd.WaitDelay = 2 * time.Second // a background child holding the pipe does not hang us
	w := &recWriter{w: c}
	cmd.Stdout, cmd.Stderr = w, w
	err := cmd.Run()
	code := 0
	var ee *exec.ExitError
	if errors.As(err, &ee) {
		code = ee.ExitCode()
		if code < 0 {
			code = 124 // killed: the timeout
		}
	} else if err != nil {
		w.Write([]byte("serve: " + err.Error() + "\n"))
		code = 127
	}
	var x [9]byte
	x[0] = 'x'
	binary.BigEndian.PutUint32(x[1:5], 4)
	binary.BigEndian.PutUint32(x[5:], uint32(int32(code)))
	w.mu.Lock()
	c.Write(x[:])
	w.mu.Unlock()
}

type recWriter struct {
	mu sync.Mutex
	w  io.Writer
}

func (r *recWriter) Write(p []byte) (int, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	var h [5]byte
	h[0] = 'o'
	binary.BigEndian.PutUint32(h[1:], uint32(len(p)))
	if _, err := r.w.Write(append(h[:], p...)); err != nil {
		return 0, err
	}
	return len(p), nil
}

// hybridDial connects to OpenVMM's vsock socket base and opens a stream to the guest's port.
func hybridDial(base string, port int, timeout time.Duration) (net.Conn, *bufio.Reader, error) {
	c, err := net.DialTimeout("unix", base, timeout)
	if err != nil {
		return nil, nil, err
	}
	c.SetDeadline(time.Now().Add(timeout))
	if _, err := fmt.Fprintf(c, "CONNECT %d\n", port); err != nil {
		c.Close()
		return nil, nil, err
	}
	br := bufio.NewReader(c)
	line, err := br.ReadString('\n')
	if err != nil {
		c.Close()
		return nil, nil, fmt.Errorf("vsock port %d: no OK (%v)", port, err)
	}
	if !strings.HasPrefix(line, "OK ") {
		c.Close()
		return nil, nil, fmt.Errorf("vsock port %d: %q", port, strings.TrimSpace(line))
	}
	c.SetDeadline(time.Time{})
	return c, br, nil
}

// Exec runs cmd in the guest behind base:port and returns its merged output and exit code.
func Exec(base string, port int, cmd string, timeout time.Duration) (string, int, error) {
	var out strings.Builder
	code, err := ExecTo(base, port, cmd, timeout, &out)
	return out.String(), code, err
}

// ExecTo runs cmd in the guest and copies its output (stdout and stderr, byte for byte) to w.
func ExecTo(base string, port int, cmd string, timeout time.Duration, w io.Writer) (int, error) {
	c, br, err := hybridDial(base, port, 5*time.Second)
	if err != nil {
		return -1, err
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(timeout + 10*time.Second))
	var h [8]byte
	binary.BigEndian.PutUint32(h[:4], uint32(timeout/time.Second))
	binary.BigEndian.PutUint32(h[4:], uint32(len(cmd)))
	if _, err := c.Write(append(h[:], cmd...)); err != nil {
		return -1, err
	}
	for {
		var rh [5]byte
		if _, err := io.ReadFull(br, rh[:]); err != nil {
			return -1, fmt.Errorf("control stream: %w", err)
		}
		n := binary.BigEndian.Uint32(rh[1:])
		if n > 16<<20 {
			return -1, fmt.Errorf("control stream: record of %d bytes", n)
		}
		b := make([]byte, n)
		if _, err := io.ReadFull(br, b); err != nil {
			return -1, fmt.Errorf("control stream: %w", err)
		}
		switch rh[0] {
		case 'o':
			if _, err := w.Write(b); err != nil {
				return -1, err
			}
		case 'x':
			if n != 4 {
				return -1, errors.New("control stream: bad exit record")
			}
			return int(int32(binary.BigEndian.Uint32(b))), nil
		default:
			return -1, fmt.Errorf("control stream: record type %q", rh[0])
		}
	}
}

// cmdPull writes a guest command's output to a file (binary safe): pull -sock S -out F -- cat /boot/vmlinuz
func cmdPull(args []string) error {
	fs := flag.NewFlagSet("pull", flag.ExitOnError)
	base := fs.String("sock", "", "OpenVMM's --virtio-vsock-path socket of the VM")
	port := fs.Int("port", 1025, "the guest's serve port")
	out := fs.String("out", "", "file to write")
	tmo := fs.Int("timeout", 120, "seconds")
	fs.Parse(args)
	if *base == "" || *out == "" || fs.NArg() == 0 {
		return errors.New("usage: pull -sock <base> -out <file> -- <command>")
	}
	return pullTo(*base, *port, strings.Join(fs.Args(), " "), *out, time.Duration(*tmo)*time.Second)
}

func pullTo(base string, port int, cmd, out string, tmo time.Duration) error {
	f, err := os.Create(out + ".part")
	if err != nil {
		return err
	}
	code, err := ExecTo(base, port, cmd, tmo, f)
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil && code != 0 {
		err = fmt.Errorf("pull: %q exited with %d", cmd, code)
	}
	if err != nil {
		os.Remove(out + ".part")
		return err
	}
	return os.Rename(out+".part", out)
}

func cmdExec(args []string) error {
	fs := flag.NewFlagSet("exec", flag.ExitOnError)
	base := fs.String("sock", "", "OpenVMM's --virtio-vsock-path socket of the VM")
	port := fs.Int("port", 1025, "the guest's serve port")
	tmo := fs.Int("timeout", 60, "seconds")
	fs.Parse(args)
	if *base == "" || fs.NArg() == 0 {
		return errors.New("usage: exec -sock <base> [-port 1025] [-timeout s] -- <command>")
	}
	out, code, err := Exec(*base, *port, strings.Join(fs.Args(), " "), time.Duration(*tmo)*time.Second)
	os.Stdout.WriteString(out)
	if err != nil {
		return err
	}
	os.Exit(code)
	return nil
}

// cmdConnect is a stdio bridge to a guest port (an ssh ProxyCommand, or a manual check).
func cmdConnect(args []string) error {
	if len(args) != 2 {
		return errors.New("usage: connect <base> <port>")
	}
	port, err := strconv.Atoi(args[1])
	if err != nil {
		return err
	}
	c, br, err := hybridDial(args[0], port, 5*time.Second)
	if err != nil {
		return err
	}
	go func() { io.Copy(c, os.Stdin); c.(*net.UnixConn).CloseWrite() }()
	_, err = io.Copy(os.Stdout, br)
	return err
}
