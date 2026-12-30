//! The guest's half of the folder sync: a program of its own (`sekimore-sync-agent`), one per
//! connection. The zones write in the same folder at the same time, so it has no more rights than
//! they have there, and sees nothing else of the VM.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};

use sekimore_vm_proto::enter::ToHost;

const PROGRAM: &str = "/usr/local/lib/sekivm/sekimore-sync-agent";
/// `/work` of the containers.
const FOLDER: &str = "/srv/work";
/// Its history and the folder's id. On the VM's own disk, where no container reaches.
const PRIVATE: &str = "sekivm-sync";

/// `systemd-run` with the program in it.
pub fn command() -> Vec<String> {
    let mut v: Vec<String> = ["systemd-run", "--quiet", "--collect", "--pipe", "--wait"]
        .map(String::from)
        .to_vec();
    for p in [
        // the owner of the folder on this side of the containers' id maps
        "User=1000",
        "Group=1000",
        "CapabilityBoundingSet=",
        "NoNewPrivileges=yes",
        "RestrictSUIDSGID=yes",
        "PrivateNetwork=yes",
        // systemd-run cannot pass on "none"; there is no socket to reach in what it sees. Not vsock,
        // which no network namespace holds back
        "RestrictAddressFamilies=AF_UNIX",
        "PrivateDevices=yes",
        "ProtectProc=invisible",
        "ProtectKernelTunables=yes",
        "ProtectControlGroups=yes",
        "RestrictNamespaces=yes",
        "SystemCallArchitectures=native",
        "UMask=0022",
        "TemporaryFileSystem=/:ro",
        &format!("BindReadOnlyPaths={PROGRAM}"),
        &format!("BindPaths={FOLDER}"),
        &format!("StateDirectory={PRIVATE}"),
        "StateDirectoryMode=0700",
        // a tree of the largest size there may be, with room; the VM is not to run out for it
        "MemoryMax=1G",
        "TasksMax=64",
        "Nice=5",
    ] {
        v.push(format!("--property={p}"));
    }
    v.extend(["--", PROGRAM, FOLDER].map(String::from));
    v.push(format!("/var/lib/{PRIVATE}"));
    v
}

/// Until the program ends, which it does when the host closes the connection.
pub fn run(conn: &UnixStream, command: &[String]) {
    let failed = |why: String| {
        let _ = ToHost::Failed(why).write(&mut &*conn);
    };
    if command.iter().any(|a| a == PROGRAM) && !Path::new(PROGRAM).exists() {
        return failed("this image of the zone VM has no folder sync: build it again".into());
    }
    let end = || conn.try_clone().map(|c| Stdio::from(OwnedFd::from(c)));
    let child = command.split_first().map(|(program, args)| {
        Command::new(program)
            .args(args)
            .stdin(end()?)
            .stdout(end()?)
            .spawn()
    });
    match child {
        // it writes nothing before the host has, and the host waits for this
        Some(Ok(mut c)) => {
            let _ = ToHost::Started.write(&mut &*conn);
            match c.wait() {
                Ok(s) if s.success() => {}
                Ok(s) => eprintln!("sekivm-agent: the folder sync ended: {s}"),
                Err(e) => eprintln!("sekivm-agent: the folder sync: {e}"),
            }
        }
        Some(Err(e)) => failed(format!("the folder sync does not start: {e}")),
        None => failed("no folder sync here".into()),
    }
}
