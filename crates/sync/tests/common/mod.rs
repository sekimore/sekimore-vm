//! A host folder and a VM folder on this machine, with the real agent between them.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sekimore_vm_sync::host::{Folder, Handle, Options, State, Status};
use sekimore_vm_sync::testdir::TestDir;
use sekimore_vm_sync::wire::Link;

/// Longer than any machine takes: only what never comes is given up.
pub const LONG: Duration = Duration::from_secs(120);

pub fn opts() -> Options {
    Options {
        quiet: Duration::from_millis(150),
        interval: Duration::from_millis(100),
        poll: Duration::from_secs(1),
        retry: Duration::from_millis(50),
        timeout: Duration::from_secs(10),
        reserve: 0,
        ..Options::default()
    }
}

pub fn tcp_pair() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let b = l.accept().unwrap().0;
    a.set_nodelay(true).unwrap();
    b.set_nodelay(true).unwrap();
    (a, b)
}

/// Ends the link after so many bytes in each direction.
struct Cut<T>(T, Arc<AtomicU64>, TcpStream);

impl<T> Cut<T> {
    fn spend(&self, n: usize) -> io::Result<()> {
        let left = self.1.load(Ordering::SeqCst);
        if left != u64::MAX {
            if left < n as u64 {
                let _ = self.2.shutdown(std::net::Shutdown::Both);
                return Err(io::Error::other("cut"));
            }
            self.1.store(left - n as u64, Ordering::SeqCst);
        }
        Ok(())
    }
}

impl<T: io::Read> io::Read for Cut<T> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = b.len().min(4096);
        let n = self.0.read(&mut b[..n])?;
        self.spend(n)?;
        Ok(n)
    }
}

impl<T: io::Write> io::Write for Cut<T> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = b.len().min(4096);
        self.spend(n)?;
        self.0.write(&b[..n])
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub struct Pair {
    pub dir: TestDir,
    pub handle: Handle,
    pub opts: Options,
    /// The name of the host's folder.
    pub host: &'static str,
    /// Bytes each new link lives for.
    pub life: Arc<AtomicU64>,
    run: Option<JoinHandle<()>>,
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Pair {
    pub fn new(opts: Options) -> Pair {
        let dir = TestDir::new();
        fs::create_dir(dir.join("host")).unwrap();
        fs::create_dir(dir.join("vm")).unwrap();
        Pair {
            dir,
            handle: Handle::default(),
            opts,
            host: "host",
            life: Arc::new(AtomicU64::new(u64::MAX)),
            run: None,
        }
    }

    /// Both folders start with these files.
    pub fn synced(opts: Options, files: &[(&str, &str)]) -> Pair {
        let mut p = Pair::new(opts);
        for (f, c) in files {
            p.write("host", f, c);
        }
        p.start();
        p.settle();
        for (f, c) in files {
            assert_eq!(p.read("vm", f), *c);
        }
        p
    }

    pub fn start(&mut self) {
        let mut f = Folder::open(
            &self.dir.join(self.host),
            &self.dir.join("state"),
            self.opts.clone(),
        )
        .unwrap();
        self.handle = f.handle();
        let (vm, private, life) = (
            self.dir.join("vm"),
            self.dir.join("private"),
            self.life.clone(),
        );
        self.run = Some(std::thread::spawn(move || {
            f.run(&mut || {
                let (a, b) = tcp_pair();
                let (vm, private) = (vm.clone(), private.clone());
                std::thread::spawn(move || {
                    drop(sekimore_vm_sync::agent::serve(b.into(), &vm, &private))
                });
                let life = Arc::new(AtomicU64::new(life.load(Ordering::SeqCst)));
                let mut link: Link = a.try_clone().unwrap().into();
                link.reader = Box::new(Cut(
                    a.try_clone().unwrap(),
                    life.clone(),
                    a.try_clone().unwrap(),
                ));
                link.writer = Box::new(Cut(a.try_clone().unwrap(), life, a));
                Ok(link)
            })
        }));
    }

    pub fn stop(&mut self) {
        self.handle.stop();
        if let Some(r) = self.run.take() {
            if r.join().is_err() && !std::thread::panicking() {
                panic!("the sync panicked");
            }
        }
    }

    pub fn path(&self, side: &str, f: &str) -> PathBuf {
        self.dir.join(side).join(f)
    }

    pub fn write(&self, side: &str, f: &str, c: &str) {
        let p = self.path(side, f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, c).unwrap();
    }

    pub fn read(&self, side: &str, f: &str) -> String {
        fs::read_to_string(self.path(side, f))
            .unwrap_or_else(|e| panic!("{side}/{f}: {e}\n{:#?}", self.handle.status()))
    }

    /// macOS gives no notice of what this very process changes: there the tests ask for a look.
    fn look(&self) {
        if cfg!(target_os = "macos") {
            self.handle.wake();
        }
    }

    pub fn until(&self, what: &str, f: impl Fn(&Status) -> bool) -> Status {
        self.until_noticed(what, |s| {
            self.look();
            f(s)
        })
    }

    pub fn until_noticed(&self, what: &str, f: impl Fn(&Status) -> bool) -> Status {
        let t = Instant::now();
        loop {
            let s = self.handle.status();
            if f(&s) {
                return s;
            }
            assert!(
                t.elapsed() < LONG,
                "waited for: {what}\n{s:#?}\n{:?}\n{:?}",
                self.tree("host"),
                self.tree("vm")
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Until everything was looked at that is there now, and nothing was left to do.
    pub fn settle(&self) -> Status {
        let t = Instant::now();
        loop {
            self.rounds(2);
            let s = self.handle.status();
            if s.state == State::Synced {
                return s;
            }
            assert!(t.elapsed() < LONG, "never settled: {s:#?}");
        }
    }

    /// Until both sides were looked at so many times from now on, but for the first, which may
    /// have begun before.
    pub fn rounds(&self, n: u64) {
        // first: of the rounds that begin from here on one looks at everything
        self.handle.wake();
        let (t, end) = (Instant::now(), self.handle.rounds() + n);
        while self.handle.rounds() < end {
            self.handle.wake();
            std::thread::sleep(Duration::from_millis(20));
            assert!(
                t.elapsed() < LONG,
                "stands still: {:#?}",
                self.handle.status()
            );
        }
    }

    /// Done while nothing looks, so that it is found all at once however slow the machine is.
    pub fn at_once(&mut self, f: impl FnOnce(&Pair)) {
        self.stop();
        f(self);
        self.start();
    }

    /// `{path: contents}`, "/" for a directory.
    pub fn tree(&self, side: &str) -> BTreeMap<String, String> {
        tree(&self.dir.join(side))
    }

    pub fn same(&self) {
        assert_eq!(self.tree("host"), self.tree("vm"));
    }

    /// The contents of everything in the history of the host or the VM.
    pub fn history(&self, side: &str) -> Vec<String> {
        let d = self
            .dir
            .join(if side == "host" { "state" } else { "private" })
            .join("history");
        tree(&d).into_values().filter(|c| c != "/").collect()
    }
}

pub fn tree(d: &Path) -> BTreeMap<String, String> {
    fn walk(d: &Path, at: &str, out: &mut BTreeMap<String, String>) {
        for e in fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            let p = format!("{at}{}", e.file_name().to_string_lossy());
            let t = e.file_type().unwrap();
            if t.is_dir() {
                out.insert(p.clone(), "/".into());
                walk(&e.path(), &format!("{p}/"), out);
            } else if t.is_file() {
                out.insert(
                    p,
                    String::from_utf8_lossy(&fs::read(e.path()).unwrap_or_default()).into_owned(),
                );
            } else {
                out.insert(p, "special".into());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(d, "", &mut out);
    out
}

#[cfg(windows)]
pub fn junction(to: &Path, at: &Path) {
    // mklink takes "/" for an option
    let [to, at] = [to, at].map(|p| p.to_string_lossy().replace('/', "\\"));
    let s = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(at)
        .arg(to)
        .output();
    let s = s.unwrap();
    assert!(s.status.success(), "{}", String::from_utf8_lossy(&s.stderr));
}
