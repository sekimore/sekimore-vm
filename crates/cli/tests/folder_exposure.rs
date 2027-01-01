//! A folder to sync is writable from the zone: `config` refuses one that is, contains or is inside
//! the runtime's home, the approvals, the disks or the host config, whatever path names it (a link,
//! another letter case on macOS). Checked at the CLI's exit: the code, the one line, nothing set.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use sekimore_vm_sync::testdir::TestDir;

struct World {
    d: TestDir,
}

const KEY: &str = "projects.shop.folders.work.host";

impl World {
    fn new() -> World {
        let d = TestDir::new();
        // the runtime's home is outside the person's own home, so the person's home does not decide
        for p in [
            "u",
            "run/state/approvals",
            "run/disks",
            "cfg",
            "shop",
            "run/state/deep/er",
        ] {
            std::fs::create_dir_all(d.join(p)).unwrap();
        }
        std::os::unix::fs::symlink(d.join("run"), d.join("to-parent")).unwrap();
        std::os::unix::fs::symlink(d.join("run/state"), d.join("to-home")).unwrap();
        std::os::unix::fs::symlink(d.join("run/state/deep"), d.join("to-deep")).unwrap();
        World { d }
    }

    /// Exit code, stdout, stderr.
    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_sekimore-vm"))
            .args(args)
            .env("HOME", self.d.join("u"))
            .env("SEKIMORE_VM_HOME", self.d.join("run/state"))
            .env("SEKIMORE_VM_DISKS", self.d.join("run/disks"))
            .env("SEKIMORE_VM_CONFIG", self.d.join("cfg/config.toml"))
            .env_remove("XDG_CONFIG_HOME")
            .current_dir(self.d.join("u"))
            .output()
            .unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (o.status.code().unwrap(), text(o.stdout), text(o.stderr))
    }

    /// Refused: exit 1, nothing on stdout, one line that names the folder and what it would
    /// expose, and nothing is set.
    #[track_caller]
    fn refused(&self, folder: &Path, exposed: &Path) {
        let f = folder.to_str().unwrap();
        for args in [
            vec!["config", KEY, f],
            vec!["config", "shop.folders.work", f],
        ] {
            let (code, out, err) = self.cli(&args);
            assert_eq!((code, out.as_str()), (1, ""), "{args:?}: {err}");
            assert_eq!(err.lines().count(), 1, "{err}");
            assert!(err.contains(&format!("{f} is not synced")), "{f}: {err}");
            let exposed = match exposed.canonicalize() {
                Ok(e) => e,
                // a file that is not there yet: its folder, as it is named
                Err(_) => exposed
                    .parent()
                    .unwrap()
                    .canonicalize()
                    .unwrap()
                    .join(exposed.file_name().unwrap()),
            };
            assert!(
                err.to_lowercase()
                    .contains(&exposed.to_str().unwrap().to_lowercase()),
                "{f} must name {}: {err}",
                exposed.display()
            );
            let (code, out, _) = self.cli(&["config", KEY]);
            assert_eq!(code, 1, "it is set: {out}");
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.d.join(rel)
    }
}

#[test]
fn a_folder_that_is_or_holds_the_runtime_is_refused_at_the_cli() {
    let w = World::new();
    let home = w.p("run/state");
    let approvals = w.p("run/state/approvals");
    let disks = w.p("run/disks");
    // the home itself, a parent of it, a link to a parent, a link to the home, and paths through them
    w.refused(&home, &home);
    w.refused(&w.p("run"), &home);
    w.refused(&w.p("to-parent"), &home);
    w.refused(&w.p("to-home"), &home);
    w.refused(&w.p("to-parent/state"), &home);
    w.refused(&w.p("to-parent/../run"), &home);
    // inside it: what is there, what is not there yet, by a link
    w.refused(&approvals, &home);
    w.refused(&w.p("run/state/deep/er"), &home);
    w.refused(&w.p("run/state/not/yet"), &home);
    w.refused(&w.p("to-deep/er"), &home);
    // the disks, and the folder of the host config
    w.refused(&disks, &disks);
    w.refused(&w.p("cfg"), &w.p("cfg/config.toml"));
    // a folder beside all of them is taken
    let shop = w.p("shop");
    let (code, out, err) = w.cli(&["config", KEY, shop.to_str().unwrap()]);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
}

/// The same folders by another letter case: the folder of a case-insensitive file system is the
/// same one (macOS), also when the last parts are not there yet.
#[test]
#[cfg(target_os = "macos")]
fn other_letter_case_is_the_same_folder() {
    let w = World::new();
    let home = w.p("run/state");
    let upper = |rel: &str| {
        let base = w.d.join("");
        let base = base.to_str().unwrap().to_owned();
        PathBuf::from(format!("{base}{}", rel.to_uppercase()))
    };
    w.refused(&upper("run/state"), &home);
    w.refused(&upper("run"), &home);
    w.refused(&upper("to-parent"), &home);
    w.refused(&upper("run/state/approvals"), &home);
    w.refused(&upper("run/state/not/yet"), &home);
    w.refused(&upper("run/disks"), &w.p("run/disks"));
}
