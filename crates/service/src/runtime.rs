//! The VM owner: `up`, `status` and `down` of the gw VM, the zone VM and their two wires.
//!
//! `up` checks the pinned VMM, clears what an earlier run left, starts one relay per wire, starts
//! both VMs and waits for both control channels. `down` powers the guests off over the control
//! channel, waits for the VMM to exit (then asks its REPL to quit, then kills it), stops the
//! relays and removes the sockets. Disks stay.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sekimore_vm_api::{DaemonInfo, Status, VmState, VmStatus};
use sekimore_vm_vmm::{Verified, VmSpec};

use crate::config::{VMS, WIRES};
use crate::host::{Host, Proc};
use crate::relay;
use crate::state::{next, Event};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// Another `up` or `down` is under way.
    Busy(String),
    Failed(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Busy(s) | ApiError::Failed(s) => f.write_str(s),
        }
    }
}

/// What the REST handlers call.
pub trait Api: Send + Sync {
    fn status(&self) -> Status;
    fn up(&self) -> Result<Status, ApiError>;
    fn down(&self) -> Result<Status, ApiError>;
}

#[derive(Debug, Clone)]
pub struct Timing {
    /// From the VMM's start to the guest's first answer.
    pub ctl: Duration,
    /// After the guest's poweroff, for the VMM to exit.
    pub poweroff: Duration,
    /// After the REPL's quit, for the VMM to exit.
    pub quit: Duration,
    /// A relay that is still up after this took its sockets.
    pub relay_settle: Duration,
    pub poll: Duration,
    /// One control-channel probe in `status`.
    pub probe: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            ctl: Duration::from_secs(300),
            poweroff: Duration::from_secs(60),
            quit: Duration::from_secs(10),
            relay_settle: Duration::from_secs(1),
            poll: Duration::from_secs(2),
            probe: Duration::from_secs(3),
        }
    }
}

struct Vm {
    name: &'static str,
    spec: VmSpec,
    state: VmState,
    proc: Option<Proc>,
    error: Option<String>,
}

impl Vm {
    fn on(&mut self, ev: Event) {
        if let Some(s) = next(self.state, ev) {
            self.state = s;
        }
    }

    /// Notices a VMM that exited by itself.
    fn reap(&mut self, logs: impl FnOnce() -> String) {
        let Some(p) = self.proc.as_mut() else { return };
        if let Ok(Some(code)) = p.try_wait() {
            self.proc = None;
            let was = self.state;
            self.on(Event::Exited);
            if self.state == VmState::Failed && was != VmState::Failed {
                self.error = Some(format!("openvmm exited with {code}; see {}", logs()));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Busy,
    /// `down` is done; the daemon exits once it has answered. Nothing starts any more.
    Exiting,
}

struct Release<'a, H: Host>(&'a Service<H>);

impl<H: Host> Drop for Release<'_, H> {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        if g.phase == Phase::Busy {
            g.phase = Phase::Idle;
        }
    }
}

struct Inner {
    phase: Phase,
    vms: Vec<Vm>,
    relays: Vec<Option<Proc>>,
    verified: Option<Verified>,
}

pub struct Service<H: Host> {
    host: H,
    timing: Timing,
    inner: Mutex<Inner>,
    exit: AtomicBool,
    info: DaemonInfo,
}

impl<H: Host> Service<H> {
    pub fn new(host: H, timing: Timing) -> Self {
        let vms = VMS
            .iter()
            .map(|d| Vm {
                name: d.name,
                spec: host.spec(d.name),
                state: VmState::Stopped,
                proc: None,
                error: None,
            })
            .collect();
        let info = DaemonInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            openvmm_commit: host.vmm_commit(),
        };
        Service {
            host,
            timing,
            inner: Mutex::new(Inner {
                phase: Phase::Idle,
                vms,
                relays: WIRES.iter().map(|_| None).collect(),
                verified: None,
            }),
            exit: AtomicBool::new(false),
            info,
        }
    }

    /// `down` finished: the daemon should exit once it has answered.
    pub fn exit_requested(&self) -> bool {
        self.exit.load(Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the service for `up` or `down`, or says who has it.
    fn claim(&self) -> Result<std::sync::MutexGuard<'_, Inner>, ApiError> {
        let mut g = self.lock();
        match g.phase {
            Phase::Busy => return Err(ApiError::Busy("another up or down is under way".into())),
            Phase::Exiting => return Err(ApiError::Busy("the daemon is exiting".into())),
            Phase::Idle => {}
        }
        g.phase = Phase::Busy;
        Ok(g)
    }

    /// Back to idle when the guard drops, also on a panic.
    fn release_on_drop(&self) -> Release<'_, H> {
        Release(self)
    }

    fn bring_up(&self) -> Result<(), String> {
        let verified = self.host.verify()?;
        self.host
            .clean()
            .map_err(|e| format!("clearing the run directory: {e}"))?;
        for (i, w) in WIRES.iter().enumerate() {
            let p = self.host.start_relay(w)?;
            self.lock().relays[i] = Some(p);
        }
        std::thread::sleep(self.timing.relay_settle);
        {
            let mut g = self.lock();
            for (i, w) in WIRES.iter().enumerate() {
                if let Some(Some(code)) = g.relays[i].as_mut().and_then(|p| p.try_wait().ok()) {
                    return Err(format!("the relay for wire {} exited with {code}", w.name));
                }
            }
            for i in 0..g.vms.len() {
                let p = self.host.start_vm(&verified, &g.vms[i].spec)?;
                g.vms[i].proc = Some(p);
            }
            g.verified = Some(verified);
        }
        let end = Instant::now() + self.timing.ctl;
        loop {
            let pending: Vec<&'static str> = {
                let mut g = self.lock();
                for vm in g.vms.iter_mut() {
                    let name = vm.name;
                    vm.reap(|| self.host.vm_logs(name));
                    if vm.state == VmState::Failed {
                        return Err(format!(
                            "{}: {}",
                            vm.name,
                            vm.error.clone().unwrap_or_else(|| "failed".into())
                        ));
                    }
                }
                g.vms
                    .iter()
                    .filter(|v| v.state == VmState::Starting)
                    .map(|v| v.name)
                    .collect()
            };
            if pending.is_empty() {
                return Ok(());
            }
            for name in pending {
                if matches!(self.host.exec(name, "true", self.timing.probe), Ok((_, 0))) {
                    let mut g = self.lock();
                    if let Some(vm) = g.vms.iter_mut().find(|v| v.name == name) {
                        vm.on(Event::CtlReady);
                    }
                }
            }
            if Instant::now() >= end {
                return Err(format!(
                    "no control channel within {}s",
                    self.timing.ctl.as_secs()
                ));
            }
            std::thread::sleep(self.timing.poll);
        }
    }

    /// Stops everything: guests (poweroff, then quit, then kill), relays, sockets.
    fn tear_down(&self, mark_stopped: bool) {
        let running: Vec<&'static str> = {
            let mut g = self.lock();
            for vm in g.vms.iter_mut() {
                let name = vm.name;
                vm.reap(|| self.host.vm_logs(name));
                if vm.proc.is_some() {
                    vm.on(Event::Stop);
                }
            }
            g.vms
                .iter()
                .filter(|v| v.proc.is_some())
                .map(|v| v.name)
                .collect()
        };
        // the connection may drop before the exit record: the poweroff is under way then
        for name in &running {
            let _ = self
                .host
                .exec(name, "systemctl poweroff", Duration::from_secs(10));
        }
        if !running.is_empty() {
            self.wait_exit(self.timing.poweroff);
            {
                let mut g = self.lock();
                for vm in g.vms.iter_mut() {
                    if let Some(p) = vm.proc.as_mut() {
                        let _ = p.quit();
                    }
                }
            }
            self.wait_exit(self.timing.quit);
        }
        let mut g = self.lock();
        for vm in g.vms.iter_mut() {
            if let Some(mut p) = vm.proc.take() {
                let _ = p.kill();
            }
            // after a failed up the VMs stay failed, with the reason
            if mark_stopped {
                vm.error = None;
            }
            vm.state = if vm.error.is_some() {
                VmState::Failed
            } else {
                VmState::Stopped
            };
        }
        for r in g.relays.iter_mut() {
            if let Some(mut p) = r.take() {
                let _ = p.kill();
            }
        }
        g.verified = None;
        drop(g);
        let _ = self.host.clean();
    }

    /// Waits until every VMM has exited, or `d`.
    fn wait_exit(&self, d: Duration) {
        let end = Instant::now() + d;
        loop {
            let left = {
                let mut g = self.lock();
                let mut left = false;
                for vm in g.vms.iter_mut() {
                    if let Some(p) = vm.proc.as_mut() {
                        if matches!(p.try_wait(), Ok(Some(_))) {
                            vm.proc = None;
                            vm.on(Event::Exited);
                        } else {
                            left = true;
                        }
                    }
                }
                left
            };
            if !left || Instant::now() >= end {
                return;
            }
            std::thread::sleep(self.timing.poll.min(Duration::from_millis(500)));
        }
    }
}

impl<H: Host> Api for Service<H> {
    fn status(&self) -> Status {
        let (mut vms, relays_up): (Vec<VmStatus>, Vec<bool>) = {
            let mut g = self.lock();
            let busy = g.phase == Phase::Busy;
            for vm in g.vms.iter_mut() {
                if !busy {
                    let name = vm.name;
                    vm.reap(|| self.host.vm_logs(name));
                }
            }
            let vms = g
                .vms
                .iter()
                .map(|v| VmStatus {
                    name: v.name.into(),
                    state: v.state,
                    pid: v.proc.as_ref().map(|p| p.pid()),
                    ctl: false,
                    error: v.error.clone(),
                    disk: v.spec.disks[0].display().to_string(),
                    console: v.spec.console.display().to_string(),
                })
                .collect();
            let relays = g
                .relays
                .iter_mut()
                .map(|r| r.as_mut().is_some_and(|p| matches!(p.try_wait(), Ok(None))))
                .collect();
            (vms, relays)
        };
        for v in vms.iter_mut() {
            if matches!(v.state, VmState::Running | VmState::Starting) {
                v.ctl = matches!(
                    self.host.exec(&v.name, "true", self.timing.probe),
                    Ok((_, 0))
                );
            }
        }
        let wires = WIRES
            .iter()
            .zip(relays_up)
            .map(|(w, up)| {
                let st = if up { self.host.relay_stats(w) } else { None };
                relay::wire_status(w.name, w.port, up, st.as_ref())
            })
            .collect();
        Status {
            daemon: Some(self.info.clone()),
            vms,
            wires,
        }
    }

    fn up(&self) -> Result<Status, ApiError> {
        {
            let mut g = self.claim()?;
            for vm in g.vms.iter_mut() {
                let name = vm.name;
                vm.reap(|| self.host.vm_logs(name));
            }
            let relays_up = g
                .relays
                .iter_mut()
                .all(|r| r.as_mut().is_some_and(|p| matches!(p.try_wait(), Ok(None))));
            if relays_up && g.vms.iter().all(|v| v.state == VmState::Running) {
                g.phase = Phase::Idle;
                drop(g);
                return Ok(self.status());
            }
            let leftovers =
                g.vms.iter().any(|v| v.proc.is_some()) || g.relays.iter().any(|r| r.is_some());
            drop(g);
            if leftovers {
                self.tear_down(true);
            }
            let mut g = self.lock();
            for vm in g.vms.iter_mut() {
                vm.error = None;
                vm.on(Event::Start);
            }
        }
        let _release = self.release_on_drop();
        let r = self.bring_up();
        if let Err(e) = &r {
            {
                let mut g = self.lock();
                for vm in g.vms.iter_mut() {
                    if vm.state != VmState::Failed {
                        vm.on(Event::Fail);
                    }
                    if vm.error.is_none() {
                        vm.error = Some(e.clone());
                    }
                }
            }
            self.tear_down(false);
        }
        drop(_release);
        r.map(|_| self.status()).map_err(ApiError::Failed)
    }

    fn down(&self) -> Result<Status, ApiError> {
        drop(self.claim()?);
        let release = self.release_on_drop();
        self.tear_down(true);
        self.lock().phase = Phase::Exiting;
        drop(release);
        self.exit.store(true, Ordering::SeqCst);
        let mut st = self.status();
        st.daemon = None;
        Ok(st)
    }
}

#[cfg(test)]
mod tests;
