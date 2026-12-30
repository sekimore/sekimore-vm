//! The person's terminal: its size, raw mode, and reading keys and writing text on each system.

use std::io::{self, IsTerminal, Write};

pub use sys::{size, Input, RawMode};

pub fn stdout_is_terminal() -> bool {
    io::stdout().is_terminal()
}

pub fn stderr_is_terminal() -> bool {
    io::stderr().is_terminal()
}

pub fn is_terminal() -> bool {
    io::stdin().is_terminal() && stdout_is_terminal()
}

/// `TERM` for the container: the host's when Debian's ncurses-base knows it, which is all a
/// container has. Terminals with an entry of their own (kitty, ghostty) say xterm's too.
pub fn term(host: Option<&str>) -> &str {
    const KNOWN: [&str; 14] = [
        "ansi",
        "linux",
        "rxvt",
        "rxvt-unicode",
        "rxvt-unicode-256color",
        "screen",
        "screen-256color",
        "tmux",
        "tmux-256color",
        "vt100",
        "vt102",
        "vt220",
        "xterm",
        "xterm-256color",
    ];
    host.filter(|t| KNOWN.contains(t))
        .unwrap_or("xterm-256color")
}

/// Writes all of it now: a prompt has no newline.
pub fn write(to: &mut (impl Write + IsTerminal), b: &[u8]) -> io::Result<()> {
    // std refuses other bytes than UTF-8 on a Windows console (only --raw brings any)
    if cfg!(windows) && to.is_terminal() {
        to.write_all(String::from_utf8_lossy(b).as_bytes())?;
    } else {
        to.write_all(b)?;
    }
    to.flush()
}

/// What puts a terminal back that a program was cut off from: the modes a full-screen program sets.
const RESET: &str = "\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1006l\x1b[?2004l\x1b[?1049l\x1b[?1l\x1b[?7h\x1b[?25h\x1b[!p\x1b(B\x0f\x1b[0m\r\n";

fn left(cut_off: bool) {
    if cut_off {
        let mut o = io::stdout();
        let _ = o.write_all(RESET.as_bytes()).and_then(|_| o.flush());
    }
}

#[cfg(unix)]
mod sys {
    use std::io::{self, Read};

    use sekimore_vm_proto::enter::Size;

    pub fn size() -> Option<Size> {
        // SAFETY: the kernel fills one winsize
        let w = unsafe {
            let mut w: libc::winsize = std::mem::zeroed();
            (libc::ioctl(1, libc::TIOCGWINSZ, &mut w) == 0).then_some(w)?
        };
        Some(Size {
            rows: w.ws_row,
            cols: w.ws_col,
        })
    }

    pub struct RawMode(libc::termios);

    impl RawMode {
        pub fn enter() -> io::Result<RawMode> {
            // SAFETY: the calls fill and read one termios
            unsafe {
                let mut was: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(0, &mut was) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut raw = was;
                libc::cfmakeraw(&mut raw);
                if libc::tcsetattr(0, libc::TCSADRAIN, &raw) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(RawMode(was))
            }
        }

        /// Back to how it was. Keys not read yet are dropped: a zone can make a terminal answer
        /// questions, and the late answers must not reach the host's shell as input.
        pub fn leave(self, cut_off: bool) {
            super::left(cut_off);
            // SAFETY: reads one termios
            unsafe {
                libc::tcsetattr(0, libc::TCSAFLUSH, &self.0);
            }
        }
    }

    pub struct Input(io::Stdin);

    impl Input {
        pub fn new(_shell: bool) -> Input {
            Input(io::stdin())
        }
        pub fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.read(b)
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::io::{self, Read};

    use sekimore_vm_proto::enter::Size;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        FlushConsoleInputBuffer, GetConsoleMode, GetConsoleScreenBufferInfo, GetStdHandle,
        ReadConsoleW, SetConsoleMode, CONSOLE_SCREEN_BUFFER_INFO, DISABLE_NEWLINE_AUTO_RETURN,
        ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        ENABLE_WRAP_AT_EOL_OUTPUT, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    fn handle(which: u32) -> HANDLE {
        // SAFETY: returns this process's handle, or one the calls below refuse
        unsafe { GetStdHandle(which) }
    }

    pub fn size() -> Option<Size> {
        // SAFETY: the call fills one struct
        let i = unsafe {
            let mut i: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
            (GetConsoleScreenBufferInfo(handle(STD_OUTPUT_HANDLE), &mut i) != 0).then_some(i)?
        };
        let len = |a: i16, b: i16| u16::try_from(i32::from(b) - i32::from(a) + 1).ok();
        Some(Size {
            rows: len(i.srWindow.Top, i.srWindow.Bottom)?,
            cols: len(i.srWindow.Left, i.srWindow.Right)?,
        })
    }

    fn mode(h: HANDLE) -> io::Result<u32> {
        let mut m = 0;
        // SAFETY: the call fills one u32
        if unsafe { GetConsoleMode(h, &mut m) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(m)
    }

    fn set_mode(h: HANDLE, m: u32) -> io::Result<()> {
        // SAFETY: no memory involved
        if unsafe { SetConsoleMode(h, m) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub struct RawMode {
        input: u32,
        output: u32,
    }

    impl RawMode {
        pub fn enter() -> io::Result<RawMode> {
            let (i, o) = (handle(STD_INPUT_HANDLE), handle(STD_OUTPUT_HANDLE));
            let was = RawMode {
                input: mode(i)?,
                output: mode(o)?,
            };
            // keys as a terminal sends them, Ctrl-C among them
            set_mode(i, ENABLE_VIRTUAL_TERMINAL_INPUT)?;
            let out = ENABLE_PROCESSED_OUTPUT
                | ENABLE_WRAP_AT_EOL_OUTPUT
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                | DISABLE_NEWLINE_AUTO_RETURN;
            if let Err(e) = set_mode(o, out) {
                let _ = set_mode(i, was.input);
                return Err(e);
            }
            Ok(was)
        }

        /// See the Unix one.
        pub fn leave(self, cut_off: bool) {
            super::left(cut_off);
            let i = handle(STD_INPUT_HANDLE);
            // SAFETY: no memory involved
            unsafe {
                FlushConsoleInputBuffer(i);
            }
            let _ = set_mode(i, self.input);
            let _ = set_mode(handle(STD_OUTPUT_HANDLE), self.output);
        }
    }

    pub enum Input {
        /// Not a console: a pipe, a file.
        Bytes(io::Stdin),
        /// A console in raw mode, read as UTF-16: std's own reading takes Ctrl-Z for the end.
        Keys {
            /// The first half of a character outside the BMP.
            high: Option<u16>,
            utf8: Vec<u8>,
        },
    }

    impl Input {
        pub fn new(shell: bool) -> Input {
            if shell {
                Input::Keys {
                    high: None,
                    utf8: Vec::new(),
                }
            } else {
                Input::Bytes(io::stdin())
            }
        }

        pub fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let (high, utf8) = match self {
                Input::Bytes(s) => return s.read(b),
                Input::Keys { high, utf8 } => (high, utf8),
            };
            while utf8.is_empty() {
                let mut w = [0u16; 1024];
                let mut n = 0u32;
                // SAFETY: the buffer has the length given
                let ok = unsafe {
                    ReadConsoleW(
                        handle(STD_INPUT_HANDLE),
                        w.as_mut_ptr().cast(),
                        w.len() as u32,
                        &mut n,
                        std::ptr::null(),
                    )
                };
                if ok == 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut units: Vec<u16> = high.take().into_iter().collect();
                units.extend_from_slice(&w[..n as usize]);
                if units.last().is_some_and(|u| (0xd800..0xdc00).contains(u)) {
                    *high = units.pop();
                }
                *utf8 = String::from_utf16_lossy(&units).into_bytes();
            }
            let n = utf8.len().min(b.len());
            b[..n].copy_from_slice(&utf8[..n]);
            utf8.drain(..n);
            Ok(n)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_type_the_container_does_not_know_becomes_xterm() {
        assert_eq!(term(Some("tmux-256color")), "tmux-256color");
        for t in [None, Some("xterm-ghostty"), Some("../x"), Some("")] {
            assert_eq!(term(t), "xterm-256color");
        }
    }
}
