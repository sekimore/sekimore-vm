//! The CLI on a terminal of its own, for tests: a pseudo terminal on Unix, a pseudo console on
//! Windows, where the console draws what the program wrote again in its own words.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub use sys::Terminal;

/// The CLI under test: the one just built, or the one SEKIMORE_VM_EXE names.
pub fn program() -> String {
    std::env::var("SEKIMORE_VM_EXE").unwrap_or(env!("CARGO_BIN_EXE_sekimore-vm").into())
}
/// The size a terminal starts with.
pub const ROWS: u16 = 33;
pub const COLS: u16 = 77;

type Seen = Arc<Mutex<Vec<u8>>>;

fn collect(mut from: std::fs::File) -> Seen {
    let seen = Seen::default();
    let s = seen.clone();
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n @ 1..) = std::io::Read::read(&mut from, &mut b) {
            s.lock().unwrap().extend_from_slice(&b[..n]);
        }
    });
    seen
}

impl Terminal {
    /// All that was written so far.
    pub fn seen(&self) -> String {
        String::from_utf8_lossy(&self.seen.lock().unwrap()).into_owned()
    }

    /// Waits until `want` shows; what was seen when it does not.
    pub fn see(&self, want: &str, secs: u64) -> Result<(), String> {
        let end = Instant::now() + Duration::from_secs(secs);
        while !self.seen().contains(want) {
            if Instant::now() > end {
                let s = self.seen();
                let tail: String = s
                    .chars()
                    .skip(s.chars().count().saturating_sub(600))
                    .collect();
                return Err(format!("no {want:?} in {tail:?}"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    pub fn send(&mut self, s: &str) {
        std::io::Write::write_all(&mut self.input, s.as_bytes()).unwrap();
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, Command};

    pub struct Terminal {
        pub input: File,
        pub seen: super::Seen,
        theirs: OwnedFd,
        child: Child,
    }

    impl Terminal {
        pub fn start(home: &Path, args: &[&str]) -> Terminal {
            let (mut m, mut s) = (-1, -1);
            let null = std::ptr::null_mut();
            // SAFETY: openpty fills the two descriptors, owned from then on
            let (m, s) = unsafe {
                assert_eq!(
                    libc::openpty(&mut m, &mut s, null, null.cast(), null.cast()),
                    0
                );
                (File::from_raw_fd(m), OwnedFd::from_raw_fd(s))
            };
            // not inherited: the terminal ends with its program
            for fd in [m.as_raw_fd(), s.as_raw_fd()] {
                // SAFETY: no memory involved
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            }
            let seen = super::collect(m.try_clone().unwrap());
            let mut c = Command::new(super::program());
            // not its controlling terminal: macOS would revoke it at the program's end, and
            // `at_rest` could not look any more
            // SAFETY: only async-signal-safe calls
            unsafe {
                c.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
            c.args(args)
                .env("TERM", "xterm-ghostty")
                .env("SEKIMORE_VM_HOME", home);
            c.stdin(s.try_clone().unwrap());
            c.stdout(s.try_clone().unwrap());
            c.stderr(s.try_clone().unwrap());
            set_size(&s, super::ROWS, super::COLS);
            Terminal {
                input: m,
                seen,
                theirs: s,
                child: c.spawn().unwrap(),
            }
        }

        pub fn resize(&self, rows: u16, cols: u16) {
            set_size(&self.theirs, rows, cols);
        }

        pub fn exit_code(&mut self, secs: u64) -> Option<i32> {
            for _ in 0..secs * 50 {
                if let Some(s) = self.child.try_wait().unwrap() {
                    return s.code();
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            None
        }

        /// As when the person closes the window: the program loses its terminal.
        pub fn close(mut self) {
            // SAFETY: a child not waited for yet
            unsafe { libc::kill(self.child.id() as i32, libc::SIGHUP) };
            let _ = self.child.wait();
        }

        /// Whether the terminal edits lines, echoes and makes signals, as at rest.
        pub fn at_rest(&self) -> bool {
            let on = libc::ICANON | libc::ECHO | libc::ISIG;
            // SAFETY: tcgetattr fills one termios
            unsafe {
                let mut t: libc::termios = std::mem::zeroed();
                assert_eq!(libc::tcgetattr(self.theirs.as_raw_fd(), &mut t), 0);
                t.c_lflag & on == on
            }
        }
    }

    fn set_size(fd: &OwnedFd, rows: u16, cols: u16) {
        let w = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: reads one winsize
        assert_eq!(
            unsafe { libc::ioctl(fd.as_raw_fd(), libc::TIOCSWINSZ, &w) },
            0
        );
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::File;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Console::{
        ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, COORD, HPCON,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, GetExitCodeProcess, InitializeProcThreadAttributeList,
        UpdateProcThreadAttribute, WaitForSingleObject, EXTENDED_STARTUPINFO_PRESENT,
        PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES,
        STARTUPINFOEXW,
    };

    pub struct Terminal {
        pub input: File,
        pub seen: super::Seen,
        console: HPCON,
        process: HANDLE,
    }

    fn pipe() -> (HANDLE, HANDLE) {
        let (mut r, mut w) = (null_mut(), null_mut());
        // SAFETY: fills the two handles
        assert_ne!(unsafe { CreatePipe(&mut r, &mut w, null(), 0) }, 0);
        (r, w)
    }

    fn coord(rows: u16, cols: u16) -> COORD {
        COORD {
            X: cols as i16,
            Y: rows as i16,
        }
    }

    impl Terminal {
        pub fn start(home: &Path, args: &[&str]) -> Terminal {
            let (in_r, in_w) = pipe();
            let (out_r, out_w) = pipe();
            // inherited; a test that comes here is the only one in its process
            std::env::set_var("SEKIMORE_VM_HOME", home);
            // quoted as the C runtime reads it; the tests' arguments have no double quotes and none
            // ends with a backslash
            let line = std::iter::once(format!("\"{}\"", super::program()))
                .chain(args.iter().map(|a| format!("\"{a}\"")))
                .collect::<Vec<_>>()
                .join(" ");
            let mut line: Vec<u16> = line.encode_utf16().chain(Some(0)).collect();
            // SAFETY: the calls get buffers of the sizes they are told, and handles that are open
            unsafe {
                let mut console: HPCON = std::mem::zeroed();
                assert_eq!(
                    CreatePseudoConsole(
                        coord(super::ROWS, super::COLS),
                        in_r,
                        out_w,
                        0,
                        &mut console
                    ),
                    0
                );
                CloseHandle(in_r);
                CloseHandle(out_w);
                let mut n = 0;
                InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut n);
                let mut list = vec![0u64; n.div_ceil(8)];
                let mut si: STARTUPINFOEXW = std::mem::zeroed();
                si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
                // no handles of ours: the program takes the console's
                si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                si.lpAttributeList = list.as_mut_ptr().cast();
                assert_ne!(
                    InitializeProcThreadAttributeList(si.lpAttributeList, 1, 0, &mut n),
                    0
                );
                assert_ne!(
                    UpdateProcThreadAttribute(
                        si.lpAttributeList,
                        0,
                        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                        console as *const _,
                        size_of::<HPCON>(),
                        null_mut(),
                        null(),
                    ),
                    0
                );
                let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
                let ok = CreateProcessW(
                    null(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT,
                    null(),
                    null(),
                    &si.StartupInfo,
                    &mut pi,
                );
                assert_ne!(ok, 0, "{}", std::io::Error::last_os_error());
                CloseHandle(pi.hThread);
                Terminal {
                    input: File::from_raw_handle(in_w as RawHandle),
                    seen: super::collect(File::from_raw_handle(out_r as RawHandle)),
                    console,
                    process: pi.hProcess,
                }
            }
        }

        pub fn resize(&self, rows: u16, cols: u16) {
            // SAFETY: the console is open until `close`
            assert_eq!(
                unsafe { ResizePseudoConsole(self.console, coord(rows, cols)) },
                0
            );
        }

        pub fn exit_code(&mut self, secs: u64) -> Option<i32> {
            // SAFETY: the process handle stays open
            unsafe {
                if WaitForSingleObject(self.process, secs as u32 * 1000) != WAIT_OBJECT_0 {
                    return None;
                }
                let mut c = 0;
                GetExitCodeProcess(self.process, &mut c);
                Some(c as i32)
            }
        }

        /// As when the person closes the window: the console ends its programs.
        pub fn close(self) {
            // SAFETY: not used after this
            unsafe { ClosePseudoConsole(self.console) };
        }

        pub fn at_rest(&self) -> bool {
            true
        }
    }
}
