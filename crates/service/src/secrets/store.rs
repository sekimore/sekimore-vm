//! Where a token is kept: the key store of the system, never a plain file.
//!
//! | System | Where | |
//! |---|---|---|
//! | macOS | the login Keychain | a build with another signature is asked for once more |
//! | Windows | the Credential Manager | at most [`MAX`] bytes, which is Windows' own limit |
//! | others | the daemon's memory | gone with `down` |

use std::collections::BTreeMap;
use std::sync::Mutex;

use zeroize::Zeroizing;

pub type Value = Zeroizing<Vec<u8>>;

/// The longest value: `CRED_MAX_CREDENTIAL_BLOB_SIZE`. The same everywhere, so that a token which
/// is kept on one system is on the others.
pub const MAX: usize = 2560;

/// `key` is `<name>@<host>`. An error is text for the person, without the value.
pub trait Store: Send + Sync {
    /// In a sentence: "kept in ...".
    fn place(&self) -> &'static str;
    /// Whether the values are there after the daemon ended.
    fn lasts(&self) -> bool;
    fn put(&self, key: &str, value: &Value) -> Result<(), String>;
    fn get(&self, key: &str) -> Result<Option<Value>, String>;
    fn remove(&self, key: &str) -> Result<(), String>;
}

#[derive(Default)]
pub struct Memory(Mutex<BTreeMap<String, Value>>);

impl Store for Memory {
    fn place(&self) -> &'static str {
        "the daemon's memory until sekimore-vm down"
    }

    fn lasts(&self) -> bool {
        false
    }

    fn put(&self, key: &str, value: &Value) -> Result<(), String> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.insert(key.into(), value.clone());
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<Value>, String> {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        Ok(g.get(key).cloned())
    }

    fn remove(&self, key: &str) -> Result<(), String> {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.remove(key);
        Ok(())
    }
}

/// That of this system.
pub fn system() -> Box<dyn Store> {
    #[cfg(target_os = "macos")]
    return Box::new(mac::Keychain);
    #[cfg(windows)]
    return Box::new(win::Credentials);
    #[cfg(not(any(target_os = "macos", windows)))]
    Box::<Memory>::default()
}

/// Under what the entries are, in the system's own list of them.
#[cfg(any(target_os = "macos", windows))]
const SERVICE: &str = "sekimore-vm";

#[cfg(target_os = "macos")]
mod mac {
    use security_framework::base::Error;
    use security_framework::passwords;

    use super::{Store, Value, SERVICE};

    /// `errSecItemNotFound`
    const NOT_FOUND: i32 = -25300;

    pub struct Keychain;

    fn text(e: Error) -> String {
        format!("the Keychain: {e}")
    }

    impl Store for Keychain {
        fn place(&self) -> &'static str {
            "the Keychain"
        }

        fn lasts(&self) -> bool {
            true
        }

        fn put(&self, key: &str, value: &Value) -> Result<(), String> {
            passwords::set_generic_password(SERVICE, key, value).map_err(text)
        }

        fn get(&self, key: &str) -> Result<Option<Value>, String> {
            match passwords::get_generic_password(SERVICE, key) {
                Ok(v) => Ok(Some(v.into())),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(text(e)),
            }
        }

        fn remove(&self, key: &str) -> Result<(), String> {
            match passwords::delete_generic_password(SERVICE, key) {
                Err(e) if e.code() != NOT_FOUND => Err(text(e)),
                _ => Ok(()),
            }
        }
    }
}

#[cfg(windows)]
mod win {
    use std::io;

    use windows_sys::Win32::Foundation::ERROR_NOT_FOUND;
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };
    use zeroize::Zeroize;

    use super::{Store, Value, MAX, SERVICE};

    pub struct Credentials;

    fn target(key: &str) -> Vec<u16> {
        format!("{SERVICE}:{key}\0").encode_utf16().collect()
    }

    fn failed() -> io::Error {
        io::Error::last_os_error()
    }

    fn text(e: io::Error) -> String {
        format!("the Credential Manager: {e}")
    }

    impl Store for Credentials {
        fn place(&self) -> &'static str {
            "the Credential Manager"
        }

        fn lasts(&self) -> bool {
            true
        }

        fn put(&self, key: &str, value: &Value) -> Result<(), String> {
            let size = u32::try_from(value.len())
                .ok()
                .filter(|n| *n as usize <= MAX);
            let size = size.ok_or(format!("longer than {MAX} bytes"))?;
            let (mut name, mut blob) = (target(key), value.clone());
            let mut user: Vec<u16> = format!("{key}\0").encode_utf16().collect();
            // SAFETY: a struct of integers and pointers, for which all zeros is a value.
            let mut c: CREDENTIALW = unsafe { std::mem::zeroed() };
            c.Type = CRED_TYPE_GENERIC;
            c.TargetName = name.as_mut_ptr();
            c.UserName = user.as_mut_ptr();
            c.CredentialBlobSize = size;
            c.CredentialBlob = blob.as_mut_ptr();
            // this computer only, never a roaming profile
            c.Persist = CRED_PERSIST_LOCAL_MACHINE;
            // SAFETY: what `c` points to lives until after the call, which copies it.
            match unsafe { CredWriteW(&c, 0) } {
                0 => Err(text(failed())),
                _ => Ok(()),
            }
        }

        fn get(&self, key: &str) -> Result<Option<Value>, String> {
            let (name, mut c) = (target(key), std::ptr::null_mut::<CREDENTIALW>());
            // SAFETY: a string with its end, and a place for one pointer.
            if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut c) } == 0 {
                let e = failed();
                return match e.raw_os_error() {
                    Some(n) if n as u32 == ERROR_NOT_FOUND => Ok(None),
                    _ => Err(text(e)),
                };
            }
            // SAFETY: the call succeeded, so `c` is one credential until CredFree, and nobody else
            // has it.
            unsafe {
                let (p, n) = ((*c).CredentialBlob, (*c).CredentialBlobSize as usize);
                let blob: &mut [u8] = match p.is_null() {
                    true => &mut [],
                    false => std::slice::from_raw_parts_mut(p, n),
                };
                let v = Value::new(blob.to_vec());
                blob.zeroize();
                CredFree(c.cast());
                Ok(Some(v))
            }
        }

        fn remove(&self, key: &str) -> Result<(), String> {
            let name = target(key);
            // SAFETY: a string with its end.
            if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
                let e = failed();
                if e.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
                    return Err(text(e));
                }
            }
            Ok(())
        }
    }
}
