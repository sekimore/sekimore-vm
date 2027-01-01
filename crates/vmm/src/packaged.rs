//! Helpers that a packager signed again (Issue #238). An app that ships sekimore-vm on macOS has
//! to notarize everything in it, so it signs vfkit and gvproxy again with its own identity and
//! the hardened runtime, which changes their sha256. The packager writes the new sha256s into one
//! file at a fixed place relative to the real path of the sekimore-vm executable:
//!
//! ```text
//! <name>.app/Contents/MacOS/sekimore-vm
//! <name>.app/Contents/Resources/sekimore-vm/helpers.sha256    "<sha256>  vfkit" per line (sha256sum)
//! ```
//!
//! A helper is then accepted with its pinned sha256 or with the one in the list. Only that place
//! counts: no variable or setting names another list, as whoever can set one could let in any
//! binary. The list counts only when it is a regular file and it and every folder above it are
//! safe ([`safe`]); a helper accepted through the list has to be in a safe place too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where the list is, from the folder of the executable.
pub const RELATIVE: &str = "../Resources/sekimore-vm/helpers.sha256";

/// The list's size limit: a few lines.
const MAX: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packaged {
    /// The list's real path, for the messages.
    pub path: PathBuf,
    /// Helper name (`vfkit`, `gvproxy`) to sha256.
    sums: BTreeMap<String, String>,
}

impl Packaged {
    /// The sha256 the packager gave for `name`.
    pub fn sha256(&self, name: &str) -> Option<&str> {
        self.sums.get(name).map(String::as_str)
    }
}

/// The list next to `exe` (the running sekimore-vm): `Ok(None)` when there is none, an error when
/// there is one that cannot count. A relative `exe` has no fixed place: none.
pub fn load(exe: &Path) -> Result<Option<Packaged>, String> {
    if !exe.is_absolute() {
        return Ok(None);
    }
    // the executable may be reached by a link (a command folder on PATH): its real place counts
    let Ok(real) = std::fs::canonicalize(exe) else {
        return Ok(None);
    };
    let Some(dir) = real.parent() else {
        return Ok(None);
    };
    let Some(contents) = dir.parent() else {
        return Ok(None);
    };
    // RELATIVE without the "..": the path is not resolved through a link that may not be ours
    let path = contents
        .join("Resources")
        .join("sekimore-vm")
        .join("helpers.sha256");
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let refuse = |why: String| {
        Err(format!(
            "{}: {why}; the list of re-signed helpers is not used",
            path.display()
        ))
    };
    if !meta.file_type().is_file() {
        return refuse("not a regular file".into());
    }
    if meta.len() > MAX {
        return refuse(format!("larger than {MAX} bytes"));
    }
    if let Err(why) = safe(&path) {
        return refuse(why);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    match parse(&text) {
        Ok(sums) => Ok(Some(Packaged { path, sums })),
        Err(why) => refuse(why),
    }
}

/// `<sha256>  <name>` per line, as `sha256sum` writes it (a `*` before the name too). Names are
/// plain file names; each once.
pub fn parse(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut sums = BTreeMap::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let bad = || format!("line {}: not \"<sha256>  <name>\"", i + 1);
        let (sha, name) = line.split_once(' ').ok_or_else(bad)?;
        let name = name.trim_start_matches(' ');
        let name = name.strip_prefix('*').unwrap_or(name);
        if !crate::pin::is_sha256(sha)
            || name.is_empty()
            || name.contains(['/', '\\', ' '])
            || name.starts_with('.')
        {
            return Err(bad());
        }
        if sums.insert(name.to_string(), sha.to_string()).is_some() {
            return Err(format!("line {}: {name} a second time", i + 1));
        }
    }
    Ok(sums)
}

/// Whether nobody but root and this user can change what `path` is: the file (after its links)
/// and every folder above it are owned by root or this user, and not writable by others (a
/// sticky folder such as /tmp may be: nobody else can replace what is in it). Group
/// write is allowed only for the system's own groups (root's; on macOS also admin, which owns
/// /Applications): their members can become root anyway.
#[cfg(unix)]
pub fn safe(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // SAFETY: no arguments, cannot fail
    let me = unsafe { libc::getuid() };
    for p in real.ancestors() {
        let m = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let mode = m.mode();
        if m.uid() != 0 && m.uid() != me {
            return Err(format!("{} belongs to another user", p.display()));
        }
        // a sticky folder (/tmp): others may add entries, not rename or remove ours (checked above)
        if m.is_dir() && mode & 0o1000 != 0 {
            continue;
        }
        if mode & 0o002 != 0 {
            return Err(format!("{} is writable by others", p.display()));
        }
        if mode & 0o020 != 0 && !system_group(m.gid()) {
            return Err(format!("{} is writable by its group", p.display()));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn system_group(gid: u32) -> bool {
    gid == 0 || (cfg!(target_os = "macos") && gid == 80)
}

/// Not used off Unix (the packaged helpers are macOS's).
#[cfg(not(unix))]
pub fn safe(_: &Path) -> Result<(), String> {
    Err("not on this system".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const A: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    /// `<tmp>/<n>/X.app/Contents/{MacOS/sekimore-vm, Resources/sekimore-vm/}`, folders 0755.
    fn tree(n: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir()
            .join(format!("sekimore-vm-packaged-{}", std::process::id()))
            .join(n);
        let contents = d.join("X.app/Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::create_dir_all(contents.join("Resources/sekimore-vm")).unwrap();
        let exe = contents.join("MacOS/sekimore-vm");
        std::fs::write(&exe, b"").unwrap();
        // the test folders may come from a umask that leaves group write
        for a in exe.ancestors().skip(1) {
            if a == std::env::temp_dir() {
                break;
            }
            std::fs::set_permissions(a, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (exe, contents.join("Resources/sekimore-vm"))
    }

    /// Whether the test folder itself can pass (a group-writable /tmp does not).
    fn tmp_is_safe() -> bool {
        safe(&std::env::temp_dir()).is_ok()
    }

    #[test]
    fn the_list_beside_the_executable_is_read() {
        if !tmp_is_safe() {
            return;
        }
        let (exe, res) = tree("read");
        assert_eq!(load(&exe), Ok(None));
        std::fs::write(
            res.join("helpers.sha256"),
            format!("{A}  vfkit\n{A} *gvproxy\n"),
        )
        .unwrap();
        let p = load(&exe).unwrap().unwrap();
        assert_eq!(p.sha256("vfkit"), Some(A));
        assert_eq!(p.sha256("gvproxy"), Some(A));
        assert_eq!(p.sha256("openvmm"), None);
        // reached by a link from a command folder: the real place counts
        let link = exe
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("bin-link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        assert_eq!(load(&link).unwrap().unwrap().sha256("vfkit"), Some(A));
        // a relative path has no fixed place
        assert_eq!(load(Path::new("sekimore-vm")), Ok(None));
    }

    #[test]
    fn a_list_others_can_change_is_refused() {
        if !tmp_is_safe() {
            return;
        }
        let (exe, res) = tree("unsafe");
        let list = res.join("helpers.sha256");
        std::fs::write(&list, format!("{A}  vfkit\n")).unwrap();
        std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o646)).unwrap();
        let e = load(&exe).unwrap_err();
        assert!(
            e.contains("writable by others") && e.contains("is not used"),
            "{e}"
        );
        std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&exe).is_ok());
        // a folder above it that its group can write (the user's own group is not the system's)
        std::fs::set_permissions(&res, std::fs::Permissions::from_mode(0o775)).unwrap();
        let e = load(&exe).unwrap_err();
        assert!(e.contains("writable by its group"), "{e}");
        std::fs::set_permissions(&res, std::fs::Permissions::from_mode(0o755)).unwrap();
        // a link in its place: whoever made it chose the file
        std::fs::remove_file(&list).unwrap();
        let elsewhere = res.join("elsewhere");
        std::fs::write(&elsewhere, format!("{A}  vfkit\n")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &list).unwrap();
        assert!(load(&exe).unwrap_err().contains("not a regular file"));
        std::fs::remove_file(&list).unwrap();
        // too large
        std::fs::write(&list, "x".repeat(5000)).unwrap();
        assert!(load(&exe).unwrap_err().contains("larger than"));
    }

    #[test]
    fn lines_that_are_not_sha256sum_are_refused() {
        assert_eq!(parse("").unwrap().len(), 0);
        assert!(parse(&format!("{A}  vfkit\n\n{A}  gvproxy")).is_ok());
        for bad in [
            format!("{}  vfkit", A.to_uppercase()),
            format!("{}  vfkit", &A[1..]),
            format!("{A}  ../vfkit"),
            format!("{A}  sub/vfkit"),
            format!("{A}  .vfkit"),
            format!("{A}  "),
            A.to_string(),
            format!("{A}  vfkit\n{A}  vfkit"),
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }
}
