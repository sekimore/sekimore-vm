//go:build !linux

package main

import "errors"

func cmdFwd(args []string) error { return errors.New("fwd runs in a Linux guest") }
