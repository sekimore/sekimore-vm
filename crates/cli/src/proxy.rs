//! `sekimore-vm proxy`: the password for the upstream proxy of the person's settings, and whether
//! the gateway reaches the proxy. The password is not tried by that. Which proxy it is stands in the settings, and `up` puts it in force.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::process::ExitCode;

use base64::prelude::{Engine, BASE64_STANDARD};
use sekimore_vm_api::{ProxyPassword, ProxyPasswordKept, PATH_PROXY_PASSWORD};
use sekimore_vm_approve::review::safe;
use sekimore_vm_approve::Gateway;
use sekimore_vm_service::config::Paths;
use sekimore_vm_service::secrets::proxy::{self, Proxy};
use zeroize::Zeroizing;

use crate::approve::{way, Rest};
use crate::{fail, tty};

pub const USAGE: &str = "       sekimore-vm proxy password [--forget]
       sekimore-vm proxy check";

/// One more than a password can have, and its end.
const MAX_LINE: usize = 1026;

pub fn main(paths: &Paths, args: &[String]) -> ExitCode {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match args[..] {
        ["password"] => password(paths),
        ["password", "--forget"] => forget(paths),
        ["check"] => configured(paths).and_then(|p| check(paths, &p)),
        _ => {
            eprintln!("usage:\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail("proxy", e),
    }
}

fn configured(paths: &Paths) -> Result<Proxy, String> {
    proxy::read(paths)?.ok_or_else(|| {
        "no upstream proxy: sekimore-vm config proxy.url http://proxy.example:8080".into()
    })
}

fn password(paths: &Paths) -> Result<(), String> {
    let p = configured(paths)?;
    let Some(user) = &p.user else {
        return Err(
            "the proxy of the host config has no user (proxy.user), so it gets no password".into(),
        );
    };
    let v = match std::io::stdin().is_terminal() {
        true => {
            let v = typed(
                &format!("password of {} at {}: ", safe(user), safe(&p.url)),
                MAX_LINE,
            );
            println!();
            v?
        }
        false => line(&mut std::io::stdin().lock(), MAX_LINE)?,
    };
    if v.is_empty() {
        return Err("no password, nothing changed".into());
    }
    let r = send(paths, Some(Zeroizing::new(BASE64_STANDARD.encode(&*v))))?;
    println!("kept in {}", safe(&r.place));
    if let Some(e) = r.gateway {
        println!(
            "the gateway may still use the one before ({}): sekimore-vm restart gw",
            safe(&e)
        );
    }
    match in_force(paths, &p) {
        Ok(true) => check(paths, &p),
        _ => {
            println!("the proxy counts from the next up");
            Ok(())
        }
    }
}

fn forget(paths: &Paths) -> Result<(), String> {
    configured(paths)?;
    let r = send(paths, None)?;
    match r.before {
        true => println!("the password is no longer in {}", safe(&r.place)),
        false => println!("no password was kept"),
    }
    match r.gateway {
        Some(e) => Err(format!(
            "the gateway may still use it ({}): sekimore-vm restart gw",
            safe(&e)
        )),
        None => Ok(()),
    }
}

fn send(paths: &Paths, v: Option<Zeroizing<String>>) -> Result<ProxyPasswordKept, String> {
    Rest(paths).post(PATH_PROXY_PASSWORD, &ProxyPassword { value_base64: v })
}

/// The gateway goes out through the proxy of the settings.
fn in_force(paths: &Paths, p: &Proxy) -> Result<bool, String> {
    let w = way(paths)?;
    Ok(w["url"] == p.url.as_str() && w["user"].as_str() == p.user.as_deref())
}

fn check(paths: &Paths, p: &Proxy) -> Result<(), String> {
    if !in_force(paths, p)? {
        return Err(
            "the gateway was not told of the proxy in your settings: sekimore-vm up".into(),
        );
    }
    match Rest(paths).call("POST", "/v1/upstream-proxy/check", None)? {
        (200, v) if v["ok"] == true => {
            println!("the gateway reaches {}", safe(&p.url));
            // the gateway does not try it here: accounts get locked by wrong ones
            if p.user.is_some() {
                println!(
                    "whether it takes the password: sekimore-vm status, after something went out"
                );
            }
            Ok(())
        }
        (200, v) => Err(safe(v["error"].as_str().unwrap_or("no reason given"))),
        (code, _) => Err(format!("the gateway answered {code}")),
    }
}

/// The first line of what is not a terminal, of fewer than `max` bytes.
pub(crate) fn line(r: &mut impl BufRead, max: usize) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut v = Zeroizing::new(Vec::with_capacity(max));
    r.take(max as u64)
        .read_until(b'\n', &mut v)
        .map_err(|e| e.to_string())?;
    if v.last() == Some(&b'\n') {
        v.pop();
        if v.last() == Some(&b'\r') {
            v.pop();
        }
    } else if v.len() == max {
        return Err(TOO_LONG.into());
    }
    Ok(v)
}

const TOO_LONG: &str = "longer than it can be, nothing changed";

/// What is typed after `ask`, shown nowhere, of fewer than `max` bytes.
pub(crate) fn typed(ask: &str, max: usize) -> Result<Zeroizing<Vec<u8>>, String> {
    let raw = tty::RawMode::enter().map_err(|e| format!("this terminal cannot be asked: {e}"))?;
    // only now, when the terminal shows no key any more: a paste can follow at once
    print!("{ask}");
    let _ = std::io::stdout().flush();
    let mut keys = tty::Input::new(true);
    let r = hidden(|b| keys.read(b), max);
    raw.leave(false);
    r
}

/// What is typed until Enter, shown nowhere.
fn hidden(
    mut read: impl FnMut(&mut [u8]) -> std::io::Result<usize>,
    max: usize,
) -> Result<Zeroizing<Vec<u8>>, String> {
    const STOPPED: &str = "stopped, nothing changed";
    // of this size from the start: a vector that grows leaves pieces behind
    let mut v = Zeroizing::new(Vec::with_capacity(max));
    let mut b = Zeroizing::new([0u8; 256]);
    loop {
        let n = read(&mut *b).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err(STOPPED.into());
        }
        for &c in &b[..n] {
            match c {
                b'\r' | b'\n' => return Ok(v),
                // Ctrl-C, Ctrl-D
                3 | 4 => return Err(STOPPED.into()),
                // a whole character, not a byte of it
                8 | 127 => while v.pop().is_some_and(|b| b & 0xc0 == 0x80) {},
                // Ctrl-U
                21 => v.clear(),
                _ if v.len() == max => return Err(TOO_LONG.into()),
                _ => v.push(c),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(all: &[&[u8]]) -> Result<Vec<u8>, String> {
        let mut parts = all.iter();
        hidden(
            |b| {
                let p = parts.next().copied().unwrap_or_default();
                b[..p.len()].copy_from_slice(p);
                Ok(p.len())
            },
            MAX_LINE,
        )
        .map(|v| v.to_vec())
    }

    #[test]
    fn what_is_typed_is_taken_until_enter() {
        assert_eq!(keys(&[b"ab", b"c\rrest"]).unwrap(), b"abc");
        // backspace takes a character, also one of several bytes that came in two reads
        let e = "\u{e9}".as_bytes();
        assert_eq!(
            keys(&[b"a", &e[..1], &e[1..], b"\x7f\x7f\x7fb\n"]).unwrap(),
            b"b"
        );
        assert_eq!(keys(&[b"wrong\x15right\r"]).unwrap(), b"right");
        for stop in [&b"abc\x03"[..], b"\x04", b""] {
            assert!(keys(&[stop]).unwrap_err().contains("nothing changed"));
        }
        assert!(keys(&[&[b'x'; 256][..]; 5]).unwrap_err().contains("longer"));
    }

    #[test]
    fn a_line_from_a_pipe() {
        let of = |t: &[u8]| line(&mut &t[..], MAX_LINE).map(|v| v.to_vec());
        assert_eq!(of(b"pa ss\r\nmore\n").unwrap(), b"pa ss");
        assert_eq!(of(b"pass").unwrap(), b"pass");
        assert_eq!(of(b"").unwrap(), b"");
        assert!(of(&[b'x'; 2000]).is_err());
    }
}
