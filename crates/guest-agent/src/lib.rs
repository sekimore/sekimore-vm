//! The guest agent of the zone VM: it listens on the control port, which only the host reaches,
//! and runs sessions in the containers ([`sekimore_vm_proto::enter`]) with `incus exec`. It puts the
//! gateway's files where a container finds them ([`sekimore_vm_proto::files`]). Any other
//! request goes on to the control channel of the guest provisioning, on a Unix socket.
//!
//! For the folder sync it starts that program, as the owner of `/work` and with nothing else in its
//! reach, and hands it the connection.
//!
//! The gw VM can run it too, for the stream of signatures ([`sekimore_vm_proto::signing`]): there
//! the host's connection goes on to the socket where sekimore-gw waits for it. The same for
//! sekimore-gw's API.
//!
//! It runs as the VM's root, outside the containers. What comes from a container is bytes to pass
//! on, never looked into.
#![cfg(target_os = "linux")]

mod env;
mod files;
mod login;
mod session;
pub mod sync;
mod sys;

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use sekimore_vm_proto::enter::{Ask, ToHost, MAGIC};
use sekimore_vm_proto::signing;

pub struct Config {
    /// The `incus` command.
    pub incus: PathBuf,
    /// The zone VM's `ct-build.sh`.
    pub build: PathBuf,
    /// Where the control channel's own server listens.
    pub control: PathBuf,
    /// Where the containers' files from the gateway are, and `<zone>.env`, its variables ([`env`]).
    pub files: PathBuf,
    /// Has a container take them in: `<hook> <zone>`.
    pub hook: PathBuf,
    /// The command for the guest's half of the folder sync, on stdin and stdout.
    pub sync: Vec<String>,
    /// Where sekimore-gw takes the stream of signatures; none in the zone VM.
    pub signing: Option<PathBuf>,
    /// The API of sekimore-gw; none in the zone VM.
    pub api: Option<PathBuf>,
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
        let mut header = [0u8; signing::HEADER];
        if conn.read_exact(&mut header).is_err() {
            return;
        }
        if let Some(kind) = signing::asked(&header) {
            let _ = conn.set_read_timeout(None);
            let (to, none) = match kind {
                signing::KIND_API => (&cfg.api, "this VM has no gateway"),
                _ => (&cfg.signing, "this VM takes no signatures"),
            };
            to_gateway(&conn, to.as_deref(), none);
            let _ = conn.shutdown(Shutdown::Both);
            return;
        }
        match Ask::read_after_magic(&mut header.chain(&conn)) {
            Ok(Ask::Sync) => {
                let _ = conn.set_read_timeout(None);
                sync::run(&conn, &cfg.sync);
            }
            Ok(Ask::Exec(start)) => {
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

/// Joins the host's connection and the gateway's socket, once the gateway has taken it.
fn to_gateway(mut conn: &UnixStream, socket: Option<&Path>, none: &str) {
    let gateway = match socket {
        Some(p) => UnixStream::connect(p).map_err(|e| format!("{}: {e}", p.display())),
        None => Err(none.into()),
    };
    match gateway {
        Ok(g) => {
            if ToHost::Started.write(&mut conn).is_ok() {
                join(conn, &g);
            }
        }
        Err(e) => {
            let _ = ToHost::Failed(e).write(&mut conn);
        }
    }
}

fn pass_on(conn: &UnixStream, first: &[u8], cfg: &Config) -> io::Result<()> {
    let mut control = UnixStream::connect(&cfg.control)?;
    control.write_all(first)?;
    join(conn, &control);
    Ok(())
}

fn join(conn: &UnixStream, inner: &UnixStream) {
    std::thread::scope(|s| {
        s.spawn(|| {
            copy(conn, inner);
            let _ = inner.shutdown(Shutdown::Write);
        });
        copy(inner, conn);
        // the answer is complete: the other direction ends too
        let _ = conn.shutdown(Shutdown::Both);
    });
}
