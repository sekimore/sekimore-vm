//! The approval key and what it signs: sekimore-gw's "approved rules v1" message.
//!
//! The key is a file open to the user only. That keeps it from every VM and from other users, not
//! from another program of the same user, who can approve as well. The system's key store (the
//! macOS Keychain) would not change that before the program has a stable signature.

use std::io::{self, Read};
use std::path::Path;

use base64::prelude::{Engine, BASE64_STANDARD};
use ed25519_dalek::{Signer, SigningKey};

use crate::Zone;

const FORMAT: &[u8] = b"sekimore-gw approved rules v1";

pub struct Key(SigningKey);

impl Key {
    pub fn from_seed(seed: &[u8; 32]) -> Key {
        Key(SigningKey::from_bytes(seed))
    }

    /// `None` when there is none yet. One that cannot be read, or that others can read or change,
    /// is an error, not replaced: whoever could write it may know it.
    pub fn load(file: &Path) -> io::Result<Option<Key>> {
        let mut o = std::fs::OpenOptions::new();
        o.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let f = match o.open(file) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        only_ours(&f)?;
        let mut b = Vec::new();
        f.take(33).read_to_end(&mut b)?;
        let seed: [u8; 32] = b
            .try_into()
            .map_err(|_| io::Error::other("not an approval key (32 bytes)"))?;
        Ok(Some(Key::from_seed(&seed)))
    }

    /// The key, made now if there is none. Its folder must be open to the user only.
    pub fn load_or_create(file: &Path) -> io::Result<Key> {
        if let Some(k) = Key::load(file)? {
            return Ok(k);
        }
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|e| io::Error::other(e.to_string()))?;
        // whole or not at all: a half-written key would be refused for ever
        crate::store::write(file, &seed)?;
        Ok(Key::from_seed(&seed))
    }

    /// As the gateway's configuration has it.
    pub fn public(&self) -> String {
        format!(
            "ed25519:{}",
            BASE64_STANDARD.encode(self.0.verifying_key().as_bytes())
        )
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.0.sign(message).to_bytes()
    }
}

/// On Windows the folder's access list is what the file has (`private_dir`).
#[cfg(not(unix))]
fn only_ours(_: &std::fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn only_ours(f: &std::fs::File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    // SAFETY: takes nothing and cannot fail.
    let me = unsafe { libc::geteuid() };
    if !m.is_file() || m.uid() != me || m.mode() & 0o077 != 0 {
        return Err(io::Error::other(format!(
            "not a file of this user alone (mode {:o}): others may know the key. Remove it and approve again",
            m.mode() & 0o777
        )));
    }
    Ok(())
}

/// What one signature says: these rules, for this zone on this wire, once.
pub struct Statement<'a> {
    pub zone: &'a Zone,
    pub instance: &'a str,
    pub token: &'a str,
    pub approval_id: &'a str,
    pub project: &'a str,
    pub caller_keys: &'a [String],
    pub config: &'a [u8],
    pub settings: &'a [u8],
}

impl Statement<'_> {
    /// Every field after its length, 8 bytes, the highest first.
    pub fn message(&self) -> Vec<u8> {
        let z = self.zone;
        let n = self.caller_keys.len().to_string();
        let mut fields: Vec<&[u8]> = vec![FORMAT];
        fields.extend(
            [
                z.name.as_str(),
                &z.mac,
                &z.address,
                &z.peer_mac,
                &z.peer_address,
                self.instance,
                self.token,
                self.approval_id,
                self.project,
                if z.trusted { "true" } else { "false" },
                &n,
            ]
            .map(|s: &str| s.as_bytes()),
        );
        fields.extend(self.caller_keys.iter().map(|k| k.as_bytes()));
        fields.extend([self.config, self.settings]);
        let mut out = Vec::new();
        for f in fields {
            out.extend_from_slice(&(f.len() as u64).to_be_bytes());
            out.extend_from_slice(f);
        }
        out
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_key_others_can_read_is_refused_and_no_link_is_followed() {
        let d = std::env::temp_dir().join(format!("sva-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (key, bait) = (d.join("key"), d.join("bait"));
        std::fs::write(&bait, "as it was").unwrap();
        std::os::unix::fs::symlink(&bait, d.join("key.new")).unwrap();
        let k = Key::load_or_create(&key).unwrap();
        assert_eq!(std::fs::read(&bait).unwrap(), b"as it was");
        let m = std::fs::symlink_metadata(&key).unwrap();
        assert!(m.is_file() && m.permissions().mode() & 0o777 == 0o600);
        assert_eq!(Key::load(&key).unwrap().unwrap().public(), k.public());
        for mode in [0o666, 0o640, 0o604] {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(Key::load(&key).is_err(), "{mode:o}");
            assert!(Key::load_or_create(&key).is_err(), "{mode:o}");
        }
        std::fs::remove_file(&key).unwrap();
        std::fs::set_permissions(&bait, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&bait, [1; 32]).unwrap();
        std::os::unix::fs::symlink(&bait, &key).unwrap();
        assert!(Key::load(&key).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
