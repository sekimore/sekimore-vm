package main

import (
	"encoding/binary"
	"fmt"
	"io"
	"sort"
	"strings"
)

// A minimal ISO 9660 image: one root directory, plain files, no Rock Ridge or Joliet. Linux mounts
// it with map=normal (the default), which lowercases names and drops ";1", so "USER-DATA;1" is
// read as user-data. Enough for a cloud-init NoCloud seed (volume label CIDATA), and Windows has
// no hdiutil or genisoimage.

const sector = 2048

type isoFile struct {
	Name string // as the guest sees it: lowercase, no version
	Data []byte
}

func bothU32(b []byte, v uint32) {
	binary.LittleEndian.PutUint32(b, v)
	binary.BigEndian.PutUint32(b[4:], v)
}
func bothU16(b []byte, v uint16) {
	binary.LittleEndian.PutUint16(b, v)
	binary.BigEndian.PutUint16(b[2:], v)
}

func dirRecord(name []byte, extent, size uint32, dir bool) []byte {
	n := 33 + len(name)
	if n%2 == 1 {
		n++
	}
	r := make([]byte, n)
	r[0] = byte(n)
	bothU32(r[2:], extent)
	bothU32(r[10:], size)
	copy(r[18:25], []byte{126, 1, 1, 0, 0, 0, 0}) // 2026-01-01 00:00:00 UTC
	if dir {
		r[25] = 2
	}
	bothU16(r[28:], 1)
	r[32] = byte(len(name))
	copy(r[33:], name)
	return r
}

func padSpaces(b []byte, s string) {
	for i := range b {
		b[i] = ' '
	}
	copy(b, s)
}

// WriteISO writes an ISO 9660 image with the given volume label and files.
func WriteISO(w io.Writer, label string, files []isoFile) error {
	files = append([]isoFile(nil), files...)
	for i := range files {
		files[i].Name = strings.ToUpper(files[i].Name) + ";1"
		if len(files[i].Name) > 200 {
			return fmt.Errorf("iso: name too long: %s", files[i].Name)
		}
	}
	sort.Slice(files, func(i, j int) bool { return files[i].Name < files[j].Name })
	// layout: 16 system area, 16 PVD, 17 terminator, 18 L path table, 19 M path table, 20 root dir
	const rootLBA = 20
	recs := [][]byte{nil, nil}
	next := uint32(rootLBA + 1)
	extents := make([]uint32, len(files))
	for i, f := range files {
		extents[i] = next
		next += uint32((len(f.Data) + sector - 1) / sector)
		if len(f.Data) == 0 {
			next++
		}
	}
	rootSize := uint32(0)
	recs[0] = dirRecord([]byte{0}, rootLBA, sector, true)
	recs[1] = dirRecord([]byte{1}, rootLBA, sector, true)
	for i, f := range files {
		recs = append(recs, dirRecord([]byte(f.Name), extents[i], uint32(len(f.Data)), false))
	}
	for _, r := range recs {
		rootSize += uint32(len(r))
	}
	if rootSize > sector {
		return fmt.Errorf("iso: too many files for one directory sector")
	}
	total := next

	img := make([]byte, (rootLBA+1)*sector)
	pvd := img[16*sector : 17*sector]
	pvd[0] = 1
	copy(pvd[1:6], "CD001")
	pvd[6] = 1
	padSpaces(pvd[8:40], "")
	padSpaces(pvd[40:72], strings.ToUpper(label))
	bothU32(pvd[80:], total)
	bothU16(pvd[120:], 1)
	bothU16(pvd[124:], 1)
	bothU16(pvd[128:], sector)
	bothU32(pvd[132:], 10) // path table size
	binary.LittleEndian.PutUint32(pvd[140:], 18)
	binary.BigEndian.PutUint32(pvd[148:], 19)
	copy(pvd[156:190], dirRecord([]byte{0}, rootLBA, sector, true))
	padSpaces(pvd[190:813], "")
	for _, off := range []int{813, 830, 847, 864} { // creation, modification, expiration, effective
		copy(pvd[off:off+16], "0000000000000000")
	}
	copy(pvd[813:829], "2026010100000000")
	copy(pvd[830:846], "2026010100000000")
	pvd[881] = 1
	term := img[17*sector : 18*sector]
	term[0] = 255
	copy(term[1:6], "CD001")
	term[6] = 1
	// path tables: the root only (10 bytes)
	lpt := img[18*sector:]
	lpt[0] = 1
	binary.LittleEndian.PutUint32(lpt[2:], rootLBA)
	binary.LittleEndian.PutUint16(lpt[6:], 1)
	mpt := img[19*sector:]
	mpt[0] = 1
	binary.BigEndian.PutUint32(mpt[2:], rootLBA)
	binary.BigEndian.PutUint16(mpt[6:], 1)
	root := img[rootLBA*sector:]
	off := 0
	for _, r := range recs {
		copy(root[off:], r)
		off += len(r)
	}
	if _, err := w.Write(img); err != nil {
		return err
	}
	for _, f := range files {
		n := len(f.Data)
		pad := (sector - n%sector) % sector
		if n == 0 {
			pad = sector
		}
		if _, err := w.Write(f.Data); err != nil {
			return err
		}
		if _, err := w.Write(make([]byte, pad)); err != nil {
			return err
		}
	}
	return nil
}
