//! Which images: `third_party/vm-images/pin.json`, compiled in. Only a test build (the feature
//! `test-support`) reads another file from `SEKIMORE_VM_IMAGES_PIN` (the mock registry): in a
//! product an environment variable must not change which gw image runs.

use std::path::Path;

use serde::Deserialize;

const COMPILED: &str = include_str!("../../../../third_party/vm-images/pin.json");
/// Far above any disk of ours.
const FILE_MAX: u64 = 256 << 30;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    /// `ghcr.io`; `http://127.0.0.1:<port>` and the like only for a registry on this computer
    pub registry: String,
    pub repository: String,
    pub version: String,
    /// The sekimore-vm commit the images were made from.
    pub made_from: String,
    pub targets: Vec<Target>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// `<arch>-<os>`, as [`this_target`]
    pub target: String,
    /// For people: the tag the manifest had when it was pinned. Never used to fetch.
    pub tag: String,
    pub manifest: String,
    pub files: Vec<File>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    /// The layer's `org.opencontainers.image.title`: `gw/disk.raw.zst`, `gw/boot/vmlinuz`, ...
    pub title: String,
    pub media_type: String,
    /// The blob's digest and size.
    pub blob: String,
    pub size: u64,
    /// `zstd`, or none: the blob is the file.
    #[serde(default)]
    pub compression: Option<String>,
    /// The file's, after decompression.
    pub sha256: String,
    pub raw_size: u64,
    /// What it takes written sparse: its 64 KiB blocks that are not all zeros.
    pub data_size: u64,
}

impl File {
    /// Its path once decompressed: the title without `.zst`.
    pub fn path(&self) -> &str {
        match self.compression {
            Some(_) => self.title.strip_suffix(".zst").unwrap_or(&self.title),
            None => &self.title,
        }
    }
}

/// The target of this build of sekimore-vm.
pub fn this_target() -> String {
    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS)
}

/// The pin in force: the compiled one, or in a test build the file `SEKIMORE_VM_IMAGES_PIN` names.
pub fn current() -> Result<Pin, String> {
    #[cfg(any(test, feature = "test-support"))]
    let other = std::env::var_os("SEKIMORE_VM_IMAGES_PIN");
    #[cfg(not(any(test, feature = "test-support")))]
    let other: Option<std::ffi::OsString> = None;
    match other {
        Some(f) => {
            let p = Path::new(&f);
            let text = std::fs::read_to_string(p)
                .map_err(|e| format!("SEKIMORE_VM_IMAGES_PIN: {}: {e}", p.display()))?;
            parse(&text).map_err(|e| format!("SEKIMORE_VM_IMAGES_PIN: {}: {e}", p.display()))
        }
        None => parse(COMPILED).map_err(|e| format!("the compiled image pin: {e}")),
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `sha256:<64 lowercase hex>`; the hex.
pub fn digest_hex(d: &str) -> Option<&str> {
    d.strip_prefix("sha256:").filter(|h| is_hex64(h))
}

/// Where a title may go: `gw/...`, `zone/...` or a file at the top; plain names only.
fn valid_title(t: &str) -> bool {
    let parts: Vec<&str> = t.split('/').collect();
    t.len() <= 128
        && parts.len() <= 3
        && parts.iter().all(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        })
        && match parts[..] {
            [_] => true,
            [vm, _] => vm == "gw" || vm == "zone",
            [vm, "boot", _] => vm == "gw" || vm == "zone",
            _ => false,
        }
}

/// `ghcr.io`, or plain HTTP on this computer: `http://127.0.0.1:<port>`, `http://localhost:<port>`.
pub fn base_url(registry: &str) -> Result<String, String> {
    if let Some(rest) = registry.strip_prefix("http://") {
        let host = rest.rsplit_once(':').map_or(rest, |(h, _)| h);
        return match host {
            "127.0.0.1" | "localhost" | "[::1]" if !rest.contains('/') => Ok(registry.into()),
            _ => Err(format!(
                "registry {registry}: plain http only to this computer"
            )),
        };
    }
    let ok = !registry.is_empty()
        && registry
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-:".contains(&b));
    match ok {
        true => Ok(format!("https://{registry}")),
        false => Err(format!("registry {registry}: not a host name")),
    }
}

pub fn parse(text: &str) -> Result<Pin, String> {
    let p: Pin = serde_json::from_str(text).map_err(|e| e.to_string())?;
    base_url(&p.registry)?;
    let repo_ok = p.repository.split('/').count() >= 2
        && p.repository.split('/').all(|c| {
            !c.is_empty()
                && c.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        });
    if !repo_ok {
        return Err(format!(
            "repository {}: not a repository name",
            p.repository
        ));
    }
    for t in &p.targets {
        let at = |why: String| format!("target {}: {why}", t.target);
        if digest_hex(&t.manifest).is_none() {
            return Err(at(format!("manifest {}: not a sha256 digest", t.manifest)));
        }
        if p.targets.iter().filter(|o| o.target == t.target).count() > 1 {
            return Err(at("twice".into()));
        }
        let mut paths: Vec<&str> = Vec::new();
        for f in &t.files {
            let at = |why: &str| at(format!("{}: {why}", f.title));
            if !valid_title(&f.title) {
                return Err(at("not a path an image may have"));
            }
            if digest_hex(&f.blob).is_none() || !is_hex64(&f.sha256) {
                return Err(at("a digest that is not sha256"));
            }
            match f.compression.as_deref() {
                None => {
                    if f.size != f.raw_size || f.sha256 != f.blob["sha256:".len()..] {
                        return Err(at("not compressed, yet its blob is not the file"));
                    }
                }
                Some("zstd") if f.title.ends_with(".zst") && f.title.len() > 4 => {}
                Some(_) => return Err(at("compression: only zstd, with a title ending .zst")),
            }
            if f.size == 0 || f.size > FILE_MAX || f.raw_size > FILE_MAX || f.data_size > f.raw_size
            {
                return Err(at("sizes out of range"));
            }
            if paths.contains(&f.path()) {
                return Err(at("twice"));
            }
            paths.push(f.path());
        }
        for need in ["gw/disk.raw", "zone/disk.raw"] {
            if !paths.contains(&need) {
                return Err(at(format!("no {need}")));
            }
        }
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_pin_reads() {
        let p = parse(COMPILED).unwrap();
        assert_eq!(p.registry, "ghcr.io");
        assert_eq!(p.repository, "sekimore/vm-images");
    }

    #[test]
    fn titles() {
        for t in [
            "gw/disk.raw.zst",
            "gw/boot/vmlinuz",
            "zone/boot/initrd.img",
            "licences.tsv",
        ] {
            assert!(valid_title(t), "{t}");
        }
        for t in [
            "../x",
            "gw/../x",
            "/gw/disk.raw",
            "other/disk.raw",
            "gw/x/y",
            "gw/boot/a/b",
            "gw/.hidden",
            "gw//x",
            "GW/disk.raw",
            "gw\\disk.raw",
        ] {
            assert!(!valid_title(t), "{t}");
        }
    }

    #[test]
    fn registries() {
        assert_eq!(base_url("ghcr.io").unwrap(), "https://ghcr.io");
        assert_eq!(
            base_url("http://127.0.0.1:5000").unwrap(),
            "http://127.0.0.1:5000"
        );
        for r in [
            "http://example.com",
            "http://127.0.0.1:5/x",
            "https://ghcr.io",
            "",
            "a b",
        ] {
            assert!(base_url(r).is_err(), "{r}");
        }
    }
}
