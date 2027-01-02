//! Prebuilt gw and zone VM images (Issue #240): fetched from the registry by the digests of
//! [`pin`], checked, kept, and placed where the runtime reads its disks.
//!
//! ```text
//! <home>/images/<manifest hex>/     the checked blobs, by their titles (gw/disk.raw.zst, ...),
//!                                   and done.json, written last: without it the folder is not used
//! <home>/images/partial/<blob hex>  a blob being fetched; the next fetch goes on from its end
//! <home>/images/lock                held while a fetch runs
//! ```
//!
//! Placing decompresses into `<disks>/gw/`, `<disks>/zone/` and `<disks>/image/zone/` (the image
//! of named zone VMs), sparse, under a temporary name, and checks each file's sha256. A disk that
//! is there is never replaced: a zone's holds a person's work (Issue #148). The host fetches, not
//! the gw VM: it cannot run before its own image is there, and the digests are compiled in.

pub mod pin;
pub mod registry;

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::config::Paths;
use pin::{File, Pin, Target};
use registry::{hex, Client, ProxyConf, ARTIFACT_TYPE};

const TITLE: &str = "org.opencontainers.image.title";
const EMPTY_CONFIG: &str = "application/vnd.oci.empty.v1+json";
const BLOCK: usize = 64 << 10;
/// Kept free beyond what the files need.
const SPARE: u64 = 512 << 20;

/// What a fetch tells as it goes.
pub enum Event<'a> {
    /// Before any blob is fetched: the pin's version, the target, the bytes of all blobs, and
    /// those already there (checked in the cache, or the start of a partial blob).
    Start {
        version: &'a str,
        target: &'a str,
        total: u64,
        have: u64,
    },
    /// A blob being fetched: title, its bytes so far, its size, and the bytes of all blobs so far.
    /// The last falls back when a server sends a blob from its start again.
    Progress(&'a str, u64, u64, u64),
    /// A blob fetched and checked, or found checked in the cache: title, size, fetched now.
    Blob(&'a str, u64, bool),
    /// A VM's files about to be decompressed and placed: the folder.
    Placing(&'a Path),
    /// A VM's files placed: the folder.
    Placed(&'a Path),
    /// A VM's disk that was there and stays: the disk.
    Kept(&'a Path),
}

/// What [`run`] did.
pub struct Done {
    pub version: String,
    pub target: String,
    pub placed: usize,
}

fn at(p: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

/// The pinned images of this computer's target, when the pin has them.
pub fn pinned() -> Result<Option<(Pin, Target)>, String> {
    let p = pin::current()?;
    let me = pin::this_target();
    let t = p.targets.iter().find(|t| t.target == me).cloned();
    Ok(t.map(|t| (p, t)))
}

/// A folder the runtime reads a VM's files from, and which files of the image go there.
struct Place {
    /// `gw`, `zone`, or `image/zone`
    dir: PathBuf,
    /// the image's folder: `gw/` or `zone/`
    from: &'static str,
    /// the default zone VM's sizes record gets the mark of a new disk
    mark_new: bool,
}

fn places(paths: &Paths) -> [Place; 3] {
    [
        Place {
            dir: paths.disks.join("gw"),
            from: "gw/",
            mark_new: false,
        },
        Place {
            dir: paths.disks.join("zone"),
            from: "zone/",
            mark_new: true,
        },
        Place {
            dir: paths.zone_image(),
            from: "zone/",
            mark_new: false,
        },
    ]
}

/// What a command needs of the images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// `up`: the gw VM's and the default zone VM's disks
    Up,
    /// `up <name>`: the zone image that a named zone VM's disk is copied from
    Named,
    /// `up --gateway`: the gw VM's disk
    Gw,
}

/// Whether a disk that `need` wants is missing.
pub fn missing(paths: &Paths, need: Need) -> bool {
    let [gw, zone, image] = places(paths);
    let want = match need {
        Need::Up => vec![gw, zone],
        Need::Named => vec![image],
        Need::Gw => vec![gw],
    };
    want.iter().any(|p| !p.dir.join("disk.raw").is_file())
}

/// What the missing disks take, written sparse.
fn place_need(paths: &Paths, t: &Target) -> u64 {
    places(paths)
        .iter()
        .filter(|p| !p.dir.join("disk.raw").is_file())
        .flat_map(|p| t.files.iter().filter(|f| f.path().starts_with(p.from)))
        .map(|f| f.data_size)
        .sum()
}

fn cache(paths: &Paths) -> PathBuf {
    paths.home.join("images")
}

/// The checked blobs of `t`, when a fetch finished them.
fn done_dir(paths: &Paths, t: &Target) -> Option<PathBuf> {
    let d = cache(paths).join(pin::digest_hex(&t.manifest)?);
    let b = fs::read(d.join("done.json")).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&b).ok()?;
    let all = t
        .files
        .iter()
        .all(|f| fs::metadata(d.join(&f.title)).is_ok_and(|m| m.len() == f.size));
    (v["manifest"] == t.manifest.as_str() && all).then_some(d)
}

/// The manifest is what the pin says: our artifact type, the empty config, the same layers.
fn check_manifest(b: &[u8], t: &Target) -> Result<(), String> {
    let m: serde_json::Value =
        serde_json::from_slice(b).map_err(|_| "the manifest is not JSON".to_string())?;
    let bad = |why: &str| format!("manifest {}: {why}", t.manifest);
    if m["schemaVersion"] != 2 || m["artifactType"] != ARTIFACT_TYPE {
        return Err(bad(&format!("not an artifact of type {ARTIFACT_TYPE}")));
    }
    if m["config"]["mediaType"] != EMPTY_CONFIG {
        return Err(bad("its config is not the empty one"));
    }
    let Some(layers) = m["layers"].as_array() else {
        return Err(bad("no layers"));
    };
    let got: BTreeSet<(String, String, String, u64)> = layers
        .iter()
        .map(|l| {
            (
                l["annotations"][TITLE].as_str().unwrap_or("").to_string(),
                l["mediaType"].as_str().unwrap_or("").to_string(),
                l["digest"].as_str().unwrap_or("").to_string(),
                l["size"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    let want: BTreeSet<(String, String, String, u64)> = t
        .files
        .iter()
        .map(|f| {
            (
                f.title.clone(),
                f.media_type.clone(),
                f.blob.clone(),
                f.size,
            )
        })
        .collect();
    if got.len() != layers.len() || got != want {
        return Err(bad("its layers are not the pinned files"));
    }
    Ok(())
}

/// The sha256 of a file, when its size is `size`.
fn file_digest(p: &Path, size: u64) -> Option<String> {
    let m = fs::metadata(p).ok()?;
    if m.len() != size {
        return None;
    }
    let mut f = fs::File::open(p).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => h.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(format!("sha256:{}", hex(&h.finalize())))
}

fn free(dir: &Path) -> Result<u64, String> {
    crate::sys::free_mib(dir)
        .map(|m| m << 20)
        .map_err(|e| format!("free space at {}: {e}", dir.display()))
}

fn mib(b: u64) -> u64 {
    b.div_ceil(1 << 20)
}

/// Fetches the blobs of `t` that the cache does not have, checks them, and writes `done.json`.
fn fetch(
    paths: &Paths,
    pin: &Pin,
    t: &Target,
    proxy: Option<&ProxyConf>,
    verbose: bool,
    // what the disks will take when they are on the same file system
    also: u64,
    on: &mut dyn FnMut(Event),
) -> Result<PathBuf, String> {
    // every blob is hashed again, done.json or not: one that changed in the cache since is taken again
    let Some(hexd) = pin::digest_hex(&t.manifest) else {
        return Err(format!("manifest {}: not a digest", t.manifest));
    };
    let root = cache(paths);
    let dir = root.join(hexd);
    let partial = root.join("partial");
    for d in [&root, &dir, &partial] {
        fs::create_dir_all(d).map_err(at(d))?;
    }
    if done_dir(paths, t).is_some()
        && t.files
            .iter()
            .any(|f| file_digest(&dir.join(&f.title), f.size).as_deref() != Some(&f.blob))
    {
        let _ = fs::remove_file(dir.join("done.json"));
    }
    // what is there and checked stays; the rest is fetched
    let mut todo = Vec::new();
    let mut had = Vec::new();
    let mut need = 0;
    // the bytes of all blobs that are there: checked ones, and what is not fetched yet of the rest
    let mut got = 0;
    for f in &t.files {
        let p = dir.join(&f.title);
        if file_digest(&p, f.size).as_deref() == Some(&f.blob) {
            had.push(f);
            got += f.size;
            continue;
        }
        let part = partial.join(&f.blob["sha256:".len()..]);
        let have = fs::metadata(&part).map_or(0, |m| m.len().min(f.size));
        need += f.size - have;
        got += have;
        todo.push((f, have));
    }
    on(Event::Start {
        version: &pin.version,
        target: &t.target,
        total: t.files.iter().map(|f| f.size).sum(),
        have: got,
    });
    for f in had {
        on(Event::Blob(&f.title, f.size, false));
    }
    let room = free(&root)?;
    if need + also + SPARE > room {
        return Err(format!(
            "{}: {} MiB free, the images need {} MiB more",
            root.display(),
            mib(room),
            mib(need + also + SPARE)
        ));
    }
    if !todo.is_empty() {
        let mut c = Client::new(pin, proxy, verbose)?;
        let m = c.manifest(&t.manifest)?;
        check_manifest(&m, t)?;
        for (f, start) in todo {
            let part = partial.join(&f.blob["sha256:".len()..]);
            // what the blob has so far comes with each tick
            got -= start;
            let base = got;
            let mut tick = |n| on(Event::Progress(&f.title, n, f.size, base + n));
            c.blob(f, &part, &mut tick)?;
            got += f.size;
            // a partial blob that was whole already had no tick
            on(Event::Progress(&f.title, f.size, f.size, got));
            let to = dir.join(&f.title);
            if let Some(up) = to.parent() {
                fs::create_dir_all(up).map_err(at(up))?;
            }
            fs::rename(&part, &to).map_err(at(&to))?;
            on(Event::Blob(&f.title, f.size, true));
        }
    }
    let done = json!({"manifest": t.manifest, "version": pin.version});
    let tmp = dir.join("done.json.new");
    fs::write(&tmp, done.to_string()).map_err(at(&tmp))?;
    fs::rename(&tmp, dir.join("done.json")).map_err(at(&dir))?;
    Ok(dir)
}

/// Deletes what no pinned target needs: other versions' folders and partial blobs.
fn sweep(paths: &Paths, pin: &Pin) {
    let root = cache(paths);
    let keep: BTreeSet<&str> = pin
        .targets
        .iter()
        .filter_map(|t| pin::digest_hex(&t.manifest))
        .collect();
    let blobs: BTreeSet<&str> = pin
        .targets
        .iter()
        .flat_map(|t| t.files.iter())
        .map(|f| &f.blob["sha256:".len()..])
        .collect();
    let Ok(rd) = fs::read_dir(&root) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if pin::digest_hex(&format!("sha256:{name}")).is_some() && !keep.contains(name.as_str()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
    if let Ok(rd) = fs::read_dir(root.join("partial")) {
        for e in rd.flatten() {
            if !blobs.contains(e.file_name().to_string_lossy().as_ref()) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// Decompresses `src` (the blob of `f`) to `to`, sparse, and checks the file's sha256 and size.
/// On an error nothing is left at `to`: a disk half written would hold gigabytes.
fn unpack(src: &Path, f: &File, to: &Path) -> Result<(), String> {
    let r = unpack_to(src, f, to);
    if r.is_err() {
        let _ = fs::remove_file(to);
    }
    r
}

fn unpack_to(src: &Path, f: &File, to: &Path) -> Result<(), String> {
    // what is at the temporary name goes first: never write through a link left there
    match fs::remove_file(to) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", to.display())),
    }
    let input = fs::File::open(src).map_err(at(src))?;
    let mut r: Box<dyn Read> = match f.compression.as_deref() {
        Some("zstd") => Box::new(
            ruzstd::decoding::StreamingDecoder::new(std::io::BufReader::new(input))
                .map_err(|e| format!("{}: {e}", src.display()))?,
        ),
        _ => Box::new(input),
    };
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(to)
        .map_err(at(to))?;
    crate::sys::make_sparse(&out).map_err(at(to))?;
    let mut h = Sha256::new();
    let mut total: u64 = 0;
    let mut buf = vec![0u8; 16 * BLOCK];
    loop {
        // fill the buffer: a decoder gives what it has
        let mut n = 0;
        while n < buf.len() {
            match r.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(format!("{}: {e}", f.title)),
            }
        }
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > f.raw_size {
            return Err(format!(
                "{}: longer than its {} bytes",
                f.path(),
                f.raw_size
            ));
        }
        h.update(&buf[..n]);
        for b in buf[..n].chunks(BLOCK) {
            if b.iter().all(|&x| x == 0) {
                out.seek(SeekFrom::Current(b.len() as i64))
                    .map_err(at(to))?;
            } else {
                out.write_all(b).map_err(at(to))?;
            }
        }
    }
    out.set_len(total).map_err(at(to))?;
    out.sync_all().map_err(at(to))?;
    let got = hex(&h.finalize());
    if total != f.raw_size || got != f.sha256 {
        return Err(format!(
            "{}: after decompression sha256 {got} and {total} bytes, not the pinned {} and {}",
            f.path(),
            f.sha256,
            f.raw_size
        ));
    }
    Ok(())
}

/// Places the files of `t` from `dir` where a disk is missing.
fn place(
    paths: &Paths,
    t: &Target,
    dir: &Path,
    on: &mut dyn FnMut(Event),
) -> Result<usize, String> {
    let all = places(paths);
    let todo: Vec<&Place> = all
        .iter()
        .filter(|p| !p.dir.join("disk.raw").is_file())
        .collect();
    for p in all.iter().filter(|p| p.dir.join("disk.raw").is_file()) {
        on(Event::Kept(&p.dir.join("disk.raw")));
    }
    if todo.is_empty() {
        return Ok(0);
    }
    let need: u64 = todo
        .iter()
        .flat_map(|p| t.files.iter().filter(|f| f.path().starts_with(p.from)))
        .map(|f| f.data_size)
        .sum();
    fs::create_dir_all(&paths.disks).map_err(at(&paths.disks))?;
    let room = free(&paths.disks)?;
    if need + SPARE > room {
        return Err(format!(
            "{}: {} MiB free, the disks need {} MiB",
            paths.disks.display(),
            mib(room),
            mib(need + SPARE)
        ));
    }
    for p in &todo {
        on(Event::Placing(&p.dir));
        if cfg!(unix) {
            crate::sys::private_dir(&p.dir).map_err(at(&p.dir))?;
        } else {
            fs::create_dir_all(&p.dir).map_err(at(&p.dir))?;
        }
        let files: Vec<&File> = t
            .files
            .iter()
            .filter(|f| f.path().starts_with(p.from))
            .collect();
        // the boot files first, the disk last: a folder with a disk is complete
        let boot: Vec<&&File> = files
            .iter()
            .filter(|f| f.path()[p.from.len()..].starts_with("boot/"))
            .collect();
        let new_boot = p.dir.join("boot.new");
        let _ = fs::remove_dir_all(&new_boot);
        if !boot.is_empty() {
            fs::create_dir_all(&new_boot).map_err(at(&new_boot))?;
            for f in &boot {
                let name = &f.path()[p.from.len() + "boot/".len()..];
                unpack(&dir.join(&f.title), f, &new_boot.join(name))?;
            }
            let b = p.dir.join("boot");
            let _ = fs::remove_dir_all(&b);
            fs::rename(&new_boot, &b).map_err(at(&b))?;
        }
        for f in files
            .iter()
            .filter(|f| !f.path()[p.from.len()..].starts_with("boot/"))
        {
            let name = &f.path()[p.from.len()..];
            let to = p.dir.join(name);
            let tmp = p.dir.join(format!("{name}.new"));
            unpack(&dir.join(&f.title), f, &tmp)?;
            if p.mark_new && name == "disk.raw" {
                // the sizes of a new disk are decided at its first start (crate::sizes)
                let rec = p.dir.join("sizes.json");
                let mark = json!({"new": true, "disk_mib": f.raw_size >> 20});
                fs::write(&rec, mark.to_string()).map_err(at(&rec))?;
            }
            fs::rename(&tmp, &to).map_err(at(&to))?;
        }
        on(Event::Placed(&p.dir));
    }
    Ok(todo.len())
}

/// The free space first, for the blobs and the disks, then the fetch, the placing and the sweep.
fn fetch_and_place(
    paths: &Paths,
    pin: &Pin,
    t: &Target,
    proxy: Option<&ProxyConf>,
    verbose: bool,
    on: &mut dyn FnMut(Event),
) -> Result<usize, String> {
    let disks = place_need(paths, t);
    // the default layout has the disks below the home: one file system, counted together
    let together = paths.disks.starts_with(&paths.home);
    if !together && disks > 0 {
        fs::create_dir_all(&paths.disks).map_err(at(&paths.disks))?;
        let room = free(&paths.disks)?;
        if disks + SPARE > room {
            return Err(format!(
                "{}: {} MiB free, the disks need {} MiB",
                paths.disks.display(),
                mib(room),
                mib(disks + SPARE)
            ));
        }
    }
    let also = if together { disks } else { 0 };
    let dir = fetch(paths, pin, t, proxy, verbose, also, on)?;
    let placed = place(paths, t, &dir, on)?;
    sweep(paths, pin);
    Ok(placed)
}

/// The lock of the cache: one fetch at a time.
fn lock(paths: &Paths) -> Result<fs::File, String> {
    let root = cache(paths);
    fs::create_dir_all(&root).map_err(at(&root))?;
    let p = root.join("lock");
    let f = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&p)
        .map_err(at(&p))?;
    // `fetch --check` holds the lock for a moment to see whether it is free: a client that asks
    // often must not make a fetch fail, so a lock held that briefly is waited for
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match f.try_lock() {
            Ok(()) => return Ok(f),
            Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err("another sekimore-vm fetches the images now".into())
            }
            Err(fs::TryLockError::Error(e)) => return Err(format!("{}: {e}", p.display())),
        }
    }
}

/// What [`check`] found, without the network and without writing anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// the pin has no images for this computer
    None,
    /// another fetch holds the lock of the cache
    Busy,
    /// no disk that `up` needs is missing
    Ready,
    /// a disk that `up` needs is missing
    Missing,
}

/// What [`check`] found: the state, and the bytes of the pinned blobs, all and those there.
pub struct Checked {
    pub state: State,
    pub target: String,
    /// None when the pin has no images for this computer.
    pub version: Option<String>,
    pub total: u64,
    pub have: u64,
}

/// Whether another process holds the lock of the cache. Creates nothing.
fn busy(paths: &Paths) -> Result<bool, String> {
    let p = cache(paths).join("lock");
    let f = match fs::OpenOptions::new().write(true).open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("{}: {e}", p.display())),
    };
    // shared: two checks at once do not see each other
    match f.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(e)) => Err(format!("{}: {e}", p.display())),
    }
}

/// The state of the images for `up`, and how much of the pinned blobs is there, by their sizes:
/// nothing is hashed (a fetch hashes them again) and nothing is fetched or written.
pub fn check(paths: &Paths) -> Result<Checked, String> {
    let Some((pin, t)) = pinned()? else {
        return Ok(Checked {
            state: State::None,
            target: pin::this_target(),
            version: None,
            total: 0,
            have: 0,
        });
    };
    let root = cache(paths);
    let dir = pin::digest_hex(&t.manifest).map(|h| root.join(h));
    let have = t
        .files
        .iter()
        .map(|f| {
            let done = dir
                .as_ref()
                .is_some_and(|d| fs::metadata(d.join(&f.title)).is_ok_and(|m| m.len() == f.size));
            if done {
                return f.size;
            }
            let part = root.join("partial").join(&f.blob["sha256:".len()..]);
            fs::metadata(part).map_or(0, |m| m.len().min(f.size))
        })
        .sum();
    let state = if busy(paths)? {
        State::Busy
    } else if missing(paths, Need::Up) {
        State::Missing
    } else {
        State::Ready
    };
    Ok(Checked {
        state,
        target: t.target.clone(),
        version: Some(pin.version.clone()),
        total: t.files.iter().map(|f| f.size).sum(),
        have,
    })
}

/// Fetches the pinned images of this computer and places what is missing. `Ok(None)`: the pin
/// has none for it.
pub fn run(
    paths: &Paths,
    verbose: bool,
    on: &mut dyn FnMut(Event),
) -> Result<Option<Done>, String> {
    let Some((pin, t)) = pinned()? else {
        return Ok(None);
    };
    let _lock = lock(paths)?;
    let proxy = match crate::secrets::proxy::read(paths)? {
        Some(p) => Some(p.for_host()?),
        None => None,
    };
    let placed = fetch_and_place(paths, &pin, &t, proxy.as_ref(), verbose, on)?;
    Ok(Some(Done {
        version: pin.version.clone(),
        target: t.target.clone(),
        placed,
    }))
}

#[cfg(test)]
pub mod mock;
#[cfg(test)]
mod tests;
