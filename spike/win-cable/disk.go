package main

import (
	"bytes"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
)

// Disk files for the onevm mode: a VM disk that is a sparse file on the host (zeros take no
// space), its allocated size (what TRIM would give back), and a dynamic VHDX (OpenVMM opens .vhdx
// through the kernel's VHD parser, the only Windows backend that may pass discard on).

// sparseBlock: zeros are skipped in units of NTFS's sparse allocation (64 KiB).
const sparseBlock = 64 << 10

// cmdSparseCopy: sparsecopy -size 40G <src> <dst> copies src into a new sparse dst, writing only
// the blocks that are not all zeros, then sets dst's length (at least src's).
func cmdSparseCopy(args []string) error {
	fs := flag.NewFlagSet("sparsecopy", flag.ExitOnError)
	size := fs.String("size", "", "the copy's length (e.g. 40G); default: the source's")
	fs.Parse(args)
	if fs.NArg() != 2 {
		return errors.New("usage: sparsecopy [-size N] <src> <dst>")
	}
	var n int64
	if *size != "" {
		v, err := parseSize(*size)
		if err != nil {
			return err
		}
		n = v
	}
	st, err := sparseCopy(fs.Arg(0), fs.Arg(1), n)
	if err != nil {
		return err
	}
	fmt.Printf("%d bytes, %d allocated\n", st.len, st.alloc)
	return nil
}

type fileSizes struct{ len, alloc int64 }

func sparseCopy(src, dst string, size int64) (fileSizes, error) {
	in, err := os.Open(src)
	if err != nil {
		return fileSizes{}, err
	}
	defer in.Close()
	tmp := dst + ".part"
	os.Remove(tmp)
	out, err := os.OpenFile(tmp, os.O_CREATE|os.O_EXCL|os.O_RDWR, 0o644)
	if err != nil {
		return fileSizes{}, err
	}
	fail := func(err error) (fileSizes, error) { out.Close(); os.Remove(tmp); return fileSizes{}, err }
	if err := setSparse(out); err != nil {
		return fail(fmt.Errorf("mark %s sparse: %w", tmp, err))
	}
	buf := make([]byte, 1<<20)
	zero := make([]byte, sparseBlock)
	var off int64
	for {
		k, rerr := io.ReadFull(in, buf)
		for i := 0; i < k; i += sparseBlock {
			b := buf[i:min(i+sparseBlock, k)]
			if !bytes.Equal(b, zero[:len(b)]) {
				if _, err := out.WriteAt(b, off+int64(i)); err != nil {
					return fail(err)
				}
			}
		}
		off += int64(k)
		if rerr == io.EOF || rerr == io.ErrUnexpectedEOF {
			break
		}
		if rerr != nil {
			return fail(rerr)
		}
	}
	if size < off {
		size = off
	}
	if err := out.Truncate(size); err != nil {
		return fail(err)
	}
	if err := out.Sync(); err != nil {
		return fail(err)
	}
	if err := out.Close(); err != nil {
		os.Remove(tmp)
		return fileSizes{}, err
	}
	if err := os.Rename(tmp, dst); err != nil {
		return fileSizes{}, err
	}
	return sizesOf(dst)
}

func sizesOf(p string) (fileSizes, error) {
	st, err := os.Stat(p)
	if err != nil {
		return fileSizes{}, err
	}
	a, err := allocatedSize(p)
	if err != nil {
		return fileSizes{}, err
	}
	return fileSizes{st.Size(), a}, nil
}

// cmdFileSize: filesize <file>...: "<path> <length> <allocated>" per file
func cmdFileSize(args []string) error {
	for _, p := range args {
		s, err := sizesOf(p)
		if err != nil {
			return err
		}
		fmt.Printf("%s %d %d\n", p, s.len, s.alloc)
	}
	return nil
}

// cmdMkVhdx: mkvhdx -size 8G <path>: a new dynamic VHDX (Windows: virtdisk.dll, no admin needed
// to create one; whether OpenVMM can then open it without admin is what the run finds out)
func cmdMkVhdx(args []string) error {
	fs := flag.NewFlagSet("mkvhdx", flag.ExitOnError)
	size := fs.String("size", "8G", "virtual size")
	fs.Parse(args)
	if fs.NArg() != 1 {
		return errors.New("usage: mkvhdx [-size 8G] <path.vhdx>")
	}
	n, err := parseSize(*size)
	if err != nil {
		return err
	}
	return createVhdx(fs.Arg(0), n)
}

// parseSize: 123, 64K, 512M, 40G, 1T (binary units)
func parseSize(s string) (int64, error) {
	if s == "" {
		return 0, errors.New("empty size")
	}
	mul := int64(1)
	switch s[len(s)-1] {
	case 'K', 'k':
		mul = 1 << 10
	case 'M', 'm':
		mul = 1 << 20
	case 'G', 'g':
		mul = 1 << 30
	case 'T', 't':
		mul = 1 << 40
	}
	num := s
	if mul != 1 {
		num = s[:len(s)-1]
	}
	var v int64
	if _, err := fmt.Sscanf(num, "%d", &v); err != nil || v < 0 || fmt.Sprint(v) != num {
		return 0, fmt.Errorf("bad size %q", s)
	}
	return v * mul, nil
}

// virtdisk.h: VIRTUAL_STORAGE_TYPE {ULONG DeviceId; GUID VendorId} (20 bytes) and
// CREATE_VIRTUAL_DISK_PARAMETERS version 2; the union starts at offset 8 (it holds 8-byte fields)
type createVirtualDiskParamsV2 struct {
	Version        uint32
	_              uint32
	UniqueID       [16]byte
	MaximumSize    uint64
	BlockSize      uint32
	SectorSize     uint32
	PhysSectorSize uint32
	_              uint32
	ParentPath     *uint16
	SourcePath     *uint16
	OpenFlags      uint32
	ParentType     [20]byte
	SourceType     [20]byte
	ResiliencyGUID [16]byte
	_              [256]byte // room for the union's later versions
}

