//! Whether one path is in another, by the folders they name and not only by how they are written:
//! a mount, a share of this machine or a firmlink of macOS gives a folder a second path that no
//! `canonicalize` turns into the first.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::{names::fold, os};

/// The nearest folder that is there, by its number, and what of the path comes after it.
type Key = ((u64, u64), String);

fn key(p: &Path) -> Option<Key> {
    p.ancestors().find_map(|a| {
        let rest = p.strip_prefix(a).ok()?;
        Some((os::number(a).ok()?, fold(&rest.to_string_lossy())))
    })
}

fn folded(p: &Path) -> PathBuf {
    fold(&p.to_string_lossy()).into()
}

/// The path of `p` from `dir` on, or None if it is not in there. Letter case does not count.
pub fn under<'a>(p: &'a Path, dir: &Path) -> Option<Vec<&'a OsStr>> {
    let (text, id) = (folded(dir), key(dir));
    let mut rest = Vec::new();
    for a in p.ancestors() {
        if folded(a) == text || id.is_some() && key(a) == id {
            rest.reverse();
            return Some(rest);
        }
        rest.extend(a.file_name());
    }
    None
}

/// Whether `p` is `dir` or in it.
pub fn within(p: &Path, dir: &Path) -> bool {
    if under(p, dir).is_some() {
        return true;
    }
    // /Users is /System/Volumes/Data/Users, too, and only that path has the folder's other parents
    let Some(rest) = cfg!(target_os = "macos")
        .then(|| p.strip_prefix("/").ok())
        .flatten()
    else {
        return false;
    };
    let other = Path::new("/System/Volumes/Data").join(rest);
    key(&other) == key(p) && under(&other, dir).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn a_path_is_in_another_by_its_text() {
        let d = TestDir::new();
        for (p, dir, want) in [
            ("a/b", "a", true),
            ("a", "a", true),
            ("A/b", "a", true),
            ("a", "a/b", false),
            ("ab", "a", false),
        ] {
            assert_eq!(within(&d.join(p), &d.join(dir)), want, "{p} {dir}");
        }
        let p = d.join("a/b/c");
        assert_eq!(under(&p, &d.join("a")).unwrap(), ["b", "c"]);
    }

    /// Two file systems number their folders alike.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_same_number_on_another_disk_is_another_folder() {
        let (a, b) = (os::number("/proc".as_ref()), os::number("/sys".as_ref()));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.1, b.1);
        assert!(a != b && !within(Path::new("/sys/x"), Path::new("/proc")));
    }

    /// The same with a second path to the folder, which is what each system has of it.
    #[test]
    fn a_path_is_in_another_by_the_folder_it_names() {
        let d = TestDir::new();
        let top = d.canonicalize().unwrap();
        let Some(second) = second_path(&top) else {
            return;
        };
        std::fs::create_dir_all(top.join("home/work")).unwrap();
        std::fs::create_dir_all(top.join("else")).unwrap();
        for (p, dir, want) in [
            ("home", "home", true),
            ("home/work", "home", true),
            // not there yet
            ("home/new/x", "home", true),
            ("home/new/x", "home/new", true),
            ("home/NEW/x", "home/new", true),
            ("home", "home/work", false),
            ("home/new", "home/other", false),
            ("else", "home", false),
        ] {
            assert_eq!(within(&second.join(p), &top.join(dir)), want, "{p} {dir}");
            assert_eq!(within(&top.join(p), &second.join(dir)), want, "{p} {dir}");
        }
        let p = second.join("home/work/x");
        assert_eq!(under(&p, &top.join("home")).unwrap(), ["work", "x"]);
        // every folder above it holds it
        for up in second.ancestors().filter(|p| p.is_dir()) {
            assert!(within(&top, up), "{}", up.display());
        }
    }

    use crate::testdir::second_path;
}
