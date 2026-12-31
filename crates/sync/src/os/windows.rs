//! The NT calls take a directory handle and a name relative to it, which Win32's do not. They
//! also take names Win32 would change or refuse (long paths), and never follow a reparse point
//! when asked to open it.

use std::fs::File;
use std::io;
use std::mem::{offset_of, size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem as nt;
use windows_sys::Wdk::System::SystemServices::{
    FILE_FS_DEVICE_INFORMATION, FILE_FS_FULL_SIZE_INFORMATION,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_NO_MORE_FILES, HANDLE, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem as fs;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::{part, Entry, Kind, Meta};

/// No executable bit: the other side's is kept as it is.
pub const HAS_EXEC: bool = false;

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const SHARE: u32 = fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE;
const DIR_ACCESS: u32 =
    fs::FILE_LIST_DIRECTORY | fs::FILE_TRAVERSE | fs::FILE_READ_ATTRIBUTES | fs::SYNCHRONIZE;

#[derive(Debug)]
pub struct Dir(File);

fn kind(attributes: u32) -> Kind {
    if attributes & fs::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Kind::Link
    } else if attributes & fs::FILE_ATTRIBUTE_DEVICE != 0 {
        Kind::Other
    } else if attributes & fs::FILE_ATTRIBUTE_DIRECTORY != 0 {
        Kind::Dir
    } else {
        Kind::File
    }
}

/// Nanoseconds since 1970 from 100 ns since 1601.
fn unix_ns(t: i64) -> i64 {
    t.wrapping_sub(116_444_736_000_000_000).wrapping_mul(100)
}

fn info<T>(f: &File, class: fs::FILE_INFO_BY_HANDLE_CLASS) -> io::Result<T> {
    // SAFETY: T is the plain struct of this class, and the size given is its own.
    unsafe {
        let mut v: T = zeroed();
        let n = size_of::<T>() as u32;
        if fs::GetFileInformationByHandleEx(
            f.as_raw_handle() as HANDLE,
            class,
            (&raw mut v).cast(),
            n,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(v)
    }
}

fn by_handle(f: &File) -> io::Result<fs::BY_HANDLE_FILE_INFORMATION> {
    // SAFETY: a valid handle and a struct to fill.
    unsafe {
        let mut h = zeroed();
        if fs::GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut h) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(h)
    }
}

fn index(h: &fs::BY_HANDLE_FILE_INFORMATION) -> u64 {
    u64::from(h.nFileIndexHigh) << 32 | u64::from(h.nFileIndexLow)
}

/// What `path` leads to, by the number of its volume and its own: the same for every path, also
/// for one over a share of this machine.
pub fn number(path: &Path) -> io::Result<(u64, u64)> {
    // no access: enough for this, and nobody is kept from the folder
    let f = File::options()
        .access_mode(0)
        .share_mode(SHARE)
        .custom_flags(fs::FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let h = by_handle(&f)?;
    Ok((u64::from(h.dwVolumeSerialNumber), index(&h)))
}

fn meta(f: &File) -> io::Result<Meta> {
    let b: fs::FILE_BASIC_INFO = info(f, fs::FileBasicInfo)?;
    let s: fs::FILE_STANDARD_INFO = info(f, fs::FileStandardInfo)?;
    let h = by_handle(f)?;
    let kind = kind(b.FileAttributes);
    Ok(Meta {
        kind,
        size: if kind == Kind::File {
            s.EndOfFile as u64
        } else {
            0
        },
        mtime: unix_ns(b.LastWriteTime),
        ctime: unix_ns(b.ChangeTime),
        id: index(&h),
        dev: 0,
        mode: 0,
    })
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().collect()
}

fn nt_result(status: i32) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: a pure conversion.
    Err(io::Error::from_raw_os_error(
        unsafe { RtlNtStatusToDosError(status) } as i32,
    ))
}

impl Dir {
    pub fn open_path(path: &Path) -> io::Result<Dir> {
        // through std: it makes a verbatim path of a long one
        let path = path.canonicalize()?;
        let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a terminated path; the handle is owned from here on.
        let f = unsafe {
            let h = fs::CreateFileW(
                w.as_ptr(),
                DIR_ACCESS,
                SHARE,
                null(),
                fs::OPEN_EXISTING,
                fs::FILE_FLAG_BACKUP_SEMANTICS | fs::FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            );
            if h == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            File::from(OwnedHandle::from_raw_handle(h as _))
        };
        if meta(&f)?.kind != Kind::Dir {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(Dir(f))
    }

    fn open(&self, name: &str, access: u32, disposition: u32, options: u32) -> io::Result<File> {
        self.open_at(part(name)?, access, disposition, options)
    }

    fn open_at(&self, name: &str, access: u32, disposition: u32, options: u32) -> io::Result<File> {
        let mut w = wide(name);
        let bytes =
            u16::try_from(w.len() * 2).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: every pointer is to a local that outlives the call; the handle is owned after it.
        unsafe {
            let us = UNICODE_STRING {
                Length: bytes,
                MaximumLength: bytes,
                Buffer: w.as_mut_ptr(),
            };
            let oa = OBJECT_ATTRIBUTES {
                Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
                RootDirectory: self.0.as_raw_handle() as HANDLE,
                ObjectName: &us,
                Attributes: OBJ_CASE_INSENSITIVE as _,
                SecurityDescriptor: null(),
                SecurityQualityOfService: null(),
            };
            let mut h: HANDLE = null_mut();
            let mut io: IO_STATUS_BLOCK = zeroed();
            nt_result(nt::NtCreateFile(
                &mut h,
                access | fs::SYNCHRONIZE,
                &oa,
                &mut io,
                null(),
                fs::FILE_ATTRIBUTE_NORMAL,
                SHARE,
                disposition,
                options | nt::FILE_SYNCHRONOUS_IO_NONALERT | nt::FILE_OPEN_REPARSE_POINT,
                null(),
                0,
            ))?;
            Ok(File::from(OwnedHandle::from_raw_handle(h as _)))
        }
    }

    pub fn meta(&self) -> io::Result<Meta> {
        meta(&self.0)
    }

    pub fn try_clone(&self) -> io::Result<Dir> {
        Ok(Dir(self.0.try_clone()?))
    }

    pub fn open_dir(&self, name: &str) -> io::Result<Dir> {
        let f = self.open(name, DIR_ACCESS, nt::FILE_OPEN, nt::FILE_DIRECTORY_FILE)?;
        if meta(&f)?.kind != Kind::Dir {
            return Err(io::Error::other("a link, not a directory"));
        }
        Ok(Dir(f))
    }

    pub fn create_dir(&self, name: &str) -> io::Result<()> {
        self.open(name, DIR_ACCESS, nt::FILE_CREATE, nt::FILE_DIRECTORY_FILE)
            .map(drop)
    }

    pub fn list(&self) -> io::Result<Vec<Entry>> {
        const NAME: usize = offset_of!(fs::FILE_ID_BOTH_DIR_INFO, FileName);
        let mut out = Vec::new();
        let mut buf = vec![0u64; 8192];
        let mut class = fs::FileIdBothDirectoryRestartInfo;
        loop {
            // SAFETY: the buffer is aligned for the struct and its size is given.
            let ok = unsafe {
                fs::GetFileInformationByHandleEx(
                    self.0.as_raw_handle() as HANDLE,
                    class,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                )
            };
            if ok == 0 {
                let e = io::Error::last_os_error();
                return if e.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    Ok(out)
                } else {
                    Err(e)
                };
            }
            class = fs::FileIdBothDirectoryInfo;
            let mut at = 0;
            loop {
                // SAFETY: the kernel filled a chain of these structs, each followed by its name.
                let (e, name) = unsafe {
                    let p = buf.as_ptr().cast::<u8>().add(at);
                    let e = p.cast::<fs::FILE_ID_BOTH_DIR_INFO>().read_unaligned();
                    (
                        e,
                        std::slice::from_raw_parts(
                            p.add(NAME).cast::<u16>(),
                            e.FileNameLength as usize / 2,
                        ),
                    )
                };
                if name != [b'.' as u16] && name != [b'.' as u16; 2] {
                    let kind = kind(e.FileAttributes);
                    let meta = Meta {
                        kind,
                        size: if kind == Kind::File {
                            e.EndOfFile as u64
                        } else {
                            0
                        },
                        mtime: unix_ns(e.LastWriteTime),
                        ctime: unix_ns(e.ChangeTime),
                        id: e.FileId as u64,
                        dev: 0,
                        mode: 0,
                    };
                    let name = String::from_utf16(name).map_err(|_| String::from_utf16_lossy(name));
                    out.push(Entry {
                        name,
                        meta: Some(meta),
                    });
                }
                if e.NextEntryOffset == 0 {
                    break;
                }
                at += e.NextEntryOffset as usize;
            }
        }
    }

    pub fn stat(&self, name: &str) -> io::Result<Option<Meta>> {
        match self.open(name, fs::FILE_READ_ATTRIBUTES, nt::FILE_OPEN, 0) {
            Ok(f) => meta(&f).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn open_file(&self, name: &str) -> io::Result<(File, Meta)> {
        let f = self.open(
            name,
            fs::FILE_GENERIC_READ,
            nt::FILE_OPEN,
            nt::FILE_NON_DIRECTORY_FILE,
        )?;
        let m = meta(&f)?;
        if m.kind != Kind::File {
            return Err(io::Error::other("not a regular file"));
        }
        Ok((f, m))
    }

    pub fn file_meta(&self, f: &File) -> io::Result<Meta> {
        meta(f)
    }

    pub fn create_file(&self, name: &str, _exec: bool, _like: Option<u32>) -> io::Result<File> {
        self.open(
            name,
            fs::FILE_GENERIC_WRITE | fs::FILE_READ_ATTRIBUTES,
            nt::FILE_CREATE,
            nt::FILE_NON_DIRECTORY_FILE,
        )
    }

    pub fn rename_new(&self, from: &str, to_dir: &Dir, to: &str) -> io::Result<()> {
        const NAME: usize = offset_of!(nt::FILE_RENAME_INFORMATION, FileName);
        let f = self.open(
            from,
            fs::DELETE | fs::FILE_READ_ATTRIBUTES,
            nt::FILE_OPEN,
            0,
        )?;
        let w = wide(part(to)?);
        let len = NAME + w.len() * 2;
        let mut buf = vec![
            0u64;
            len.max(size_of::<nt::FILE_RENAME_INFORMATION>())
                .div_ceil(8)
        ];
        // SAFETY: the buffer is aligned, zeroed (so nothing is replaced) and as long as is said.
        unsafe {
            let p = buf.as_mut_ptr().cast::<nt::FILE_RENAME_INFORMATION>();
            (*p).RootDirectory = to_dir.0.as_raw_handle() as HANDLE;
            (*p).FileNameLength = (w.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                w.as_ptr(),
                p.cast::<u8>().add(NAME).cast::<u16>(),
                w.len(),
            );
            let mut io: IO_STATUS_BLOCK = zeroed();
            nt_result(nt::NtSetInformationFile(
                f.as_raw_handle() as HANDLE,
                &mut io,
                p.cast(),
                (buf.len() * 8) as u32,
                nt::FileRenameInformation,
            ))
        }
    }

    pub fn exchange(&self, _a: &str, _b: &str) -> io::Result<bool> {
        Ok(false)
    }

    fn remove(&self, name: &str, options: u32) -> io::Result<()> {
        let f = self.open(
            name,
            fs::DELETE | fs::FILE_READ_ATTRIBUTES,
            nt::FILE_OPEN,
            options,
        )?;
        let d = fs::FILE_DISPOSITION_INFO {
            DeleteFile: true as _,
        };
        // SAFETY: the struct of this class, with its size.
        let ok = unsafe {
            fs::SetFileInformationByHandle(
                f.as_raw_handle() as HANDLE,
                fs::FileDispositionInfo,
                (&raw const d).cast(),
                size_of::<fs::FILE_DISPOSITION_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn remove_file(&self, name: &str) -> io::Result<()> {
        self.remove(name, nt::FILE_NON_DIRECTORY_FILE)
    }

    pub fn remove_dir(&self, name: &str) -> io::Result<()> {
        self.remove(name, nt::FILE_DIRECTORY_FILE)
    }

    /// Flushing a directory takes the right to add files to it.
    pub fn sync(&self) -> io::Result<()> {
        // the empty name opens the directory of the handle once more
        self.open_at(
            "",
            fs::FILE_ADD_FILE | fs::FILE_READ_ATTRIBUTES,
            nt::FILE_OPEN,
            nt::FILE_DIRECTORY_FILE,
        )?
        .sync_all()
    }

    /// Not a drive of another computer.
    pub fn is_local(&self) -> bool {
        const REMOTE: u32 = 0x10; // FILE_REMOTE_DEVICE
                                  // SAFETY: a valid handle and a struct of the class to fill.
        unsafe {
            let mut v: FILE_FS_DEVICE_INFORMATION = zeroed();
            let mut io: IO_STATUS_BLOCK = zeroed();
            nt_result(nt::NtQueryVolumeInformationFile(
                self.0.as_raw_handle() as HANDLE,
                &mut io,
                (&raw mut v).cast(),
                size_of::<FILE_FS_DEVICE_INFORMATION>() as u32,
                nt::FileFsDeviceInformation,
            ))
            .is_ok_and(|()| v.Characteristics & REMOTE == 0)
        }
    }

    pub fn free_space(&self) -> io::Result<u64> {
        // SAFETY: a valid handle and a struct of the class to fill.
        unsafe {
            let mut v: FILE_FS_FULL_SIZE_INFORMATION = zeroed();
            let mut io: IO_STATUS_BLOCK = zeroed();
            nt_result(nt::NtQueryVolumeInformationFile(
                self.0.as_raw_handle() as HANDLE,
                &mut io,
                (&raw mut v).cast(),
                size_of::<FILE_FS_FULL_SIZE_INFORMATION>() as u32,
                nt::FileFsFullSizeInformation,
            ))?;
            Ok((v.CallerAvailableAllocationUnits as u64)
                .saturating_mul(u64::from(v.SectorsPerAllocationUnit))
                .saturating_mul(u64::from(v.BytesPerSector)))
        }
    }
}

pub fn sync_file(f: &File) -> io::Result<()> {
    f.sync_all()
}

pub fn sync_disk(_: &File) -> io::Result<()> {
    Ok(())
}

/// Whether nobody else has it. Until the file is closed.
#[allow(clippy::incompatible_msrv)] // the crate's older Rust version is Debian's, for the guest
pub fn try_lock(f: &File) -> io::Result<bool> {
    match f.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

#[allow(clippy::incompatible_msrv)] // as above
pub fn unlock(f: &File) -> io::Result<()> {
    f.unlock()
}
