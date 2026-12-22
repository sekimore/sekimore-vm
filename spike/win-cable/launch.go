package main

import (
	"errors"
	"flag"
	"fmt"
	"os"
	"os/exec"
)

// launch runs a program with stdin held open and never written, stdout and stderr to files, and
// writes its pid to a file; it exits with the program's exit code. For openvmm.exe: its REPL reads
// stdin, and a stdin at EOF (an empty file, NUL) makes it quit the VM at once.
func cmdLaunch(args []string) error {
	code, err := runLaunch(args)
	if err != nil {
		return err
	}
	os.Exit(code)
	return nil
}

func runLaunch(args []string) (int, error) {
	fs := flag.NewFlagSet("launch", flag.ExitOnError)
	pidfile := fs.String("pidfile", "", "write the program's pid here")
	stdout := fs.String("stdout", "", "the program's stdout file")
	stderr := fs.String("stderr", "", "the program's stderr file")
	fs.Parse(args)
	if fs.NArg() == 0 || *stdout == "" || *stderr == "" {
		return -1, errors.New("usage: launch -stdout f -stderr f [-pidfile f] -- <program> [args]")
	}
	r, w, err := os.Pipe()
	if err != nil {
		return -1, err
	}
	defer w.Close() // held open until the program exits
	o, err := os.Create(*stdout)
	if err != nil {
		return -1, err
	}
	defer o.Close()
	e, err := os.Create(*stderr)
	if err != nil {
		return -1, err
	}
	defer e.Close()
	cmd := exec.Command(fs.Arg(0), fs.Args()[1:]...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = r, o, e
	if err := cmd.Start(); err != nil {
		return -1, err
	}
	r.Close()
	if *pidfile != "" {
		// written whole, then renamed: the reader polls for the file and must not see it half-written
		err := os.WriteFile(*pidfile+".tmp", []byte(fmt.Sprintf("%d\n", cmd.Process.Pid)), 0o644)
		if err == nil {
			err = os.Rename(*pidfile+".tmp", *pidfile)
		}
		if err != nil {
			cmd.Process.Kill()
			return -1, err
		}
	}
	err = cmd.Wait()
	var ee *exec.ExitError
	if errors.As(err, &ee) {
		return ee.ExitCode(), nil
	}
	if err != nil {
		return -1, err
	}
	return 0, nil
}
