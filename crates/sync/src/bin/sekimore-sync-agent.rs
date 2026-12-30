//! The guest's half as a program: one link on stdin and stdout, then it ends. Whoever starts it
//! (systemd, for a connection on the VM's socket) starts it as the folder's owner.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use sekimore_vm_sync::{agent, wire::Link};

fn main() -> ExitCode {
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [folder, private] = args.as_slice() else {
        eprintln!("usage: sekimore-sync-agent <folder> <directory of its own, outside the folder>");
        return ExitCode::from(2);
    };
    #[cfg(unix)]
    if rustix::process::geteuid().is_root() {
        // the zone writes in the folder too: whatever it gets this program to do, it could do itself
        eprintln!("sekimore-sync-agent: not as root: run it as the folder's owner");
        return ExitCode::from(2);
    }
    let link = Link {
        reader: Box::new(io::stdin()),
        writer: Box::new(io::stdout()),
        close: Box::new(|| ()),
    };
    match agent::serve(link, folder, private) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sekimore-sync-agent: {e}");
            ExitCode::FAILURE
        }
    }
}
