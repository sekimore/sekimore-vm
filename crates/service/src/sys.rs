//! What std lacks: a folder only the user can open, the job object that takes the VMs down with
//! the daemon, and starting the daemon detached from the caller's console.

use std::io;
use std::path::Path;
use std::process::{Child, Command};

/// Creates `dir` (and its parents) and leaves it open to the current user only: on Windows a
/// protected DACL with one entry, the user's SID with full access, inherited by everything
/// created inside; on Unix mode 0700.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    restrict(dir)
}

/// No picture of this process is written when it crashes: it can have a person's token. On Unix
/// neither of the VMs' processes it starts; on Linux no other process of the user reads its memory
/// then, either. On Windows a report of the crash is without the heap. There a full dump is written
/// only where an administrator set that up.
pub fn no_core_dumps() -> io::Result<()> {
    #[cfg(unix)]
    {
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: a struct that lives during the call.
        if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) } != 0 {
            return Err(io::Error::last_os_error());
        }
        #[cfg(target_os = "linux")]
        // SAFETY: a call with constants. A program that takes the dumps gets none either.
        if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ErrorReporting::{
            WerSetFlags, WER_FAULT_REPORTING_FLAG_NOHEAP,
        };
        // SAFETY: a call with a constant.
        let r = unsafe { WerSetFlags(WER_FAULT_REPORTING_FLAG_NOHEAP) };
        if r < 0 {
            return Err(io::Error::other(format!("WerSetFlags: {r:#x}")));
        }
    }
    Ok(())
}

/// Lets this process, and those it starts, have more open files than the 256 of macOS or the 1024
/// of most Linux systems: every program in a zone holds some for as long as it runs, and a synced
/// folder up to a hundred while files go. Never more than the system lets the user have.
#[cfg(unix)]
pub fn more_open_files() -> io::Result<()> {
    // the most that macOS takes on every version (its OPEN_MAX)
    const ENOUGH: libc::rlim_t = 10240;
    let mut l = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: a struct that lives during the call.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let to = l.rlim_max.min(ENOUGH);
    if l.rlim_cur < to {
        l.rlim_cur = to;
        // SAFETY: a struct that lives during the call.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &l) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Windows has no such limit.
#[cfg(windows)]
pub fn more_open_files() -> io::Result<()> {
    Ok(())
}

/// Drops what was typed on the terminal and not read yet: a question is answered by what is typed
/// after it. An error when stdin is not a terminal.
pub fn drop_typed() -> io::Result<()> {
    #[cfg(unix)]
    {
        // SAFETY: a call on our own stdin with a constant.
        if unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{
            FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE,
        };
        // SAFETY: the handle is this process's own stdin; a bad one is an error of the call.
        if unsafe { FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE)) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// `p`, or the nearest folder above it that is there.
fn existing(p: &Path) -> &Path {
    p.ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.exists())
        .unwrap_or(Path::new("."))
}

/// This computer's memory, CPUs and the disk `on` is on.
pub fn computer(on: &Path) -> io::Result<crate::sizes::Computer> {
    Ok(crate::sizes::Computer {
        // what is installed: the system's own figure lacks what the firmware took
        memory: memory()?.div_ceil(1 << 30) * 1024,
        cpus: std::thread::available_parallelism()?.get() as u32,
        disk: space(existing(on))?.0 >> 20,
        free: free_mib(on)?,
    })
}

/// What this user can still write on the disk `on` is on, in MiB.
pub fn free_mib(on: &Path) -> io::Result<u64> {
    Ok(space(existing(on))?.1 >> 20)
}

/// What a sparse file takes on the disk, in MiB.
pub fn allocated_mib(file: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(std::fs::metadata(file)?.blocks() / 2048)
    }
    #[cfg(windows)]
    win::allocated(file).map(|b| b >> 20)
}

/// Holes in `f` take no space. Unix file systems do that by themselves.
pub fn make_sparse(f: &std::fs::File) -> io::Result<()> {
    #[cfg(windows)]
    win::make_sparse(f)?;
    let _ = f;
    Ok(())
}

#[cfg(unix)]
fn memory() -> io::Result<u64> {
    // SAFETY: two calls with constants.
    let (n, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    if n <= 0 || size <= 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n as u64 * size as u64)
}

#[cfg(windows)]
fn memory() -> io::Result<u64> {
    win::memory()
}

/// The size of the file system and what is free for this user, in bytes.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // the fields' types differ between Linux and macOS
fn space(dir: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let p = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a C string and room for the answer, which is read only when the call succeeded.
    let s = unsafe {
        if libc::statvfs(p.as_ptr(), s.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        s.assume_init()
    };
    let unit = s.f_frsize as u64;
    Ok((s.f_blocks as u64 * unit, s.f_bavail as u64 * unit))
}

#[cfg(windows)]
fn space(dir: &Path) -> io::Result<(u64, u64)> {
    win::space(dir)
}

#[cfg(unix)]
fn restrict(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(windows)]
fn restrict(dir: &Path) -> io::Result<()> {
    win::restrict(dir)
}

/// Puts this process in a job object that kills every process in it when its last handle
/// closes. Children (openvmm.exe and its worker) inherit the job, so they end with the
/// daemon even when it is killed. The handle is never closed: it closes when the process ends.
#[cfg(windows)]
pub fn join_kill_on_close_job() -> io::Result<()> {
    win::join_kill_on_close_job()
}

/// Unix has no job objects: there each VMM process runs under a guard that ends it when the
/// daemon dies (`sekimore_vm_vmm::guard`).
#[cfg(not(windows))]
pub fn join_kill_on_close_job() -> io::Result<()> {
    Ok(())
}

/// Starts `cmd` detached from the caller: no console window and no Ctrl-C from the caller's
/// console on Windows, its own process group on Unix. On Windows it also leaves the caller's job
/// when that job allows it, so closing a terminal that kills its job does not take the daemon.
pub fn spawn_detached(cmd: &mut Command) -> io::Result<Child> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        // std starts children with handle inheritance on: without this the daemon would inherit
        // the caller's stdout and stderr (a pipe when a script captures the CLI's output) and
        // keep the reader waiting for an EOF until the daemon exits
        win::stop_inheriting_std_handles();
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            // the caller's job does not allow breakaway: stay in it
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
                cmd.spawn()
            }
            r => r,
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        cmd.spawn()
    }
}

#[cfg(windows)]
mod win {
    /// The size of the file system and what is free for this user, in bytes.
    pub fn space(dir: &Path) -> io::Result<(u64, u64)> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let (mut free, mut total) = (0u64, 0u64);
        // SAFETY: a wide C string and two out-parameters of ours.
        if unsafe {
            GetDiskFreeSpaceExW(
                wide(dir.as_os_str()).as_ptr(),
                &mut free,
                &mut total,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((total, free))
    }

    pub fn memory() -> io::Result<u64> {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: a plain structure of numbers, its length set as the call wants it.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut m) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(m.ullTotalPhys)
        }
    }

    pub fn allocated(file: &Path) -> io::Result<u64> {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError, NO_ERROR};
        use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};
        let mut high = 0u32;
        // SAFETY: a wide C string and an out-parameter of ours. The low half may be the error's
        // value, so the last error decides.
        unsafe {
            SetLastError(NO_ERROR);
            let low = GetCompressedFileSizeW(wide(file.as_os_str()).as_ptr(), &mut high);
            if low == INVALID_FILE_SIZE && GetLastError() != NO_ERROR {
                return Err(io::Error::last_os_error());
            }
            Ok(u64::from(high) << 32 | u64::from(low))
        }
    }

    pub fn make_sparse(f: &std::fs::File) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE;
        use windows_sys::Win32::System::IO::DeviceIoControl;
        let mut n = 0u32;
        // SAFETY: an open handle, no input (which means: set), no output.
        let r = unsafe {
            DeviceIoControl(
                f.as_raw_handle(),
                FSCTL_SET_SPARSE,
                null(),
                0,
                null_mut(),
                0,
                &mut n,
                null_mut(),
            )
        };
        if r == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub fn stop_inheriting_std_handles() {
        for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: GetStdHandle returns this process's handle or null/invalid, which
            // SetHandleInformation refuses harmlessly
            unsafe {
                let h = GetStdHandle(which);
                if !h.is_null() {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn join_kill_on_close_job() -> io::Result<()> {
        // SAFETY: an unnamed job, configured with a correctly sized struct; the handle is kept
        // until the process ends on purpose
        unsafe {
            let job = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// The current user's SID as a string (`S-1-5-21-...`).
    fn user_sid() -> io::Result<String> {
        // SAFETY: the token handle is closed on every path; the buffer is sized by the first
        // call and u64-aligned for TOKEN_USER; the SID string is freed with LocalFree
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                len,
                &mut len,
            );
            let err = io::Error::last_os_error();
            CloseHandle(token);
            if ok == 0 {
                return Err(err);
            }
            let tu = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s: *mut u16 = null_mut();
            if ConvertSidToStringSidW(tu.User.Sid, &mut s) == 0 {
                return Err(io::Error::last_os_error());
            }
            let n = (0..).take_while(|&i| *s.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
            LocalFree(s as *mut c_void);
            Ok(sid)
        }
    }

    pub fn restrict(dir: &Path) -> io::Result<()> {
        // P: protected, nothing inherited from the parent; OICI: files and folders inside
        // inherit the entry; FA: full access
        let sddl = format!("D:P(A;OICI;FA;;;{})", user_sid()?);
        let sddl = wide(std::ffi::OsStr::new(&sddl));
        let path = wide(dir.as_os_str());
        // SAFETY: the descriptor comes from the system and is freed with LocalFree after use;
        // the DACL points into it and is not used after the free
        unsafe {
            let mut sd: PSECURITY_DESCRIPTOR = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let (mut present, mut defaulted) = (0, 0);
            let mut dacl: *mut ACL = null_mut();
            if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) == 0 {
                let e = io::Error::last_os_error();
                LocalFree(sd);
                return Err(e);
            }
            let r = SetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null(),
            );
            LocalFree(sd);
            if r != 0 {
                return Err(io::Error::from_raw_os_error(r as i32));
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_private_dir_is_the_users_only() {
        let d = std::env::temp_dir().join(format!("sekimore-vm-private-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&d.join("run")).unwrap();
        private_dir(&d).unwrap();
        for p in [&d, &d.join("run")] {
            let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "{}", p.display());
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nobody_gets_a_core_dump() {
        // in a process of its own: the limit does not come back
        let me = std::env::current_exe().unwrap();
        let test = "sys::tests::nobody_gets_a_core_dump";
        if std::env::var_os("SVM_NO_DUMP").is_none() {
            let r = Command::new(me)
                .args([test, "--exact"])
                .env("SVM_NO_DUMP", "1")
                .output();
            let r = r.unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stdout));
            return;
        }
        no_core_dumps().unwrap();
        let mut l = libc::rlimit {
            rlim_cur: 1,
            rlim_max: 1,
        };
        // SAFETY: a struct that lives during the call.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut l) }, 0);
        assert_eq!((l.rlim_cur, l.rlim_max), (0, 0));
        #[cfg(target_os = "linux")]
        // SAFETY: a call with constants.
        assert_eq!(unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) }, 0);
    }

    /// The soft limit of open files is raised, the hard one kept, for what is started later too.
    #[test]
    fn a_daemon_has_enough_open_files() {
        // in a process of its own: the limit is one for all tests
        if let Ok(hard) = std::env::var("SVM_FEW_FILES") {
            more_open_files().unwrap();
            let r = Command::new("sh")
                .args(["-c", "ulimit -n; ulimit -Hn"])
                .output();
            let want = hard.parse::<u32>().unwrap().min(10240);
            let out = String::from_utf8(r.unwrap().stdout).unwrap();
            assert_eq!(out, format!("{want}\n{hard}\n"));
            return;
        }
        let me = std::env::current_exe().unwrap();
        for hard in ["2000", "12000"] {
            let r = Command::new("sh")
                .args([
                    "-c",
                    "ulimit -Sn 256 && ulimit -Hn $1 && exec \"$2\" \"$3\" --exact",
                    "sh",
                    hard,
                ])
                .arg(&me)
                .arg("sys::tests::a_daemon_has_enough_open_files")
                .env("SVM_FEW_FILES", hard)
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&r.stdout);
            assert!(
                r.status.success() && out.contains("1 passed"),
                "{hard}: {out}"
            );
        }
    }
}
