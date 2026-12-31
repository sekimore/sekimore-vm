//! A VM's serial console on the disk, bounded: what a VM writes there is the VM's to choose, for
//! weeks and without end, so it neither fills the host's disk nor is held up by it.
//!
//! ```text
//! <vm>-com1.log       the start of this boot, up to FIRST; the whole console of most boots
//! <vm>-com1-old.log   what came after it, up to RECENT ...
//! <vm>-com1-new.log   ... and the newest, up to RECENT; then it becomes -old
//! ```
//!
//! The VMM writes into a pipe or a socket, not into a file: a file it holds open cannot be cut
//! (its next write goes to the old offset). One thread does nothing but read, since a pipe that
//! is full stops the guest's console, and with it the guest's kernel when it prints. Another
//! writes to the disk every [`EVERY`], at most [`RATE`] on the long run: a console written
//! without end does not wear the disk either. The boot's start is always kept; of the rest,
//! what does not fit is left out, the oldest first, and a line says how much. When the disk takes nothing, the reading goes on.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How much of a boot's start is kept.
pub const FIRST: u64 = 1 << 20;
/// How much each of the two files after it holds.
pub const RECENT: u64 = 2 << 20;
/// Bytes a second written to the disk on the long run.
pub const RATE: u64 = 64 << 10;
/// What may be written at once after a quiet time, and the most held in memory after the start.
const BURST: usize = 1 << 20;
/// After the VMM's end, how long the console may take to end, and then to be written.
pub const END: Duration = Duration::from_secs(1);
/// How often the disk is written: what a crashed VM said last is there within a second.
const EVERY: Duration = Duration::from_millis(500);
/// One read. A pipe holds 64 KiB at most.
const READ: usize = 256 << 10;

/// The files of the console whose first is `console`, oldest text first.
pub fn files(console: &Path) -> [PathBuf; 3] {
    let stem = console.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    [
        console.to_path_buf(),
        console.with_file_name(format!("{stem}-old.log")),
        console.with_file_name(format!("{stem}-new.log")),
    ]
}

/// The three files, written in turn.
struct Log {
    files: [PathBuf; 3],
    /// Open for appending; `None` after an error, then opened anew.
    f: Option<File>,
    /// In `-new`, no longer in the first file.
    recent: bool,
    /// The bytes in the file being written.
    size: u64,
}

impl Log {
    /// Empties the files of the last boot.
    fn new(console: &Path) -> Log {
        let mut l = Log {
            files: files(console),
            f: None,
            recent: false,
            size: 0,
        };
        for p in &l.files[1..] {
            let _ = std::fs::remove_file(p);
        }
        l.f = File::create(&l.files[0]).ok();
        l
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        if b.is_empty() {
            return Ok(());
        }
        let r = (|| {
            if self.f.is_none() {
                let p = &self.files[if self.recent { 2 } else { 0 }];
                let f = OpenOptions::new().create(true).append(true).open(p)?;
                self.size = f.metadata()?.len();
                self.f = Some(f);
            }
            match self.f.as_mut() {
                Some(f) => f.write_all(b),
                None => Ok(()),
            }
        })();
        match r {
            Ok(()) => self.size += b.len() as u64,
            Err(_) => self.f = None,
        }
        r
    }

    /// `-new` becomes `-old`, and a new `-new` is begun.
    fn turn(&mut self) {
        self.f = None;
        let [_, old, new] = &self.files;
        // a file somebody holds open may refuse this on Windows: then its text goes
        if std::fs::rename(new, old).is_err() {
            let _ = File::create(new);
        }
        self.size = 0;
    }

    fn write(&mut self, mut b: &[u8]) -> io::Result<()> {
        if !self.recent {
            let n = b.len().min(FIRST.saturating_sub(self.size) as usize);
            self.put(&b[..n])?;
            b = &b[n..];
            if b.is_empty() {
                return Ok(());
            }
            let new = self.files[2].file_name().unwrap_or_default();
            let note = format!("\n[sekimore-vm: goes on in {}]\n", new.to_string_lossy());
            self.put(note.as_bytes())?;
            self.f = None;
            self.recent = true;
            self.size = 0;
        }
        while !b.is_empty() {
            if self.size >= RECENT {
                self.turn();
            }
            let n = b.len().min((RECENT - self.size) as usize);
            self.put(&b[..n])?;
            b = &b[n..];
        }
        Ok(())
    }
}

#[derive(Default)]
struct Held {
    /// How much of the boot's start has been read, up to [`FIRST`].
    started: usize,
    /// Of it, what is not yet written. Never left out.
    start: Vec<u8>,
    /// What came later, not yet written.
    bytes: VecDeque<u8>,
    /// Left out before `bytes`.
    lost: u64,
    /// The console has ended, or is given up.
    end: bool,
    /// All is written.
    done: bool,
}

impl Held {
    /// Keeps the newest `max` bytes.
    fn keep(&mut self, max: usize) {
        let over = self.bytes.len().saturating_sub(max);
        self.bytes.drain(..over);
        self.lost += over as u64;
    }

    fn add(&mut self, b: &[u8]) {
        let n = b.len().min(FIRST as usize - self.started);
        self.started += n;
        self.start.extend(&b[..n]);
        self.bytes.extend(&b[n..]);
        self.keep(BURST);
    }
}

#[derive(Default)]
struct Shared {
    held: Mutex<Held>,
    turned: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn end(&self) {
        self.lock().end = true;
        self.turned.notify_all();
    }

    fn write(&self, mut log: Log) {
        let (mut may, mut t) = (BURST as f64, Instant::now());
        loop {
            let g = self.lock();
            let (mut g, _) = self
                .turned
                .wait_timeout_while(g, EVERY, |h| !h.end)
                .unwrap_or_else(|e| e.into_inner());
            may = (may + t.elapsed().as_secs_f64() * RATE as f64).min(BURST as f64);
            t = Instant::now();
            // at the end the last lines are what is asked for, whatever was written before
            let most = if g.end { may.max(RATE as f64) } else { may };
            g.keep(most as usize);
            let (mut all, bytes) = (std::mem::take(&mut g.start), std::mem::take(&mut g.bytes));
            let (lost, end) = (g.lost, g.end);
            g.lost = 0;
            drop(g);
            may = (may - bytes.len() as f64).max(0.0);
            if lost > 0 {
                all.extend(
                    format!("\n[sekimore-vm: {lost} bytes of the console left out]\n").bytes(),
                );
            }
            all.extend(bytes);
            if log.write(&all).is_err() {
                self.lock().lost += lost + all.len() as u64;
            }
            if end {
                break;
            }
        }
        self.lock().done = true;
        self.turned.notify_all();
    }
}

/// The threads that take one console to the disk.
pub struct Recorder(Arc<Shared>);

impl Recorder {
    /// Empties the files at `console` and writes there what the reader that `open` returns
    /// brings. `open` runs on the reading thread; it gives up when its argument becomes true.
    pub fn start<R: Read>(
        console: &Path,
        open: impl FnOnce(&AtomicBool) -> io::Result<R> + Send + 'static,
    ) -> Recorder {
        let s = Arc::new(Shared::default());
        let log = Log::new(console);
        let w = s.clone();
        std::thread::spawn(move || w.write(log));
        let r = s.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; READ];
            match open(&r.stop) {
                Ok(mut from) => loop {
                    match from.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => r.lock().add(&buf[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                },
                Err(e) => r
                    .lock()
                    .add(format!("[sekimore-vm: the console cannot be read: {e}]\n").as_bytes()),
            }
            r.end();
        });
        Recorder(s)
    }

    /// After the VMM's end: waits for the console's own end and for the last of it on the disk,
    /// each at most `d`.
    pub fn finish(&self, d: Duration) {
        let s = &self.0;
        s.stop.store(true, Ordering::Relaxed);
        let wait = |until: fn(&Held) -> bool| {
            let g = s.lock();
            drop(s.turned.wait_timeout_while(g, d, |h| !until(h)));
        };
        wait(|h| h.end);
        s.end();
        wait(|h| h.done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sekivm-con-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn text(p: &Path) -> String {
        String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned()
    }

    /// Gives `n` bytes of numbered lines, then ends (or not).
    struct Lines(u64, u64);
    impl Read for Lines {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let mut o = Vec::new();
            while self.0 < self.1 && o.len() + 16 <= b.len() {
                o.extend(format!("{:015}\n", self.0).bytes());
                self.0 += 1;
            }
            b[..o.len()].copy_from_slice(&o);
            Ok(o.len())
        }
    }

    #[test]
    fn a_short_console_is_one_file_and_the_last_boots_are_gone() {
        let d = dir("short");
        let c = d.join("gw-com1.log");
        for p in files(&c) {
            std::fs::write(p, "last boot").unwrap();
        }
        let r = Recorder::start(&c, |_| Ok(&b"[    0.0] Linux\nlogin: "[..]));
        r.finish(Duration::from_secs(5));
        assert_eq!(text(&c), "[    0.0] Linux\nlogin: ");
        assert!(!files(&c)[1].exists() && !files(&c)[2].exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_start_and_the_newest_stay_and_the_files_stay_small() {
        let d = dir("long");
        let c = d.join("gw-com1.log");
        let mut l = Log::new(&c);
        let mut b = vec![0u8; 100_000];
        let mut from = Lines(0, 1_000_000); // 16 MB
        loop {
            let n = from.read(&mut b).unwrap();
            if n == 0 {
                break;
            }
            l.write(&b[..n]).unwrap();
        }
        let [first, old, new] = files(&c).map(|p| text(&p));
        assert!(first.starts_with("000000000000000\n000000000000001\n"));
        assert!(first.ends_with("\n[sekimore-vm: goes on in gw-com1-new.log]\n"));
        assert!(first.len() as u64 <= FIRST + 100);
        assert_eq!(old.len() as u64, RECENT);
        assert!(!new.is_empty() && new.len() as u64 <= RECENT);
        assert!(new.ends_with("000000000999999\n"));
        // nothing between the two is missing
        let both = old + &new;
        let n: Vec<u64> = both.lines().skip(1).map(|l| l.parse().unwrap()).collect();
        assert!(n.windows(2).all(|w| w[1] == w[0] + 1));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_flood_is_read_at_once_and_says_what_is_left_out() {
        let d = dir("flood");
        let c = d.join("gw-com1.log");
        let total = 256 << 20;
        let t = Instant::now();
        let r = Recorder::start(&c, move |_| Ok(Lines(0, total / 16)));
        r.finish(Duration::from_secs(60));
        let all: String = files(&c).iter().map(|p| text(p)).collect();
        assert!(all.starts_with("000000000000000\n000000000000001\n"));
        assert!(all.contains("bytes of the console left out]"));
        assert!(all.ends_with(&format!("{:015}\n", total / 16 - 1)));
        let most = BURST as u64 * 2 + RATE * (t.elapsed().as_secs() + 2);
        assert!((all.len() as u64) < most, "{} of {most}", all.len());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_disk_that_takes_nothing_does_not_stop_the_reading() {
        let d = dir("nodisk");
        let c = d.join("gone").join("gw-com1.log");
        let (tx, rx) = std::sync::mpsc::channel();
        struct Told(Lines, std::sync::mpsc::Sender<()>);
        impl Read for Told {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                let n = self.0.read(b)?;
                if n == 0 {
                    let _ = self.1.send(());
                }
                Ok(n)
            }
        }
        let r = Recorder::start(&c, move |_| Ok(Told(Lines(0, 1 << 20), tx)));
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        r.finish(Duration::from_secs(5));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn what_waits_for_a_disk_that_hangs_is_bounded() {
        let mut h = Held::default();
        for _ in 0..40 {
            h.add(&[b'x'; 100_000]);
        }
        assert_eq!(h.start.len(), FIRST as usize);
        assert_eq!(h.bytes.len(), BURST);
        let kept = (h.start.len() + h.bytes.len()) as u64;
        assert_eq!(h.lost, 4_000_000 - kept);
    }

    #[test]
    fn what_was_said_is_on_the_disk_within_a_second() {
        let d = dir("soon");
        let c = d.join("gw-com1.log");
        struct Once(bool);
        impl Read for Once {
            fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    std::thread::sleep(Duration::from_secs(20));
                    return Ok(0);
                }
                b[..6].copy_from_slice(b"panic\n");
                Ok(6)
            }
        }
        let _r = Recorder::start(&c, |_| Ok(Once(false)));
        let end = Instant::now() + Duration::from_secs(1);
        while text(&c) != "panic\n" {
            assert!(Instant::now() < end, "not there after a second");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
