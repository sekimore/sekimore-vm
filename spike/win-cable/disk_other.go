//go:build !windows

package main

import (
	"errors"
	"os"
	"syscall"
)

// setSparse: nothing to do; a Linux file is sparse wherever nothing was written.
func setSparse(*os.File) error { return nil }

func allocatedSize(p string) (int64, error) {
	var st syscall.Stat_t
	if err := syscall.Stat(p, &st); err != nil {
		return 0, err
	}
	return st.Blocks * 512, nil
}

func createVhdx(string, int64) error { return errors.New("mkvhdx: Windows only") }

// isSparse: Linux has no sparse flag; any file may have holes
func isSparse(string) (bool, error) { return false, errors.New("the sparse flag is NTFS's") }
