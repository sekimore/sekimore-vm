//! Notices of changes in a folder: which directories to look at again. What changed is read from
//! the folder, never from the notice. Where notices are missing or lost, whole scans find the
//! change later.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::names::{split, Exclude};
use crate::os::Dir;

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// More than this many places at once: a whole scan is cheaper.
const PLACES: usize = 5_000;

/// Where something changed since the last look.
#[derive(Debug, Default, PartialEq)]
pub struct Dirty {
    /// Anywhere.
    pub all: bool,
    /// In these directories, not below them.
    pub dirs: BTreeSet<String>,
    /// These may be directories that came from elsewhere: anywhere in them.
    pub deep: BTreeSet<String>,
}

impl Dirty {
    /// Something happened to `path`. `came`: it may be there only since then.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", windows)),
        allow(dead_code)
    )]
    fn at(&mut self, path: &str, came: bool) {
        if cfg!(windows) && path.contains('~') {
            self.all = true; // maybe a short name, which the scan does not know
        }
        self.dir(split(path).0);
        if came {
            self.deep.insert(path.to_owned());
        }
    }

    fn dir(&mut self, path: &str) {
        self.dirs.insert(path.to_owned());
        if self.dirs.len() + self.deep.len() > PLACES {
            *self = Dirty {
                all: true,
                ..Dirty::default()
            };
        }
    }
}

type Notes = Arc<Mutex<Dirty>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Never notices anything where the system has no notices, or refuses them, or where others can
/// change the files without this machine: a network drive. The caller scans.
#[derive(Default)]
pub struct Watch {
    imp: Option<imp::Watch>,
    notes: Notes,
}

impl Watch {
    pub fn new(top: &std::path::Path, exclude: Exclude, waker: Waker) -> Watch {
        let notes = Notes::default();
        let local = Dir::open_path(top).is_ok_and(|d| d.is_local());
        let imp = local.then(|| imp::Watch::new(top, exclude, notes.clone(), waker).ok());
        Watch {
            imp: imp.flatten(),
            notes,
        }
    }

    /// What was noticed since the last call.
    pub fn take(&mut self) -> Dirty {
        #[cfg(target_os = "macos")]
        if std::env::var_os("EXP_FLUSH").is_some() {
            if let Some(w) = &self.imp {
                w.flush();
            }
        }
        std::mem::take(&mut *lock(&self.notes))
    }

    /// A scan of the whole folder begins.
    pub fn begin(&mut self) {
        if let Some(w) = &mut self.imp {
            w.begin();
        }
    }

    /// A scan is about to list this directory.
    pub fn directory(&mut self, path: &str, dir: &Dir) {
        if let Some(w) = &mut self.imp {
            w.directory(path, dir);
        }
    }

    /// The scan of the whole folder has ended.
    pub fn end(&mut self) {
        if let Some(w) = &mut self.imp {
            w.end();
        }
    }

    /// Every directory that was scanned is watched.
    pub fn ok(&self) -> bool {
        self.imp.as_ref().is_some_and(|w| w.ok())
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::io;
    use std::mem::MaybeUninit;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use rustix::event::{eventfd, poll, EventfdFlags, PollFd, PollFlags};
    use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

    use super::{lock, Dir, Exclude, Notes, Waker};

    /// One watch per directory, put on the very directory the scan opened.
    pub struct Watch {
        fd: Arc<OwnedFd>,
        stop: Arc<OwnedFd>,
        /// The directory of each watch, as it was named when it was last scanned.
        paths: Arc<Mutex<HashMap<i32, String>>>,
        seen: HashSet<i32>,
        missed: bool,
    }

    impl Watch {
        pub fn new(_top: &Path, exclude: Exclude, notes: Notes, waker: Waker) -> io::Result<Watch> {
            let fd = Arc::new(inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?);
            let stop = Arc::new(eventfd(0, EventfdFlags::CLOEXEC)?);
            let paths = Arc::new(Mutex::new(HashMap::new()));
            let (f, s, p) = (fd.clone(), stop.clone(), paths.clone());
            std::thread::Builder::new()
                .name("sync-watch".into())
                .spawn(move || listen(&f, &s, &p, &exclude, &notes, &waker))?;
            Ok(Watch {
                fd,
                stop,
                paths,
                seen: HashSet::new(),
                missed: true,
            })
        }

        pub fn begin(&mut self) {
            self.seen.clear();
            self.missed = false;
        }

        pub fn directory(&mut self, path: &str, dir: &Dir) {
            let flags = WatchFlags::MODIFY
                | WatchFlags::ATTRIB
                | WatchFlags::CLOSE_WRITE
                | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO
                | WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::ONLYDIR;
            // held, so that the first notice finds the path
            let mut paths = lock(&self.paths);
            match inotify::add_watch(
                &*self.fd,
                format!("/proc/self/fd/{}", dir.fd().as_raw_fd()),
                flags,
            ) {
                Ok(wd) => {
                    paths.insert(wd, path.to_owned());
                    self.seen.insert(wd);
                }
                Err(_) => self.missed = true,
            }
        }

        pub fn end(&mut self) {
            lock(&self.paths).retain(|wd, _| {
                let keep = self.seen.contains(wd);
                if !keep {
                    let _ = inotify::remove_watch(&*self.fd, *wd);
                }
                keep
            });
        }

        pub fn ok(&self) -> bool {
            !self.missed
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            let _ = rustix::io::write(&*self.stop, &1u64.to_ne_bytes());
        }
    }

    fn listen(
        fd: &OwnedFd,
        stop: &OwnedFd,
        paths: &Mutex<HashMap<i32, String>>,
        exclude: &Exclude,
        notes: &Notes,
        waker: &Waker,
    ) {
        let mut buf = [MaybeUninit::uninit(); 16384];
        loop {
            let mut fds = [
                PollFd::new(fd, PollFlags::IN),
                PollFd::new(stop, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return,
                Ok(_) if !fds[1].revents().is_empty() => return,
                Ok(_) => {}
            }
            let mut hit = false;
            let mut r = inotify::Reader::new(fd, &mut buf);
            while let Ok(e) = r.next() {
                let name = e.file_name().and_then(|n| n.to_str().ok());
                let what = e.events();
                if what.contains(ReadFlags::QUEUE_OVERFLOW) {
                    lock(notes).all = true;
                    hit = true;
                    continue;
                }
                if name.is_some_and(|n| exclude.name(n)) {
                    continue;
                }
                let mut paths = lock(paths);
                if what.contains(ReadFlags::IGNORED) {
                    paths.remove(&e.wd()); // the directory is gone: its parent has a notice of it
                    continue;
                }
                let Some(dir) = paths.get(&e.wd()) else {
                    continue;
                };
                hit = true;
                match name {
                    Some(n) if what.intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO) => {
                        let p = if dir.is_empty() {
                            n.to_owned()
                        } else {
                            format!("{dir}/{n}")
                        };
                        lock(notes).at(&p, true);
                    }
                    _ => lock(notes).dir(dir),
                }
            }
            if hit {
                waker();
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::ptr::null;

    use super::{lock, Dir, Exclude, Notes, Waker};

    type Ref = *const c_void;
    type Callback =
        extern "C" fn(Ref, *mut c_void, usize, *const *const c_char, *const u32, *const u64);

    #[repr(C)]
    struct Context {
        version: isize,
        info: *mut c_void,
        retain: Ref,
        release: Option<extern "C" fn(*const c_void)>,
        describe: Ref,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeArrayCallBacks: c_void;
        fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, encoding: u32) -> Ref;
        fn CFArrayCreate(alloc: Ref, values: *const Ref, n: isize, callbacks: *const c_void)
            -> Ref;
        fn CFRelease(o: Ref);
    }

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn FSEventStreamCreate(
            alloc: Ref,
            cb: Callback,
            ctx: *const Context,
            paths: Ref,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> Ref;
        fn FSEventStreamSetDispatchQueue(stream: Ref, queue: Ref);
        fn FSEventStreamStart(stream: Ref) -> u8;
        fn FSEventStreamFlushSync(stream: Ref);
        fn FSEventStreamStop(stream: Ref);
        fn FSEventStreamInvalidate(stream: Ref);
        fn FSEventStreamRelease(stream: Ref);
    }

    extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: Ref) -> Ref;
        fn dispatch_release(o: Ref);
    }

    const UTF8: u32 = 0x0800_0100;
    const SINCE_NOW: u64 = u64::MAX;
    // NoDefer | IgnoreSelf (what this process writes) | FileEvents. What another program does to a file
    // that this one has just written is told all the same, within a tenth of a second
    const FLAGS: u32 = 0x2 | 0x8 | 0x10;

    // MustScanSubDirs | UserDropped | KernelDropped | RootChanged | Mount | Unmount
    const LOST: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x40 | 0x80;
    // ItemCreated | ItemRenamed
    const CAME: u32 = 0x100 | 0x800;

    struct Listener {
        exclude: Exclude,
        notes: Notes,
        waker: Waker,
        top: usize,
    }

    /// One stream for the whole folder.
    pub struct Watch {
        stream: Ref,
        queue: Ref,
    }

    // SAFETY: the stream and its queue may be used and released from any thread.
    unsafe impl Send for Watch {}

    extern "C" fn changed(
        _: Ref,
        info: *mut c_void,
        n: usize,
        paths: *const *const c_char,
        flags: *const u32,
        _: *const u64,
    ) {
        // SAFETY: `info` is the Listener given at creation, alive until `release`; `paths` holds
        // n C strings and `flags` n numbers for the time of this call.
        let (l, paths, flags) = unsafe {
            (
                &*info.cast::<Listener>(),
                std::slice::from_raw_parts(paths, n),
                std::slice::from_raw_parts(flags, n),
            )
        };
        let mut hit = false;
        for (p, flags) in paths.iter().zip(flags) {
            // SAFETY: as above.
            let p = unsafe { CStr::from_ptr(*p) }.to_bytes();
            let below = String::from_utf8_lossy(p.get(l.top..).unwrap_or_default());
            let below = below.trim_matches('/');
            if !below.is_empty() && below.split('/').any(|c| l.exclude.name(c)) {
                continue;
            }
            hit = true;
            super::exp_note(below, *flags);
            let mut notes = lock(&l.notes);
            if flags & LOST != 0 || below.is_empty() {
                notes.all = true;
            } else {
                notes.at(below, flags & CAME != 0);
            }
        }
        if hit {
            (l.waker)();
        }
    }

    extern "C" fn release(info: *const c_void) {
        // SAFETY: called once, after the last callback, with the box made in `new`.
        drop(unsafe { Box::from_raw(info.cast_mut().cast::<Listener>()) });
    }

    impl Watch {
        pub fn new(top: &Path, exclude: Exclude, notes: Notes, waker: Waker) -> io::Result<Watch> {
            let top = top.canonicalize()?;
            let path = CString::new(top.as_os_str().as_bytes())?;
            let info = Box::new(Listener {
                exclude,
                notes,
                waker,
                top: path.as_bytes().len(),
            });
            // SAFETY: plain C calls with live arguments; each result is checked before its use and
            // released once.
            unsafe {
                let s = CFStringCreateWithCString(null(), path.as_ptr(), UTF8);
                if s.is_null() {
                    return Err(io::Error::other("CFStringCreateWithCString"));
                }
                let arr = CFArrayCreate(null(), &s, 1, &raw const kCFTypeArrayCallBacks);
                CFRelease(s);
                if arr.is_null() {
                    return Err(io::Error::other("CFArrayCreate"));
                }
                let info = Box::into_raw(info);
                let ctx = Context {
                    version: 0,
                    info: info.cast(),
                    retain: null(),
                    release: Some(release),
                    describe: null(),
                };
                let stream = FSEventStreamCreate(
                    null(),
                    changed,
                    &ctx,
                    arr,
                    SINCE_NOW,
                    0.05,
                    super::exp_flags(FLAGS),
                );
                CFRelease(arr);
                if stream.is_null() {
                    drop(Box::from_raw(info));
                    return Err(io::Error::other("FSEventStreamCreate"));
                }
                let queue = dispatch_queue_create(c"sekimore-vm.sync".as_ptr(), null());
                FSEventStreamSetDispatchQueue(stream, queue);
                if FSEventStreamStart(stream) == 0 {
                    FSEventStreamInvalidate(stream);
                    FSEventStreamRelease(stream);
                    dispatch_release(queue);
                    return Err(io::Error::other("FSEventStreamStart"));
                }
                Ok(Watch { stream, queue })
            }
        }

        pub fn flush(&self) {
            // SAFETY: a started stream, and never called on its queue.
            unsafe { FSEventStreamFlushSync(self.stream) }
        }
        pub fn begin(&mut self) {}
        pub fn directory(&mut self, _: &str, _: &Dir) {}
        pub fn end(&mut self) {}
        pub fn ok(&self) -> bool {
            true
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // SAFETY: started in `new`, and stopped once.
            unsafe {
                FSEventStreamStop(self.stream);
                FSEventStreamInvalidate(self.stream);
                FSEventStreamRelease(self.stream);
                dispatch_release(self.queue);
            }
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::null;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem as fs;
    use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows_sys::Win32::System::IO::{CancelIo, GetOverlappedResult, OVERLAPPED};

    use super::{lock, Dir, Exclude, Notes, Waker};

    /// One handle for the whole folder.
    pub struct Watch {
        stop: Arc<AtomicBool>,
        lost: Arc<AtomicBool>,
    }

    impl Watch {
        pub fn new(top: &Path, exclude: Exclude, notes: Notes, waker: Waker) -> io::Result<Watch> {
            let dir = OpenOptions::new()
                .access_mode(fs::FILE_LIST_DIRECTORY)
                .share_mode(fs::FILE_SHARE_READ | fs::FILE_SHARE_WRITE | fs::FILE_SHARE_DELETE)
                .custom_flags(fs::FILE_FLAG_BACKUP_SEMANTICS | fs::FILE_FLAG_OVERLAPPED)
                .open(top.canonicalize()?)?;
            let (stop, lost) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            );
            let (s, l) = (stop.clone(), lost.clone());
            std::thread::Builder::new()
                .name("sync-watch".into())
                .spawn(move || {
                    let _ = listen(&dir, &s, &exclude, &notes, &waker);
                    l.store(true, Ordering::Relaxed);
                })?;
            Ok(Watch { stop, lost })
        }

        pub fn begin(&mut self) {}
        pub fn directory(&mut self, _: &str, _: &Dir) {}
        pub fn end(&mut self) {}
        pub fn ok(&self) -> bool {
            !self.lost.load(Ordering::Relaxed)
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn listen(
        dir: &File,
        stop: &AtomicBool,
        exclude: &Exclude,
        notes: &Notes,
        waker: &Waker,
    ) -> io::Result<()> {
        let h = dir.as_raw_handle() as HANDLE;
        let what = fs::FILE_NOTIFY_CHANGE_FILE_NAME
            | fs::FILE_NOTIFY_CHANGE_DIR_NAME
            | fs::FILE_NOTIFY_CHANGE_SIZE
            | fs::FILE_NOTIFY_CHANGE_LAST_WRITE;
        let mut buf = vec![0u32; 16384];
        // SAFETY: an event of our own, closed with its handle.
        let event = unsafe {
            let e = CreateEventW(null(), 1, 0, null());
            if e.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(e as _)
        };
        while !stop.load(Ordering::Relaxed) {
            let mut n = 0;
            // SAFETY: the buffer and the OVERLAPPED stay in place until the request has ended:
            // every way out of this block waits for that first.
            unsafe {
                let mut o: OVERLAPPED = std::mem::zeroed();
                o.hEvent = event.as_raw_handle() as HANDLE;
                if fs::ReadDirectoryChangesW(
                    h,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 4) as u32,
                    1,
                    what,
                    null::<u32>().cast_mut(),
                    &mut o,
                    None,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                while WaitForSingleObject(o.hEvent, 500) != WAIT_OBJECT_0 {
                    if stop.load(Ordering::Relaxed) {
                        CancelIo(h);
                        GetOverlappedResult(h, &o, &mut n, 1);
                        return Ok(());
                    }
                }
                if GetOverlappedResult(h, &o, &mut n, 1) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let mut hit = n == 0;
            if hit {
                lock(notes).all = true; // more changes than the buffer holds
            }
            for (came, p) in names(&buf, n as usize) {
                if !p.split('/').any(|c| exclude.name(c)) {
                    lock(notes).at(&p, came);
                    hit = true;
                }
            }
            if hit {
                waker();
            }
        }
        Ok(())
    }

    /// Each path, and whether it may be new there.
    fn names(buf: &[u32], n: usize) -> Vec<(bool, String)> {
        // the records are 4-byte aligned: next offset, action, length of the name, the name
        let mut out = Vec::new();
        let mut at = 0;
        while let (true, Some(r)) = (at * 4 < n, buf.get(at..)) {
            let [next, action, len, name @ ..] = r else {
                break;
            };
            let units = name
                .iter()
                .flat_map(|w| [*w as u16, (*w >> 16) as u16])
                .take(*len as usize / 2);
            let p = String::from_utf16_lossy(&units.collect::<Vec<_>>());
            let came = [fs::FILE_ACTION_ADDED, fs::FILE_ACTION_RENAMED_NEW_NAME].contains(action);
            out.push((came, p.replace('\\', "/")));
            if *next == 0 {
                break;
            }
            at += *next as usize / 4;
        }
        out
    }
}

// EXPERIMENT, not to be merged
#[allow(dead_code)]
pub static EXP: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());
#[allow(dead_code)]
fn exp_flags(f: u32) -> u32 {
    std::env::var("EXP_FLAGS").map_or(f, |v| v.parse().unwrap())
}
#[allow(dead_code)]
fn exp_note(p: &str, f: u32) {
    lock(&EXP).push((p.to_owned(), f));
}
