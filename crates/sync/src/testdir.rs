//! A folder for one test, removed at its end.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub struct TestDir(PathBuf);

impl TestDir {
    #[allow(clippy::new_without_default)]
    pub fn new() -> TestDir {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("sekimore-sync-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&p).expect("a test folder");
        TestDir(p)
    }
}

impl std::ops::Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Another path to `dir`, a full one without links, that is not made into the first by following
/// links. None where this system has none that a test could use.
pub fn second_path(dir: &Path) -> Option<PathBuf> {
    let second = if cfg!(target_os = "macos") {
        Path::new("/System/Volumes/Data").join(dir.strip_prefix("/").ok()?)
    } else if cfg!(windows) {
        let text = dir.to_str()?;
        let (drive, rest) = text.trim_start_matches(r"\\?\").split_once(':')?;
        format!(r"\\localhost\{drive}$\{}", rest.trim_start_matches('\\')).into()
    } else {
        // needs a mount: "<dir>:<where it is, too>"
        let both = std::env::var("SVM_TEST_SECOND_PATH").ok()?;
        let (a, b) = both.split_once(':')?;
        Path::new(b).join(dir.strip_prefix(a).ok()?)
    };
    if !second.is_dir() {
        // an administrator's share, which not every machine gives
        assert!(std::env::var_os("CI").is_none(), "no {}", second.display());
        return None;
    }
    let second = second.canonicalize().expect("a folder");
    assert_ne!(second, dir);
    Some(second)
}
