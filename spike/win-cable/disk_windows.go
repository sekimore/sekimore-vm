package main

import (
	"fmt"
	"os"
	"syscall"
	"unsafe"
)

const fsctlSetSparse = 0x000900c4

func setSparse(f *os.File) error {
	var ret uint32
	return syscall.DeviceIoControl(syscall.Handle(f.Fd()), fsctlSetSparse, nil, 0, nil, 0, &ret, nil)
}

var (
	kernel32                   = syscall.NewLazyDLL("kernel32.dll")
	procGetCompressedFileSizeW = kernel32.NewProc("GetCompressedFileSizeW")
	virtdisk                   = syscall.NewLazyDLL("virtdisk.dll")
	procCreateVirtualDisk      = virtdisk.NewProc("CreateVirtualDisk")
)

// allocatedSize: the clusters a file holds on the volume (a sparse file's holes do not count)
func allocatedSize(p string) (int64, error) {
	u, err := syscall.UTF16PtrFromString(p)
	if err != nil {
		return 0, err
	}
	var high uint32
	low, _, e := procGetCompressedFileSizeW.Call(uintptr(unsafe.Pointer(u)), uintptr(unsafe.Pointer(&high)))
	if uint32(low) == 0xFFFFFFFF && e != syscall.Errno(0) {
		return 0, fmt.Errorf("GetCompressedFileSizeW %s: %w", p, e)
	}
	return int64(high)<<32 | int64(uint32(low)), nil
}

// isSparse: the file has NTFS's sparse attribute (FILE_ATTRIBUTE_SPARSE_FILE); without it a
// punched range (FSCTL_SET_ZERO_DATA) is written as zeros and frees nothing
func isSparse(p string) (bool, error) {
	u, err := syscall.UTF16PtrFromString(p)
	if err != nil {
		return false, err
	}
	a, err := syscall.GetFileAttributes(u)
	if err != nil {
		return false, err
	}
	return a&0x200 != 0, nil
}

func createVhdx(p string, size int64) error {
	if err := procCreateVirtualDisk.Find(); err != nil {
		return err
	}
	var vst [20]byte
	vst[0] = 3 // VIRTUAL_STORAGE_TYPE_DEVICE_VHDX
	// VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT {EC984AEC-A0F9-47E9-901F-71415A66345B}
	copy(vst[4:], []byte{0xEC, 0x4A, 0x98, 0xEC, 0xF9, 0xA0, 0xE9, 0x47, 0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66, 0x34, 0x5B})
	path, err := syscall.UTF16PtrFromString(p)
	if err != nil {
		return err
	}
	prm := createVirtualDiskParamsV2{Version: 2, MaximumSize: uint64(size)}
	var h syscall.Handle
	r, _, _ := procCreateVirtualDisk.Call(uintptr(unsafe.Pointer(&vst[0])), uintptr(unsafe.Pointer(path)),
		0 /* VIRTUAL_DISK_ACCESS_NONE */, 0, 0 /* CREATE_VIRTUAL_DISK_FLAG_NONE */, 0,
		uintptr(unsafe.Pointer(&prm)), 0, uintptr(unsafe.Pointer(&h)))
	if r != 0 {
		return fmt.Errorf("CreateVirtualDisk %s: %w", p, syscall.Errno(r))
	}
	return syscall.CloseHandle(h)
}
