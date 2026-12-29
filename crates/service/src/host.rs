//! The service's side effects behind one trait, so its logic runs against a fake in tests.
//! [`RealHost`] starts OpenVMM and the relays and talks to the guests over vsock.

use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use sekimore_vm_vmm::{Verified, VmProcess, VmSpec, Vmm};

use crate::config::{Paths, WireDef, CTL_PORT, VMS, WIRES};
use crate::relay::{self, RelayStats};
use crate::sock;

pub type Proc = Box<dyn VmProcess>;

pub trait Host: Send + Sync {
    /// The pinned VMM commit, for the status.
    fn vmm_commit(&self) -> String;
    fn verify(&self) -> Result<Verified, String>;
    fn spec(&self, vm: &str) -> VmSpec;
    fn start_vm(&self, verified: &Verified, spec: &VmSpec) -> Result<Proc, String>;
    fn start_relay(&self, wire: &WireDef) -> Result<Proc, String>;
    fn relay_stats(&self, wire: &WireDef) -> Option<RelayStats>;
    /// Runs `cmd` in the guest over its control channel: its output and exit code.
    fn exec(&self, vm: &str, cmd: &str, timeout: Duration) -> Result<(String, i32), String>;
    /// Removes the sockets and relay counters a previous run left (also after a crash).
    fn clean(&self) -> io::Result<()>;
    /// Where to look when a VM failed.
    fn vm_logs(&self, vm: &str) -> String;
}

pub struct RealHost {
    pub paths: Paths,
    pub vmm: Box<dyn Vmm>,
    pub commit: String,
}

impl Host for RealHost {
    fn vmm_commit(&self) -> String {
        self.commit.clone()
    }

    fn verify(&self) -> Result<Verified, String> {
        self.vmm.verify().map_err(|e| e.to_string())
    }

    fn spec(&self, vm: &str) -> VmSpec {
        let def = VMS.iter().find(|d| d.name == vm).copied().unwrap_or(VMS[1]);
        VmSpec {
            name: vm.into(),
            firmware: self.paths.firmware.clone(),
            disks: vec![self.paths.disk(vm)],
            mem: def.mem.into(),
            cpus: def.cpus,
            vsock: self.paths.vsock(vm),
            nic_mac: def.nic_mac.map(String::from),
            console: self.paths.console(vm),
        }
    }

    fn start_vm(&self, verified: &Verified, spec: &VmSpec) -> Result<Proc, String> {
        if !self.paths.firmware.is_file() {
            return Err(format!("no firmware at {}", self.paths.firmware.display()));
        }
        self.vmm
            .start(verified, spec, &self.paths.vmm_log(&spec.name))
            .map_err(|e| e.to_string())
    }

    fn start_relay(&self, w: &WireDef) -> Result<Proc, String> {
        let p = &self.paths;
        let log = p.relay_log(w.name);
        let out = File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let err = out.try_clone().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(&p.cable);
        cmd.args(relay::args(
            &p.vsock_port("gw", w.port),
            &p.vsock_port("zone", w.port),
            &p.relay_stats(w.name),
        ))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
        no_window(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| format!("relay for wire {}: {}: {e}", w.name, p.cable.display()))?;
        Ok(Box::new(Helper(child)))
    }

    fn relay_stats(&self, w: &WireDef) -> Option<RelayStats> {
        RelayStats::read(&self.paths.relay_stats(w.name))
    }

    fn exec(&self, vm: &str, cmd: &str, timeout: Duration) -> Result<(String, i32), String> {
        exec(&self.paths.vsock(vm), cmd, timeout)
    }

    fn clean(&self) -> io::Result<()> {
        let run = self.paths.run_dir();
        if let Ok(rd) = std::fs::read_dir(&run) {
            for e in rd.flatten() {
                if e.file_name().to_str().is_some_and(Paths::is_run_socket) {
                    remove(&e.path())?;
                }
            }
        }
        for w in WIRES {
            remove(&self.paths.relay_stats(w.name))?;
        }
        Ok(())
    }

    fn vm_logs(&self, vm: &str) -> String {
        format!(
            "{} and {}",
            self.paths.vmm_log(vm).with_extension("err").display(),
            self.paths.console(vm).display()
        )
    }
}

fn remove(p: &Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r.map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", p.display()))),
    }
}

#[cfg(windows)]
fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_window(_: &mut Command) {}

/// A helper process (a relay). It has no REPL: quitting is killing.
struct Helper(Child);

impl VmProcess for Helper {
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.0.try_wait()?.map(|s| s.code().unwrap_or(-1)))
    }
    fn quit(&mut self) -> io::Result<()> {
        self.kill()
    }
    fn kill(&mut self) -> io::Result<()> {
        self.0.kill()?;
        self.0.wait().map(|_| ())
    }
}

/// Runs `cmd` in the guest behind OpenVMM's vsock socket `base`.
pub fn exec(base: &Path, cmd: &str, timeout: Duration) -> Result<(String, i32), String> {
    let mut s = sock::Stream::connect(base).map_err(|e| format!("{}: {e}", base.display()))?;
    let limit = Some(timeout + Duration::from_secs(5));
    s.set_read_timeout(limit).map_err(|e| e.to_string())?;
    s.set_write_timeout(limit).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let secs = timeout.as_secs().clamp(1, u32::MAX as u64) as u32;
    let code = sekimore_vm_proto::ctl::exec(&mut s, CTL_PORT, cmd, secs, &mut out)
        .map_err(|e| e.to_string())?;
    Ok((String::from_utf8_lossy(&out).into_owned(), code))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use sekimore_vm_proto::ctl;
    use std::io::{Read, Write};

    /// A guest's control listener behind OpenVMM's hybrid vsock, on a Unix socket.
    #[test]
    fn exec_talks_to_a_guest_over_the_vsock_socket() {
        let d = std::env::temp_dir().join(format!("sekimore-vm-exec-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let base = d.join("zone.sock");
        let _ = std::fs::remove_file(&base);
        let l = sock::Listener::bind(&base).unwrap();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            while c.read(&mut b).unwrap() == 1 && b[0] != b'\n' {
                line.push(b[0]);
            }
            assert_eq!(line, b"CONNECT 1025");
            c.write_all(b"OK 1025\n").unwrap();
            let (_, cmd) = ctl::read_request(&mut c).unwrap();
            c.write_all(&ctl::output_record(&cmd)).unwrap();
            c.write_all(&ctl::exit_record(0)).unwrap();
        });
        let (out, code) = exec(&base, "uname -r", Duration::from_secs(2)).unwrap();
        assert_eq!((out.as_str(), code), ("uname -r", 0));
        t.join().unwrap();
        // nothing listening: an error, not a hang
        std::fs::remove_file(&base).unwrap();
        assert!(exec(&base, "true", Duration::from_secs(1)).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
