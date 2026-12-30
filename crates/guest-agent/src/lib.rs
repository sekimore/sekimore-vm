//! The guest agent of the zone VM: it listens on the control port, which only the host reaches,
//! and runs sessions in the containers ([`sekimore_vm_proto::enter`]) with `incus exec`. It puts the
//! gateway's files where a container finds them ([`sekimore_vm_proto::files`]). Any other
//! request goes on to the control channel of the guest provisioning, on a Unix socket.
//!
//! It runs as the VM's root, outside the containers. What comes from a container is bytes to pass
//! on, never looked into.
#![cfg(target_os = "linux")]

mod files;
mod session;
mod sys;

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sekimore_vm_proto::enter::{Ask, ToHost, MAGIC};

pub struct Config {
    /// The `incus` command.
    pub incus: PathBuf,
    /// Where the control channel's own server listens.
    pub control: PathBuf,
    /// Where the containers' files from the gateway are.
    pub files: PathBuf,
    /// Has a container take them in: `<hook> <zone>`.
    pub hook: PathBuf,
}

/// Serves the vsock port until it cannot any more.
pub fn listen(port: u32, cfg: Config) -> io::Error {
    let l = match sys::vsock_listen(port) {
        Ok(l) => l,
        Err(e) => return e,
    };
    let cfg = Arc::new(cfg);
    loop {
        match sys::accept(&l) {
            Ok(c) => {
                let cfg = cfg.clone();
                std::thread::spawn(move || serve(c, &cfg));
            }
            Err(e) => {
                eprintln!("sekivm-agent: accept: {e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Serves one connection of the host.
pub fn serve(mut conn: UnixStream, cfg: &Config) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let mut first = [0u8; 4];
    if conn.read_exact(&mut first).is_err() {
        return;
    }
    if first != MAGIC {
        let _ = conn.set_read_timeout(None);
        if let Err(e) = pass_on(&conn, &first, cfg) {
            eprintln!("sekivm-agent: {}: {e}", cfg.control.display());
        }
    } else {
        match Ask::read_after_magic(&mut conn) {
            Ok(Ask::Session(start)) => {
                let _ = conn.set_read_timeout(None);
                session::run(&conn, &start, cfg);
            }
            Ok(Ask::Files(set)) => {
                let said = match files::take(&set, cfg) {
                    Ok(()) => ToHost::Exit(0),
                    Err(e) => {
                        eprintln!("sekivm-agent: files for {}: {e}", set.zone.as_str());
                        ToHost::Failed(e)
                    }
                };
                let _ = said.write(&mut conn);
            }
            Err(e) => {
                let _ = ToHost::Failed(e.to_string()).write(&mut conn);
            }
        }
    }
    let _ = conn.shutdown(Shutdown::Both);
}

fn copy(mut from: &UnixStream, mut to: &UnixStream) {
    let mut b = vec![0u8; 64 * 1024];
    loop {
        match from.read(&mut b) {
            Ok(0) => break,
            Ok(n) => {
                if to.write_all(&b[..n]).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn pass_on(conn: &UnixStream, first: &[u8], cfg: &Config) -> io::Result<()> {
    let mut control = UnixStream::connect(&cfg.control)?;
    control.write_all(first)?;
    std::thread::scope(|s| {
        s.spawn(|| {
            copy(conn, &control);
            let _ = control.shutdown(Shutdown::Write);
        });
        copy(&control, conn);
        // the answer is complete: the other direction ends too
        let _ = conn.shutdown(Shutdown::Both);
    });
    Ok(())
}
