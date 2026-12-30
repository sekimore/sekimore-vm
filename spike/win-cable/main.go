// sekivm-cable: the Windows spike's "cable over vsock" (Issue #2) and its helpers, one binary
// for the host (Windows) and the guests (Linux). Standard library only.
//
//	host:  relay, exec, connect, pull, measure, seed, summary, launch, onevm, folders, sparsecopy, filesize, mkvhdx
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
		"summary": cmdSummary, "launch": cmdLaunch, "pull": cmdPull, "onevm": cmdOnevm, "folders": cmdFolders,
		"sparsecopy": cmdSparseCopy, "filesize": cmdFileSize, "mkvhdx": cmdMkVhdx, "aptcache": cmdAptCache,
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
	fmt.Fprintln(os.Stderr, "usage: sekivm-cable relay|fwd|serve|exec|connect|pull|xfer|vsockscan|seed|measure|summary|launch|onevm|folders|sparsecopy|filesize|mkvhdx|aptcache [flags]")
	os.Exit(2)
}
