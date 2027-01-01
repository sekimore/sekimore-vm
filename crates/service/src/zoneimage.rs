//! A named zone VM's disk: a copy of the zone image, made at its first start.
//!
//! The image is `<disks>/image/zone/` ([`crate::config::Paths::zone_image`]): `disk.raw` and, when
//! the image boots directly, `boot/`. The copy goes to a temporary name and takes its place at the
//! end, so a start cut short leaves no half disk. Where the file system can (APFS), the copy is a
//! clone and takes no room until the VM writes.

use std::fs;
use std::path::Path;

use crate::config::Paths;

fn at(p: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

/// Makes the disk of the named zone VM `id` when it has none, and grows it to `disk_mib` when that
/// is more than it has. A disk that is there is not replaced.
pub fn make_disk(paths: &Paths, id: &str, disk_mib: Option<u64>) -> Result<(), String> {
    let dir = paths.disks.join(id);
    let disk = paths.disk(id);
    if !disk.is_file() {
        let image = paths.zone_image();
        let from = image.join("disk.raw");
        if !from.is_file() {
            return Err(format!(
                "no zone image at {}: a named zone VM's disk is made from it (the build puts it there)",
                from.display()
            ));
        }
        if cfg!(unix) {
            crate::sys::private_dir(&dir).map_err(at(&dir))?;
        } else {
            fs::create_dir_all(&dir).map_err(at(&dir))?;
        }
        let boot = image.join("boot");
        if boot.is_dir() {
            let to = paths.boot(id);
            let new = dir.join("boot.new");
            let _ = fs::remove_dir_all(&new);
            fs::create_dir_all(&new).map_err(at(&new))?;
            for e in fs::read_dir(&boot).map_err(at(&boot))? {
                let e = e.map_err(at(&boot))?;
                if e.file_type().map_err(at(&e.path()))?.is_file() {
                    fs::copy(e.path(), new.join(e.file_name())).map_err(at(&e.path()))?;
                }
            }
            let _ = fs::remove_dir_all(&to);
            fs::rename(&new, &to).map_err(at(&to))?;
        }
        let tmp = dir.join("disk.raw.new");
        fs::copy(&from, &tmp).map_err(at(&tmp))?;
        fs::rename(&tmp, &disk).map_err(at(&disk))?;
    }
    if let Some(mib) = disk_mib {
        let f = fs::OpenOptions::new()
            .write(true)
            .open(&disk)
            .map_err(at(&disk))?;
        let want = mib << 20;
        if f.metadata().map_err(at(&disk))?.len() < want {
            crate::sys::make_sparse(&f).map_err(at(&disk))?;
            f.set_len(want).map_err(at(&disk))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sekimore_vm_sync::testdir::TestDir;

    fn paths(d: &TestDir) -> Paths {
        let h = d.join("home");
        Paths::from_lookup(|k| match k {
            "SEKIMORE_VM_HOME" => Some(h.clone()),
            _ => None,
        })
        .unwrap()
    }

    #[test]
    fn the_first_start_copies_the_image_and_later_ones_keep_the_disk() {
        let d = TestDir::new();
        let p = paths(&d);
        let e = make_disk(&p, "z2", None).unwrap_err();
        assert!(e.contains("no zone image at"), "{e}");
        assert!(!p.disks.join("z2").exists());
        let img = p.zone_image();
        fs::create_dir_all(img.join("boot")).unwrap();
        fs::write(img.join("disk.raw"), b"image").unwrap();
        fs::write(img.join("boot").join("boot.json"), b"{}").unwrap();
        make_disk(&p, "z2", Some(1)).unwrap();
        assert_eq!(fs::metadata(p.disk("z2")).unwrap().len(), 1 << 20);
        assert_eq!(&fs::read(p.disk("z2")).unwrap()[..5], b"image");
        assert!(p.boot("z2").join("boot.json").is_file());
        // what the VM wrote stays
        fs::write(p.disk("z2"), b"mine").unwrap();
        make_disk(&p, "z2", None).unwrap();
        assert_eq!(fs::read(p.disk("z2")).unwrap(), b"mine");
        assert!(!p.disks.join("z2").join("disk.raw.new").exists());
    }
}
