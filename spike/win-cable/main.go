// sekivm-cable: the Windows spike's "cable over vsock" (Issue #2) and its helpers, one binary
// for the host (Windows) and the guests (Linux). Standard library only.
//
//	host:  relay, exec, connect, measure, seed, summary, launch, folders
//	guest: fwd, serve, xfer, vsockscan
package main

import (
	"fmt"
	"os"
)

func main() {
	if len(os.Args) < 2 {
		usage()
	}
	cmds := map[string]func([]string) error{
		"relay": cmdRelay, "fwd": cmdFwd, "serve": cmdServe, "exec": cmdExec, "connect": cmdConnect,
		"xfer": cmdXfer, "vsockscan": cmdVsockScan, "seed": cmdSeed, "measure": cmdMeasure,
		"summary": cmdSummary, "launch": cmdLaunch, "folders": cmdFolders,
	}
	f, ok := cmds[os.Args[1]]
	if !ok {
		usage()
	}
	if err := f(os.Args[2:]); err != nil {
		fmt.Fprintf(os.Stderr, "sekivm-cable %s: %v\n", os.Args[1], err)
		os.Exit(1)
	}
}

func usage() {
	fmt.Fprintln(os.Stderr, "usage: sekivm-cable relay|fwd|serve|exec|connect|xfer|vsockscan|seed|measure|summary|launch|folders [flags]")
	os.Exit(2)
}
