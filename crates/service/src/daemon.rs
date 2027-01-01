//! The daemon: one per user. It takes `api/daemon.lock`, joins a kill-on-close job (Windows),
//! listens on `api/api.sock` and serves one request per connection, a thread each. After
//! `down` it answers, removes its socket and exits. On Unix each VMM process runs under a guard
//! (`sekimore_vm_vmm::guard`) that ends it when the daemon dies.

use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use sekimore_vm_api::enter::{build_zone, exec_zone};
use sekimore_vm_api::PATH_LOGIN;
use zeroize::Zeroize;

use crate::config::Paths;
use crate::credentials::Credentials;
use crate::enter;
use crate::folders::Folders;
use crate::handlers::route;
use crate::host::{Host, RealHost};
use crate::http::{read_request, roundtrip, write_response, HttpError};
use crate::runtime::{Api, Service, Timing};
use crate::secrets::{store, Secrets};
use crate::signing::Signing;
use crate::sock::{self, Listener, Stream};
use crate::sys;

fn ctx(what: &str, e: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{what}: {e}"))
}

/// Runs the daemon until `down`. Returns an error when it cannot start.
pub fn run(paths: Paths) -> io::Result<()> {
    sys::no_core_dumps().map_err(|e| ctx("no core dumps", e))?;
    // not the folder of the shell that ran `up`, which may be one a zone writes: nothing the
    // daemon starts looks there
    let paths = paths.absolute();
    std::env::set_current_dir(if cfg!(windows) { "\\" } else { "/" })
        .map_err(|e| ctx("the root folder", e))?;
    for d in paths.private_dirs() {
        sys::private_dir(&d).map_err(|e| ctx(&d.display().to_string(), e))?;
    }
    for p in paths.socket_paths() {
        sock::check_path(&p)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(paths.lock_file())?;
    if lock.try_lock().is_err() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "another daemon runs for this user",
        ));
    }
    if let Err(e) = sys::more_open_files() {
        eprintln!("sekimore-vm daemon: the limit of open files stays: {e}");
    }
    sys::join_kill_on_close_job().map_err(|e| ctx("job object", e))?;
    let api = paths.api_socket();
    // left by a daemon that was killed: the lock above says none runs now
    match std::fs::remove_file(&api) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(ctx("stale api socket", e)),
        _ => {}
    }
    let listener = Listener::bind(&api).map_err(|e| ctx(&api.display().to_string(), e))?;
    let (vmm, commit) = host_vmm(&paths)?;
    let host = RealHost {
        commit,
        paths: paths.clone(),
        vmm,
    };
    let folders = Folders::new(paths.clone(), host.zone_opener());
    let signing = Arc::new(Signing::from_env(paths.clone()));
    let secrets = Arc::new(Secrets::new(
        store::system(),
        paths.home.join("secrets.json"),
        paths.clone(),
    ));
    let of = paths.clone();
    let credentials = Arc::new(Credentials::new(Box::new(move || {
        let all = crate::folders::settings(&of)?;
        Ok(all.into_iter().map(|f| f.host).collect())
    })));
    let svc = Service::new(host, Timing::default())
        .with_folders(folders)
        .with_signing(signing.clone())
        .with_secrets(secrets.clone())
        .with_credentials(credentials.clone());
    let svc = Arc::new(svc);
    {
        let api: Arc<dyn Api> = svc.clone();
        std::thread::spawn(move || secrets.run(&api));
    }
    {
        let api: Arc<dyn Api> = svc.clone();
        std::thread::spawn(move || credentials.run(&api));
    }
    {
        let svc = svc.clone();
        std::thread::spawn(move || signing.run(&*svc));
    }
    // `lock` stays held until the process exits
    eprintln!(
        "sekimore-vm daemon: pid {} on {}",
        std::process::id(),
        api.display()
    );
    for conn in listener.incoming() {
        let Ok(conn) = conn else {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        };
        let svc = svc.clone();
        let api = api.clone();
        std::thread::spawn(move || {
            // only the thread that answered down exits, after its answer is written
            if serve(&*svc, conn) && svc.exit_requested() {
                let _ = std::fs::remove_file(&api);
                // wiped, not only freed with the process
                if let Some(c) = svc.credentials() {
                    c.forget_all();
                }
                eprintln!("sekimore-vm daemon: down, exiting");
                std::process::exit(0);
            }
        });
    }
    Ok(())
}

/// The VMM of this system and its pinned commit: vfkit on macOS, OpenVMM elsewhere.
fn host_vmm(paths: &Paths) -> io::Result<(Box<dyn sekimore_vm_vmm::Vmm>, String)> {
    if cfg!(target_os = "macos") {
        // the guard is this binary (sekimore-vm __guard)
        let me = std::env::current_exe().map_err(|e| ctx("own path", e))?;
        // no effect once third_party/vfkit/pin.json pins a built vfkit
        let dev = std::env::var("SEKIMORE_VM_VFKIT_SHA256")
            .ok()
            .filter(|s| !s.is_empty());
        let vf = sekimore_vm_vmm::vfkit::Vfkit::new(
            paths.vfkit.clone(),
            paths.gvproxy.clone(),
            me,
            paths.exec_dir(),
            dev,
        );
        Ok((Box::new(vf), sekimore_vm_vmm::pin::vfkit().commit))
    } else {
        Ok((
            Box::new(sekimore_vm_vmm::openvmm::OpenVmm::new(
                paths.openvmm.clone(),
            )),
            sekimore_vm_vmm::pin::openvmm().commit,
        ))
    }
}

/// Serves one request; returns whether it was a successful `down`.
fn serve<H: Host>(svc: &Service<H>, mut conn: Stream) -> bool {
    // a client that sends nothing does not hold a thread for ever; up may take minutes to answer
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let mut down = false;
    let (code, body) = match read_request(&mut conn) {
        Ok(req) if exec_zone(&req.path).is_some() => {
            let zone = exec_zone(&req.path).unwrap_or_default();
            enter::serve(svc, conn, &req.method, zone, &req.body);
            return false;
        }
        Ok(req) if build_zone(&req.path).is_some() => {
            let zone = build_zone(&req.path).unwrap_or_default();
            enter::serve_build(svc, conn, &req.method, zone, &req.body);
            return false;
        }
        Ok(req) if req.path == PATH_LOGIN && req.method == "POST" => {
            let _ = conn.set_write_timeout(Some(Duration::from_secs(10)));
            let r = match (serde_json::from_slice(&req.body), svc.secrets()) {
                (Ok(l), Some(s)) => {
                    let gone = conn.try_clone().ok();
                    s.login(svc, &l, &mut conn, gone)
                }
                (Err(e), _) => Err((400, format!("body: {e}"))),
                (_, None) => Err((500, "no store".into())),
            };
            let Err((code, error)) = r else {
                return false;
            };
            let b = serde_json::to_vec(&sekimore_vm_api::ErrorBody { error });
            (code, b.unwrap_or_default())
        }
        Ok(mut req) => {
            let r = route(svc, &req.method, &req.path, &req.body);
            // it can have been a password
            req.body.zeroize();
            down = req.path == sekimore_vm_api::PATH_DOWN && r.0 == 200;
            r
        }
        Err(HttpError::TooLarge) => (413, br#"{"error":"too large"}"#.to_vec()),
        Err(e) => (
            400,
            serde_json::to_vec(&sekimore_vm_api::ErrorBody {
                error: e.to_string(),
            })
            .unwrap_or_default(),
        ),
    };
    let _ = write_response(&mut conn, code, &body);
    let _ = conn.flush();
    down
}

/// A client's request to the daemon. `Err` with `NotFound` or `ConnectionRefused` when none runs.
pub fn request(
    paths: &Paths,
    method: &str,
    path: &str,
    body: &[u8],
    timeout: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    let mut s = Stream::connect(paths.api_socket())?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    roundtrip(&mut s, method, path, body).map_err(|e| match e {
        HttpError::Io(e) => e,
        e => io::Error::other(e.to_string()),
    })
}

/// Whether a daemon answers on the API socket.
pub fn running(paths: &Paths) -> bool {
    Stream::connect(paths.api_socket()).is_ok()
}
