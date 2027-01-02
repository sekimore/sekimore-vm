//! The VM owner: `up`, `status` and `down` of the gw VM, the zone VM and their two wires.
//!
//! `up` checks the pinned VMM, clears what an earlier run left, starts one relay per wire, starts
//! both VMs and waits for both control channels. `down` powers the guests off over the control
//! channel, waits for the VMM to exit (then asks the VMM itself to quit, then kills it), stops
//! the relays and removes the sockets. Disks stay. `restart` boots one VM again (the gw VM
//! after a poweroff or a crash) while the other VM and the relays keep running.
//!
//! `suspend` saves the zone VM's state to the disk ([`crate::saves`]), then takes the rest down as
//! `down` does: the gw VM is powered off, never saved. The next `up` boots the gw VM anew and
//! restores the zone VM, whose wires then connect to the new relays; a state it cannot use, or
//! whose restore fails, is discarded and the zone VM boots from its disk.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sekimore_vm_api::{
    Bundles, ConfigChange, CreateVm, DaemonInfo, Destroyed, FolderAnswer, GatewayAnswer,
    GatewayCall, GatewayKeys, HostConfig, Resumed, Saved, SetConfig, Status, Up, VmState, VmStatus,
    Wait, ZoneFiles, ZoneSizes, ZoneVm, ZoneVms, DEFAULT_VM,
};
use sekimore_vm_cable::Stats;
use sekimore_vm_vmm::boot::{is_newer, Boot};
use sekimore_vm_vmm::{Verified, VmSpec};

use crate::config::{VMS, WIRES};
use crate::credentials::Credentials;
use crate::folders::Folders;
use crate::host::{Host, Proc, Relay};
use crate::hostconfig::{self, ConfigError};
use crate::relay;
use crate::saves;
use crate::secrets::Secrets;
use crate::signing::Signing;
use crate::sizes;
use crate::sock::Stream;
use crate::state::{next, Event};
use crate::vms::{self, VmsError};

/// Incus's start, the containers' start, then pools that grow while their files move.
const SIZES_TIMEOUT: Duration = Duration::from_secs(240);

/// For each container, from the request on.
const READY_LIMIT: Duration = Duration::from_secs(120);
/// The script's last look at each container comes on top.
const READY_TIMEOUT: Duration = Duration::from_secs(180);

/// What to look at when vz refuses a save as "permission denied": a Mac with nobody logged in at
/// it and the login keychain locked (a CI runner) refused every save, a person's Mac saved (PR
/// #216); whether the macOS version counts too is not known.
fn save_hint(e: &str) -> &'static str {
    if e.contains("permission denied") {
        ". macOS saves a VM only for a user logged in at the Mac with the login keychain unlocked, \
         as far as is known"
    } else {
        ""
    }
}

/// For a restored zone VM to answer; one that does not is booted from its disk.
const RESTORE_LIMIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// Another `up` or `down` is under way.
    Busy(String),
    /// The request is not one the daemon takes.
    Bad(String),
    Failed(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Busy(s) | ApiError::Bad(s) | ApiError::Failed(s) => f.write_str(s),
        }
    }
}

mod gateway;
mod named;

/// What the REST handlers call.
pub trait Api: Send + Sync {
    fn status(&self) -> Status;
    fn up(&self) -> Result<Status, ApiError>;
    /// Waits until the containers can be used; one that cannot in time is in `not_ready`.
    fn ready(&self, wait: Wait) -> Status;
    /// Waits until every wire is connected at both ends; one that is not in time is in `not_ready`.
    fn wires(&self, _: Wait) -> Status {
        self.status()
    }
    fn down(&self) -> Result<Status, ApiError>;
    /// [`Api::up`] with these options.
    fn up_with(&self, _o: Up) -> Result<Status, ApiError> {
        self.up()
    }
    /// Saves the zone VM's state to the disk, then takes everything down as [`Api::down`] does.
    fn suspend(&self, vm: &str) -> Result<Status, ApiError> {
        Err(ApiError::Failed(format!("suspend {vm}: not supported")))
    }
    /// Starts the gw VM alone when it does not run, no zone VM ([`named`]).
    fn up_gw(&self) -> Result<Status, ApiError> {
        Err(ApiError::Failed("up gw: not supported".into()))
    }
    /// Powers `vm` off when it runs and boots it again. The other VM and the relays keep
    /// running, so it needs them up.
    fn restart(&self, vm: &str) -> Result<Status, ApiError> {
        Err(ApiError::Failed(format!("restart {vm}: not supported")))
    }
    /// A new connection to the zone VM's control port, for a session ([`crate::enter`]).
    fn open_zone(&self) -> Result<Stream, ApiError> {
        Err(ApiError::Failed("no zone VM".into()))
    }
    /// Has the synced folders be those of the settings.
    fn folders(&self) -> Result<Status, ApiError> {
        Err(ApiError::Failed("folders: not supported".into()))
    }
    /// Answers the question of a paused folder.
    fn answer_folder(&self, _a: &FolderAnswer) -> Result<serde_json::Value, ApiError> {
        Err(ApiError::Failed("folders: not supported".into()))
    }
    /// The tokens of the person ([`crate::secrets`]).
    fn secrets(&self) -> Option<&Secrets> {
        None
    }
    /// The credentials for model providers ([`crate::credentials`]).
    fn credentials(&self) -> Option<&Credentials> {
        None
    }
    /// The same for the gw VM, for the stream of signatures ([`crate::signing`]) and the API of
    /// sekimore-gw ([`crate::secrets`]).
    fn open_gw(&self) -> Result<Stream, ApiError> {
        Err(ApiError::Failed("no gw VM".into()))
    }
    /// Passes one request on to sekimore-gw's API in the running gw VM.
    fn gateway(&self, _call: &GatewayCall) -> Result<GatewayAnswer, ApiError> {
        Err(ApiError::Failed("gateway: not supported".into()))
    }
    /// Brings what the gateway has for each zone's container there, or says why not.
    fn bundles(&self, _: &Bundles) -> Result<Vec<ZoneFiles>, ApiError> {
        Err(ApiError::Failed("bundles: not supported".into()))
    }
    /// Has sekimore-gw take its rules over its API, signed by one of these keys.
    fn gateway_keys(&self, _keys: &GatewayKeys) -> Result<serde_json::Value, ApiError> {
        Err(ApiError::Failed("gateway: not supported".into()))
    }
    /// Every zone VM ([`crate::vms::list`]).
    fn zone_vms(&self) -> Result<ZoneVms, VmsError> {
        Err(VmsError::Failed("zone VMs: not supported".into()))
    }
    /// Records a new zone VM ([`crate::vms::create`]).
    fn create_vm(&self, _c: &CreateVm) -> Result<ZoneVm, VmsError> {
        Err(VmsError::Failed("zone VMs: not supported".into()))
    }
    /// Deletes a zone VM that does not run ([`crate::vms::destroy`]).
    fn destroy_vm(&self, _name: &str) -> Result<Destroyed, VmsError> {
        Err(VmsError::Failed("zone VMs: not supported".into()))
    }
    /// Starts one named zone VM, and the gw VM with it when none runs ([`named`]).
    fn up_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        Err(ApiError::Failed(format!("up {name}: not supported")))
    }
    /// Stops one named zone VM, and the gw VM with it when it was the last zone VM.
    fn down_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        Err(ApiError::Failed(format!("down {name}: not supported")))
    }
    /// Gives a zone VM that does not run another name ([`crate::vms::rename`]).
    fn rename_vm(&self, _name: &str, _to: &str) -> Result<ZoneVm, VmsError> {
        Err(VmsError::Failed("zone VMs: not supported".into()))
    }
    /// Every key of the host config ([`crate::hostconfig::list`]).
    fn host_config(&self) -> Result<HostConfig, ConfigError> {
        Err(ConfigError::Failed("host config: not supported".into()))
    }
    /// Sets or unsets a key of the host config ([`crate::hostconfig::set`]).
    fn set_config(&self, _c: &SetConfig) -> Result<ConfigChange, ConfigError> {
        Err(ConfigError::Failed("host config: not supported".into()))
    }
}

#[derive(Debug, Clone)]
pub struct Timing {
    /// From the VMM's start to the guest's first answer.
    pub ctl: Duration,
    /// After the guest's poweroff, for the VMM to exit.
    pub poweroff: Duration,
    /// After the REPL's quit, for the VMM to exit.
    pub quit: Duration,
    /// In `up`, for a VMM that is ending: longer than the VMM's own limits.
    pub ending: Duration,
    pub poll: Duration,
    /// One control-channel probe in `status`.
    pub probe: Duration,
    /// For both ends of the wires to connect, once the VMs answer.
    pub wires: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            ctl: Duration::from_secs(300),
            poweroff: Duration::from_secs(60),
            quit: Duration::from_secs(10),
            ending: Duration::from_secs(40),
            poll: Duration::from_secs(2),
            probe: Duration::from_secs(3),
            // the gw VM waits up to 10 s for the gateway to take a wire, then tries again
            wires: Duration::from_secs(20),
        }
    }
}

/// The probe of a VM with a direct boot, which also reads what the guest knows of Debian's newest
/// kernel (image/gw/boot.sh writes it: `<release> <Unix time>`).
const READ_KERNEL_HINT: &str = "cat /var/lib/sekivm/newest-kernel 2>/dev/null; true";

/// The newer kernel than `running` that the guest's answer names, and when it looked. The answer is
/// the guest's: only a well-formed one counts, and nothing else of it is passed on.
fn kernel_hint(answer: &str, running: &str) -> (Option<String>, Option<u64>) {
    let mut w = answer.split_whitespace();
    let (Some(release), Some(at), None) = (w.next(), w.next(), w.next()) else {
        return (None, None);
    };
    let Ok(at) = at.parse() else {
        return (None, None);
    };
    (
        is_newer(release, running).then(|| release.to_string()),
        Some(at),
    )
}

struct Vm {
    name: &'static str,
    spec: VmSpec,
    state: VmState,
    proc: Option<Proc>,
    error: Option<String>,
    /// What its VMM's last end had to say.
    note: Option<String>,
}

impl Vm {
    /// What a boot that failed before the first answer had to do with a direct boot, for its
    /// error: the kernel is the image's, so the disk may have come to lack its modules.
    fn direct_hint(&self) -> String {
        match self.proc.as_ref().map(|p| p.boot()) {
            Some(Boot::Direct { release }) if self.state == VmState::Starting => format!(
                " (direct boot of kernel {release}: if the disk has no /lib/modules/{release} any more, build the image again)"
            ),
            _ => String::new(),
        }
    }

    fn on(&mut self, ev: Event) {
        if let Some(s) = next(self.state, ev) {
            self.state = s;
        }
    }

    /// Its VMM is ending: only a part of it is left.
    fn ending(&self) -> bool {
        self.proc.as_ref().is_some_and(|p| p.ending())
    }

    /// Its VMM has ended.
    fn gone(&mut self) {
        self.note = self.proc.take().and_then(|p| p.note());
    }

    /// Ends its VMM. One that does not end stays the VM's: nothing may start on its disk.
    fn kill(&mut self) -> Result<(), String> {
        let Some(p) = self.proc.as_mut() else {
            return Ok(());
        };
        if let Err(e) = p.kill() {
            let e = format!("{}: {e}", self.name);
            self.state = VmState::Failed;
            self.error = Some(e.clone());
            return Err(e);
        }
        self.gone();
        Ok(())
    }

    /// Notices a VMM that exited by itself.
    fn reap(&mut self, vmm: &str, logs: impl FnOnce() -> String) {
        let hint = self.direct_hint();
        let Some(p) = self.proc.as_mut() else { return };
        if let Ok(Some(code)) = p.try_wait() {
            self.gone();
            let was = self.state;
            self.on(Event::Exited);
            if self.state == VmState::Failed && was != VmState::Failed {
                self.error = Some(format!("{vmm} exited with {code}{hint}; see {}", logs()));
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
    relays: Vec<Option<Box<dyn Relay>>>,
    verified: Option<Verified>,
    /// What the running zone VM was asked to be, and what it is.
    sizes: Option<(ZoneSizes, ZoneSizes)>,
    /// What its start had to say.
    notes: Vec<String>,
    /// What the start under way did with the zone VM's saved state: for its answer only.
    resumed: Option<Resumed>,
    /// The named zone VMs that run.
    named: named::Zones,
}

pub struct Service<H: Host> {
    host: H,
    timing: Timing,
    inner: Mutex<Inner>,
    exit: AtomicBool,
    info: DaemonInfo,
    /// Synced while the zone VM runs.
    folders: Option<Folders>,
    signing: Arc<Signing>,
    secrets: Option<Arc<Secrets>>,
    credentials: Option<Arc<Credentials>>,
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
                note: None,
            })
            .collect();
        let info = DaemonInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            openvmm_commit: host.vmm_commit(),
            vmm: host.vmm_describe(),
            signing: Default::default(),
            secrets: vec![],
            proxy: None,
            credentials: vec![],
        };
        Service {
            host,
            timing,
            inner: Mutex::new(Inner {
                phase: Phase::Idle,
                vms,
                relays: WIRES.iter().map(|_| None).collect(),
                verified: None,
                sizes: None,
                notes: Vec::new(),
                resumed: None,
                named: Default::default(),
            }),
            exit: AtomicBool::new(false),
            info,
            folders: None,
            signing: Arc::default(),
            secrets: None,
            credentials: None,
        }
    }

    pub fn with_folders(self, folders: Folders) -> Self {
        Service {
            folders: Some(folders),
            ..self
        }
    }

    /// What `status` says of signatures.
    pub fn with_signing(mut self, signing: Arc<Signing>) -> Self {
        self.signing = signing;
        self
    }

    pub fn with_secrets(mut self, secrets: Arc<Secrets>) -> Self {
        self.secrets = Some(secrets);
        self
    }

    pub fn with_credentials(mut self, credentials: Arc<Credentials>) -> Self {
        self.credentials = Some(credentials);
        self
    }

    /// `down` finished: the daemon should exit once it has answered.
    pub fn exit_requested(&self) -> bool {
        self.exit.load(Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_folders(&self) {
        if let Some(f) = &self.folders {
            f.start();
        }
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

    fn bring_up(&self, fresh: bool) -> Result<(), String> {
        let verified = self.host.verify()?;
        // a VMM left by a daemon that was killed is still ending: its sockets and disk first
        let specs: Vec<VmSpec> = self.lock().vms.iter().map(|v| v.spec.clone()).collect();
        let sizes = self.host.sizes()?;
        for s in &specs {
            self.host.wait_free(s)?;
        }
        let said = self.host.disk_note();
        // before the disk may grow: a state saved with another disk is no state
        let saved = self.usable_save(&verified.sha256, sizes.as_ref(), fresh);
        if let Some(s) = &sizes {
            self.host.fit_disk(s)?;
            let mut g = self.lock();
            if let Some(vm) = g.vms.iter_mut().find(|v| v.name == "zone") {
                vm.spec.mem = format!("{}M", s.memory_mib);
                vm.spec.cpus = s.cpus;
            }
        }
        self.host
            .clean()
            .map_err(|e| format!("clearing the run directory: {e}"))?;
        for (i, w) in WIRES.iter().enumerate() {
            let r = self.host.start_relay(w)?;
            self.lock().relays[i] = Some(r);
        }
        let slots = self.gw_fresh_ports()?;
        {
            let mut g = self.lock();
            g.verified = Some(verified);
            g.named.slots = slots;
        }
        let n = self.lock().vms.len();
        for i in 0..n {
            // a zone VM to be restored waits for the gw VM
            if saved.is_none() || self.lock().vms[i].name != DEFAULT_VM {
                self.start_at(i, None)?;
            }
        }
        if let Some(s) = saved {
            // its state is used once: only with a gw VM that answers, and taken away before the
            // restore, whatever that does
            self.wait_ctl(Some("gw"), self.timing.ctl)?;
            let file = self.take_save(&s);
            let i = self.lock().vms.iter().position(|v| v.name == DEFAULT_VM);
            if let Err(e) = self.start_at(i.ok_or("no zone VM")?, file.clone()) {
                // used once: not left for a later up
                if let Some(f) = &file {
                    let _ = saves::remove_any(f);
                }
                return Err(e);
            }
            if let Some(f) = file {
                self.restored(&f, s.at)?;
            }
        }
        self.wait_ctl(None, self.timing.ctl)?;
        if let Some(s) = sizes {
            self.apply_sizes(s)?;
        }
        self.lock().notes.extend(said);
        Ok(())
    }

    /// Starts the VM at `i`, from its saved state at `restore` if there is one.
    fn start_at(&self, i: usize, restore: Option<std::path::PathBuf>) -> Result<(), String> {
        let mut g = self.lock();
        let mut spec = g.vms[i].spec.clone();
        spec.restore = restore;
        let direct = self.host.prepare_boot(&spec)?;
        let verified = g.verified.as_ref().ok_or("the VMM is not verified")?;
        let p = self.host.start_vm(verified, &spec, direct)?;
        g.vms[i].proc = Some(p);
        Ok(())
    }

    /// The zone VM's saved state when the next start may restore it. Any other is discarded, and
    /// the zone VM boots from its disk: then [`Inner::resumed`] says why.
    pub(super) fn usable_save(
        &self,
        vmm_sha256: &str,
        sizes: Option<&ZoneSizes>,
        fresh: bool,
    ) -> Option<saves::Saved> {
        let paths = self.host.paths()?;
        let spec = self
            .lock()
            .vms
            .iter()
            .find(|v| v.name == DEFAULT_VM)?
            .spec
            .clone();
        // a VMM that cannot restore has never saved
        spec.machine_id.as_ref()?;
        let saved = match saves::read(paths, DEFAULT_VM) {
            Ok(Some(s)) => s,
            Ok(None) => {
                // what a save or a restore cut short left
                let _ = saves::forget(paths, DEFAULT_VM);
                return None;
            }
            Err(e) => {
                self.lock().resumed = Some(Resumed {
                    saved_at: 0,
                    restored: false,
                    why: Some(e),
                });
                let _ = saves::forget(paths, DEFAULT_VM);
                return None;
            }
        };
        let why = if fresh {
            None
        } else {
            let (memory, cpus) = sizes.map_or_else(
                || {
                    let mib = sekimore_vm_vmm::vfkit::mem_mib(&spec.mem).unwrap_or_default();
                    (mib, spec.cpus)
                },
                |s| (s.memory_mib, s.cpus),
            );
            match saves::binding(paths, DEFAULT_VM, vmm_sha256, memory, cpus) {
                Ok(now) => saves::mismatch(&saved.binding, &now).or_else(|| {
                    // the disk grows to the settings before the start: the memory knows the
                    // shorter one (a smaller size leaves the disk as it is)
                    let want = sizes.map_or(0, |s| s.disk_mib << 20);
                    (saved.binding.disk.len < want).then(|| {
                        format!(
                            "the settings ask for a disk of {} MiB, it was saved with {} MiB",
                            want >> 20,
                            saved.binding.disk.len >> 20
                        )
                    })
                }),
                Err(e) => Some(e),
            }
        };
        if fresh || why.is_some() {
            let gone = saves::forget(paths, DEFAULT_VM).err();
            self.lock().resumed = Some(Resumed {
                saved_at: saved.at,
                restored: false,
                why: match (why, gone) {
                    (Some(w), Some(g)) => Some(format!("{w}; and it could not be removed: {g}")),
                    (w, g) => w.or(g),
                },
            });
            return None;
        }
        Some(saved)
    }

    /// Takes the saved state away to restore it from where it then is; `None`: it could not be
    /// taken, and the zone VM boots from its disk.
    pub(super) fn take_save(&self, s: &saves::Saved) -> Option<std::path::PathBuf> {
        let paths = self.host.paths()?;
        match saves::take(paths, &s.vm) {
            Ok(f) => Some(f),
            Err(e) => {
                let _ = saves::forget(paths, &s.vm);
                self.lock().resumed = Some(Resumed {
                    saved_at: s.at,
                    restored: false,
                    why: Some(e),
                });
                None
            }
        }
    }

    /// The zone VM was started from its saved state at `file`: once it answers, its clock is set,
    /// which stood still since the save. One that does not answer in time is booted from its disk.
    /// The state is removed either way. An error: the zone VM did not start at all.
    pub(super) fn restored(&self, file: &std::path::Path, at: u64) -> Result<(), String> {
        let r = self.wait_ctl(Some(DEFAULT_VM), RESTORE_LIMIT.min(self.timing.ctl));
        let gone = saves::remove_any(file).err();
        let mut resumed = Resumed {
            saved_at: at,
            restored: r.is_ok(),
            why: None,
        };
        match r {
            Ok(()) => {
                if let Err(e) = self.set_clock() {
                    let mut g = self.lock();
                    g.notes.push(format!(
                        "the zone VM's clock was not set after its resume: {e}"
                    ));
                }
            }
            Err(e) => {
                resumed.why = Some(format!("it could not be restored: {e}"));
                self.boot_zone_again()?;
            }
        }
        if let Some(g) = gone {
            self.lock().notes.push(format!(
                "the saved state of the zone VM was not removed: {}: {g}",
                file.display()
            ));
        }
        self.lock().resumed = Some(resumed);
        Ok(())
    }

    /// Sets the restored zone VM's clock to the host's.
    fn set_clock(&self) -> Result<(), String> {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        let cmd = format!(
            "date -u -s @{}.{:09} >/dev/null",
            t.as_secs(),
            t.subsec_nanos()
        );
        match self.host.exec(DEFAULT_VM, &cmd, Duration::from_secs(10)) {
            Ok((_, 0)) => Ok(()),
            Ok((out, code)) => Err(format!("exit {code}: {}", out.trim())),
            Err(e) => Err(e),
        }
    }

    /// Ends the zone VM whose restore failed and boots it from its disk; the gw VM and the relays
    /// stay.
    fn boot_zone_again(&self) -> Result<(), String> {
        let i = self
            .lock()
            .vms
            .iter()
            .position(|v| v.name == DEFAULT_VM)
            .ok_or("no zone VM")?;
        self.lock().vms[i].kill()?;
        let spec = self.lock().vms[i].spec.clone();
        self.host.wait_free(&spec)?;
        self.host
            .clean_vm(DEFAULT_VM)
            .map_err(|e| format!("clearing the zone VM's socket: {e}"))?;
        let direct = self.host.prepare_boot(&spec)?;
        let mut g = self.lock();
        let g = &mut *g;
        let v = &mut g.vms[i];
        v.error = None;
        if v.state != VmState::Failed {
            v.state = VmState::Stopped;
        }
        v.on(Event::Start);
        let verified = g.verified.as_ref().ok_or("the VMM is not verified")?;
        v.proc = Some(self.host.start_vm(verified, &v.spec, direct)?);
        Ok(())
    }

    /// Saves the running zone VM's state. An error: nothing is saved, and the zone VM runs on
    /// unless the error says otherwise.
    fn save_zone(&self) -> Result<(), ApiError> {
        let failed = |e: String| ApiError::Failed(e);
        let paths = self
            .host
            .paths()
            .ok_or_else(|| failed("no home folder".into()))?;
        let (i, spec, sha) = {
            let mut g = self.lock();
            for vm in g.vms.iter_mut() {
                let name = vm.name;
                vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
            }
            let i = g
                .vms
                .iter()
                .position(|v| v.name == DEFAULT_VM)
                .ok_or_else(|| failed("no zone VM".into()))?;
            let v = &g.vms[i];
            if v.state != VmState::Running || v.proc.is_none() {
                return Err(ApiError::Busy(
                    "the zone VM does not run: there is nothing to suspend".into(),
                ));
            }
            if v.spec.machine_id.is_none() {
                return Err(failed(format!(
                    "{} cannot save a VM yet on this system",
                    self.host.vmm_name()
                )));
            }
            let sha = g.verified.as_ref().map(|v| v.sha256.clone());
            let sha = sha.ok_or_else(|| failed("the VMM is not verified: run up".into()))?;
            (i, v.spec.clone(), sha)
        };
        let memory = sekimore_vm_vmm::vfkit::mem_mib(&spec.mem).unwrap_or_default();
        let writing = saves::prepare(paths, DEFAULT_VM).map_err(failed)?;
        let need = memory + saves::MARGIN_MIB;
        let dir = saves::dir(paths, DEFAULT_VM);
        match crate::sys::free_mib(&dir) {
            Ok(free) if free < need => {
                return Err(failed(format!(
                    "{free} MiB are free at {}, and the saved state may take {need} MiB: nothing was changed",
                    dir.display()
                )))
            }
            Ok(_) => {}
            Err(e) => return Err(failed(format!("{}: {e}", dir.display()))),
        }
        // less to write: the guest's page cache; and its own writes on their way to the disk
        let _ = self.host.exec(
            DEFAULT_VM,
            "sync; echo 3 > /proc/sys/vm/drop_caches",
            Duration::from_secs(60),
        );
        // no file of the synced folders in flight across the save
        if let Some(f) = &self.folders {
            f.stop();
        }
        let mut p = {
            let mut g = self.lock();
            let v = &mut g.vms[i];
            v.on(Event::Stop);
            v.proc.take().ok_or_else(|| failed("no zone VM".into()))?
        };
        if let Err(e) = p.save(&writing) {
            let paused = e.to_string().contains(sekimore_vm_vmm::STAYS_PAUSED);
            {
                let mut g = self.lock();
                let v = &mut g.vms[i];
                v.proc = Some(p);
                if paused {
                    // it does not run on: down ends its VMM, up boots it again
                    v.state = VmState::Failed;
                    v.error = Some(format!(
                        "{}: it was not saved: {e}{}",
                        v.name,
                        save_hint(&e.to_string())
                    ));
                } else {
                    v.state = VmState::Running;
                }
            }
            let _ = saves::remove_any(&writing);
            if !paused {
                self.start_folders();
            }
            return Err(failed(format!(
                "the zone VM was not saved: {e}{}",
                save_hint(&e.to_string())
            )));
        }
        // the VMM stops the saved VM and exits
        let end = Instant::now() + self.timing.poweroff;
        let ended = loop {
            match p.try_wait() {
                Ok(Some(_)) => break Ok(()),
                _ if Instant::now() >= end => break p.kill(),
                _ => std::thread::sleep(self.timing.poll.min(Duration::from_millis(100))),
            }
        };
        let mut g = self.lock();
        let v = &mut g.vms[i];
        if let Err(e) = ended {
            v.proc = Some(p);
            v.state = VmState::Failed;
            v.error = Some(format!("{}: {e}", v.name));
            drop(g);
            let _ = saves::remove_any(&writing);
            return Err(failed(format!(
                "the zone VM was saved, but its VMM did not end: {e}. The state is not kept"
            )));
        }
        v.note = p.note();
        drop(p);
        v.on(Event::Exited);
        drop(g);
        // the disk as the saved memory knows it, now that nothing writes it any more
        saves::binding(paths, DEFAULT_VM, &sha, memory, spec.cpus)
            .and_then(|b| saves::keep(paths, DEFAULT_VM, saves::now(), &b))
            .map_err(|e| {
                let _ = saves::remove_any(&writing);
                failed(format!(
                    "the zone VM's state was saved but cannot be kept: {e}. The next up boots it from its disk"
                ))
            })?;
        Ok(())
    }

    /// Gives the containers in the zone VM that just started their parts. An error when a limit
    /// is not in force: one container could take what is the other's.
    fn apply_sizes(&self, want: ZoneSizes) -> Result<(), String> {
        let (out, code) = self
            .host
            .exec("zone", &sizes::script(&want), SIZES_TIMEOUT)
            .map_err(|e| format!("the containers' sizes: {e}"))?;
        if code != 0 {
            let out: String = out
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .collect();
            return Err(format!(
                "the containers' limits are not in force: {}",
                out.split_whitespace().collect::<Vec<_>>().join(" ")
            ));
        }
        let (is, mut notes) = sizes::applied(&want, &out);
        let want = sizes::settled(&want, &is);
        if let Err(e) = self.host.remember(&want, &is) {
            notes.push(format!("the zone VM's sizes were not kept: {e}"));
        }
        let mut g = self.lock();
        g.sizes = Some((want, is));
        g.notes = notes;
        Ok(())
    }

    /// Waits until every wire is connected at both ends, or `timing.wires`: what a zone sends before
    /// is lost, and a DNS query is not sent again for seconds. The wires that are not, each with why.
    /// Without a VM or a relay there is nothing to wait for, and with closed zones not for the
    /// gateway's end.
    fn wait_wires(&self, wait: Wait) -> Vec<String> {
        let end = Instant::now() + self.timing.wires;
        loop {
            let (open, vain): (Vec<String>, bool) = {
                let mut g = self.lock();
                if g.phase == Phase::Idle {
                    for vm in g.vms.iter_mut() {
                        let name = vm.name;
                        vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
                    }
                }
                let gone: Vec<String> = g
                    .vms
                    .iter()
                    .filter(|v| v.state != VmState::Running)
                    .map(|v| format!("the {} VM does not run", v.name))
                    .collect();
                if !gone.is_empty() {
                    return gone;
                }
                let vain = g
                    .relays
                    .iter()
                    .any(|r| !r.as_ref().is_some_and(|r| r.running()));
                let open = WIRES
                    .iter()
                    .zip(&g.relays)
                    .filter_map(|(w, r)| {
                        let st = r.as_ref().filter(|r| r.running()).map(|r| r.stats());
                        let s = relay::wire_status(w.name, w.port, st.is_some(), st.as_ref());
                        let why = match (s.relay, s.gw || wait.closed, s.zone) {
                            (true, true, true) => return None,
                            (false, ..) => "its relay does not run",
                            (_, false, _) => "the gw VM is not connected to it",
                            _ => "the zone VM is not connected to it",
                        };
                        Some(format!(
                            "{} has no network: wire {}, {why}",
                            w.tenant, w.name
                        ))
                    })
                    .collect();
                (open, vain)
            };
            if open.is_empty() || vain || Instant::now() >= end {
                return open;
            }
            std::thread::sleep(self.timing.poll.min(Duration::from_millis(20)));
        }
    }

    /// The status once the containers can be used. One that cannot in time is said, not an
    /// error: the VMs keep running, so a person can look into it.
    fn when_ready(&self, wait: Wait) -> Status {
        let mut not_ready = self.wait_wires(wait);
        not_ready.extend(
            match self
                .host
                .exec("zone", &sizes::ready_script(READY_LIMIT), READY_TIMEOUT)
            {
                Ok((out, 0)) => sizes::not_ready(&out),
                Ok((_, code)) => vec![format!("the containers were not asked: exit {code}")],
                Err(e) => vec![format!("the containers were not asked: {e}")],
            },
        );
        Status {
            not_ready,
            ..self.status()
        }
    }

    /// The sizes and what is to be said of them, for the status.
    fn sizes_now(&self) -> (Option<ZoneSizes>, Vec<String>) {
        let (now, mut notes) = {
            let g = self.lock();
            (g.sizes.clone(), g.notes.clone())
        };
        let next = self.host.sizes();
        let sizes = match (now, next) {
            (Some((asked, is)), Ok(Some(next))) => {
                if next != asked {
                    notes.push(format!(
                        "the settings ask for {} at the zone VM's next start: down, then up",
                        sizes::summary(&next)
                    ));
                }
                Some(is)
            }
            (Some((_, is)), Ok(None)) => Some(is),
            (now, Err(e)) => {
                notes.push(format!("the next up will refuse the settings: {e}"));
                now.map(|(_, is)| is)
            }
            (None, Ok(next)) => next,
        };
        if let Some(n) = sizes
            .as_ref()
            .and_then(|s| self.host.space_note(s.disk_mib))
        {
            notes.push(n);
        }
        (sizes, notes)
    }

    /// Waits until every starting VM (`only`: that one) answers on its control channel; an error
    /// when one of them fails or the time is up. With `only`, another VM failing meanwhile is
    /// not this wait's business (it shows in the status).
    fn wait_ctl(&self, only: Option<&'static str>, limit: Duration) -> Result<(), String> {
        let end = Instant::now() + limit;
        // one VM restarting: look more often, the others are not waited for
        let poll = match only {
            Some(_) => self.timing.poll.min(Duration::from_millis(250)),
            None => self.timing.poll,
        };
        loop {
            let pending: Vec<&'static str> = {
                let mut g = self.lock();
                for vm in g.vms.iter_mut() {
                    if only.is_some_and(|n| n != vm.name) {
                        continue;
                    }
                    let name = vm.name;
                    vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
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
                    .filter(|v| v.state == VmState::Starting && only.is_none_or(|n| n == v.name))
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
                    drop(g);
                    if name == DEFAULT_VM {
                        self.tell_default_wires();
                    }
                }
            }
            if Instant::now() >= end {
                let hints: String = self.lock().vms.iter().map(Vm::direct_hint).collect();
                return Err(format!(
                    "no control channel within {}s{hints}",
                    limit.as_secs()
                ));
            }
            std::thread::sleep(poll);
        }
    }

    /// Stops everything: guests (poweroff, then quit, then kill), relays, sockets. An error: a VMM
    /// that is still there all the same.
    fn tear_down(&self, mark_stopped: bool) -> Result<(), String> {
        if let Some(f) = &self.folders {
            f.stop();
        }
        let named_left = self.stop_all_named();
        let running: Vec<&'static str> = {
            let mut g = self.lock();
            for vm in g.vms.iter_mut() {
                let name = vm.name;
                vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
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
        let mut forced = Vec::new();
        if !running.is_empty() {
            self.wait_exit(self.timing.poweroff);
            {
                let mut g = self.lock();
                for vm in g.vms.iter_mut() {
                    if let Some(p) = vm.proc.as_mut() {
                        forced.push(vm.name);
                        let _ = p.quit();
                    }
                }
            }
            self.wait_exit(self.timing.quit);
        }
        let mut left = Vec::new();
        let mut g = self.lock();
        for vm in g.vms.iter_mut() {
            if let Err(e) = vm.kill() {
                left.push(e);
                continue;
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
            let note = vm.note.take();
            if mark_stopped {
                vm.error = match forced.contains(&vm.name) {
                    true => Some(self.by_force()),
                    false => note,
                };
            }
        }
        for r in g.relays.iter_mut() {
            if let Some(mut r) = r.take() {
                r.stop();
            }
        }
        g.verified = None;
        g.named.alone = false;
        g.sizes = None;
        g.notes.clear();
        g.resumed = None;
        drop(g);
        let _ = self.host.clean();
        left.extend(named_left);
        if left.is_empty() {
            Ok(())
        } else {
            Err(left.join("; "))
        }
    }

    fn by_force(&self) -> String {
        format!(
            "did not power off within {} s: stopped by force; what it had not written may be lost",
            self.timing.poweroff.as_secs()
        )
    }

    /// Notices the VMMs that exited, and waits for one that is just ending: a guest that powered
    /// off a moment ago does not run.
    fn reap_all(&self) -> std::sync::MutexGuard<'_, Inner> {
        let end = Instant::now() + self.timing.ending;
        loop {
            let mut g = self.lock();
            let mut ending = false;
            for vm in g.vms.iter_mut() {
                let name = vm.name;
                vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
                ending |= vm.ending();
            }
            if !ending || Instant::now() >= end {
                return g;
            }
            drop(g);
            std::thread::sleep(self.timing.poll.min(Duration::from_millis(200)));
        }
    }

    /// Powers the VM at `i` off (poweroff, then quit, then kill), as `tear_down` does for all.
    /// `Some`: it did not end by itself, in words. An error: it is still there.
    fn stop_one(&self, i: usize) -> Result<Option<String>, String> {
        let name = {
            let mut g = self.lock();
            let vm = &mut g.vms[i];
            if vm.proc.is_none() {
                return Ok(None);
            }
            vm.on(Event::Stop);
            vm.name
        };
        let _ = self
            .host
            .exec(name, "systemctl poweroff", Duration::from_secs(10));
        for (d, step) in [(self.timing.poweroff, 0), (self.timing.quit, 1)] {
            let end = Instant::now() + d;
            loop {
                let mut g = self.lock();
                let vm = &mut g.vms[i];
                match vm.proc.as_mut().map(|p| p.try_wait()) {
                    None => return Ok((step > 0).then(|| self.by_force())),
                    Some(Ok(Some(_))) => {
                        vm.gone();
                        vm.on(Event::Exited);
                        let note = vm.note.take();
                        return Ok(if step > 0 {
                            Some(self.by_force())
                        } else {
                            note
                        });
                    }
                    _ => {}
                }
                if Instant::now() >= end {
                    if step == 0 {
                        if let Some(p) = vm.proc.as_mut() {
                            let _ = p.quit();
                        }
                    }
                    break;
                }
                drop(g);
                std::thread::sleep(self.timing.poll.min(Duration::from_millis(100)));
            }
        }
        let mut g = self.lock();
        let vm = &mut g.vms[i];
        if vm.proc.is_some() {
            vm.kill()?;
            vm.on(Event::Exited);
        }
        Ok(Some(self.by_force()))
    }

    /// `Err((false, why))`: refused, nothing was touched; `Err((true, why))`: the VM did not
    /// come back. `Ok(Some)`: it runs again, but did not end by itself before, in words.
    fn restart_vm(&self, vm: &str) -> Result<Option<String>, (bool, String)> {
        let i = {
            let mut g = self.lock();
            for v in g.vms.iter_mut() {
                let name = v.name;
                v.reap(self.host.vmm_name(), || self.host.vm_logs(name));
            }
            let Some(i) = g.vms.iter().position(|v| v.name == vm) else {
                return Err((false, format!("no VM named {vm}")));
            };
            // their wires go through it, and a restart would not add them again
            let named: Vec<String> = g.named.names();
            if i == 0 && !named.is_empty() {
                return Err((
                    false,
                    format!(
                        "restart gw: {} run on it: {} first",
                        named.join(", "),
                        named
                            .iter()
                            .map(|n| format!("sekimore-vm down {n}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
            let relays_up = g
                .relays
                .iter()
                .all(|r| r.as_ref().is_some_and(|r| r.running()));
            let others_up = g
                .vms
                .iter()
                .enumerate()
                .all(|(j, v)| j == i || v.state == VmState::Running);
            if !relays_up || !others_up || g.verified.is_none() {
                return Err((
                    false,
                    format!(
                        "restart {vm} keeps the other VMs and the relays running, and they are not all up: run up"
                    ),
                ));
            }
            i
        };
        let slots = match i {
            0 => self.gw_fresh_ports().map_err(|e| (false, e))?,
            _ => self.lock().named.slots,
        };
        let spec = self.lock().vms[i].spec.clone();
        // a VM whose next boot cannot be prepared is left running
        let direct = self.host.prepare_boot(&spec).map_err(|e| (false, e))?;
        let forced = self.stop_one(i).map_err(|e| (true, e))?;
        // the VMM that just exited may still hold the VM (vfkit's disk lock)
        self.host.wait_free(&spec).map_err(|e| (true, e))?;
        self.host
            .clean_vm(vm)
            .map_err(|e| (true, format!("clearing {vm}'s socket: {e}")))?;
        {
            let mut g = self.lock();
            let g = &mut *g;
            let v = &mut g.vms[i];
            v.error = None;
            // Stopped (asked) or Failed (it had died): both start again
            if v.state == VmState::Stopping {
                v.state = VmState::Stopped;
            }
            v.on(Event::Start);
            let Some(verified) = g.verified.as_ref() else {
                return Err((true, "the VMM is not verified: run up".into()));
            };
            let p = self
                .host
                .start_vm(verified, &v.spec, direct)
                .map_err(|e| (true, e))?;
            v.proc = Some(p);
            if i == 0 {
                g.named.slots = slots;
            }
        }
        let name = self.lock().vms[i].name;
        self.wait_ctl(Some(name), self.timing.ctl)
            .map_err(|e| (true, e))?;
        Ok(forced)
    }

    /// 409 while an up or down is under way (it may be copying or starting a disk, or about to)
    /// and while the named zone VM `name` runs: its disk is in use. Held until the guard drops.
    fn not_running(
        &self,
        paths: &crate::config::Paths,
        name: &str,
    ) -> Result<Release<'_, H>, VmsError> {
        drop(self.claim().map_err(|e| {
            VmsError::Conflict(format!("{e}: nothing changed, {name} is as it was"))
        })?);
        let release = self.release_on_drop();
        match vms::find(paths, name) {
            Ok(f) if self.named_busy(&f.id) => Err(VmsError::Conflict(format!(
                "{name} runs: sekimore-vm down {name} first"
            ))),
            _ => Ok(release),
        }
    }

    /// The zone VM `name` as `ls` shows it.
    fn one_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        let l = self
            .zone_vms()
            .map_err(|e| ApiError::Failed(e.to_string()))?;
        l.vms
            .into_iter()
            .find(|v| v.name == name)
            .ok_or_else(|| ApiError::Failed(format!("{name}: no zone VM of that name")))
    }

    fn open(&self, vm: &str) -> Result<Stream, ApiError> {
        let up = |v: &Vm| v.name == vm && v.state == VmState::Running;
        if !self.lock().vms.iter().any(up) {
            return Err(ApiError::Busy(format!(
                "the {vm} VM does not run: sekimore-vm up starts it"
            )));
        }
        self.host.open(vm).map_err(ApiError::Failed)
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
                            vm.gone();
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
    fn zone_vms(&self) -> Result<ZoneVms, VmsError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| VmsError::Failed("no home folder".into()))?;
        let state = self
            .status()
            .vms
            .iter()
            .find(|v| v.name == DEFAULT_VM)
            .map_or(VmState::Stopped, |v| v.state);
        let g = self.lock();
        vms::list_with(paths, state, &|id| g.named.state(id))
    }
    fn create_vm(&self, c: &CreateVm) -> Result<ZoneVm, VmsError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| VmsError::Failed("no home folder".into()))?;
        vms::create(paths, c)
    }
    fn destroy_vm(&self, name: &str) -> Result<Destroyed, VmsError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| VmsError::Failed("no home folder".into()))?;
        let _held = self.not_running(paths, name)?;
        vms::destroy(paths, name)
    }
    fn rename_vm(&self, name: &str, to: &str) -> Result<ZoneVm, VmsError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| VmsError::Failed("no home folder".into()))?;
        let _held = self.not_running(paths, name)?;
        vms::rename(paths, name, to)
    }
    fn up_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        self.up_named(name)?;
        self.one_vm(name)
    }
    fn down_vm(&self, name: &str) -> Result<ZoneVm, ApiError> {
        self.down_named(name)?;
        self.one_vm(name)
    }
    fn host_config(&self) -> Result<HostConfig, ConfigError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| ConfigError::Failed("no home folder".into()))?;
        hostconfig::list(paths)
    }
    fn set_config(&self, c: &SetConfig) -> Result<ConfigChange, ConfigError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| ConfigError::Failed("no home folder".into()))?;
        match &c.value {
            Some(v) => hostconfig::set(paths, &c.key, v.clone()),
            None => hostconfig::unset(paths, &c.key),
        }
    }
    fn status(&self) -> Status {
        let (mut vms, relays): (Vec<VmStatus>, Vec<Option<Stats>>) = {
            let mut g = self.lock();
            let busy = g.phase == Phase::Busy;
            for vm in g.vms.iter_mut() {
                if !busy {
                    let name = vm.name;
                    vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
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
                    boot: v.proc.as_ref().map(|p| match p.boot() {
                        Boot::Uefi => "uefi".into(),
                        Boot::Direct { .. } => "direct".into(),
                    }),
                    kernel: v.proc.as_ref().and_then(|p| match p.boot() {
                        Boot::Uefi => None,
                        Boot::Direct { release } => Some(release),
                    }),
                    newer_kernel: None,
                    kernel_checked: None,
                    error: v.error.clone(),
                    disk: v.spec.disks[0].display().to_string(),
                    console: v.spec.console.display().to_string(),
                    saved: None,
                    resumed: None,
                })
                .collect();
            let relays = g
                .relays
                .iter()
                .map(|r| r.as_ref().filter(|r| r.running()).map(|r| r.stats()))
                .collect();
            (vms, relays)
        };
        if let Some(paths) = self.host.paths() {
            suspended(paths, &mut vms);
        }
        for v in vms.iter_mut() {
            if matches!(v.state, VmState::Running | VmState::Starting) {
                let cmd = if v.kernel.is_some() {
                    READ_KERNEL_HINT
                } else {
                    "true"
                };
                if let Ok((out, 0)) = self.host.exec(&v.name, cmd, self.timing.probe) {
                    v.ctl = true;
                    if let Some(k) = &v.kernel {
                        (v.newer_kernel, v.kernel_checked) = kernel_hint(&out, k);
                    }
                }
            }
        }
        let wires = WIRES
            .iter()
            .zip(relays)
            .map(|(w, st)| relay::wire_status(w.name, w.port, st.is_some(), st.as_ref()))
            .collect();
        let (sizes, notes) = self.sizes_now();
        Status {
            daemon: Some(DaemonInfo {
                signing: self.signing.status(),
                secrets: self
                    .secrets
                    .as_ref()
                    .map(|s| s.status())
                    .unwrap_or_default(),
                proxy: self.secrets.as_ref().and_then(|s| s.proxy_status()),
                credentials: self
                    .credentials
                    .as_ref()
                    .map(|c| c.status())
                    .unwrap_or_default(),
                ..self.info.clone()
            }),
            vms,
            wires,
            folders: self
                .folders
                .as_ref()
                .map(Folders::status)
                .unwrap_or_default(),
            sizes,
            notes,
            not_ready: Vec::new(),
        }
    }

    fn up(&self) -> Result<Status, ApiError> {
        self.up_with(Up::default())
    }

    fn suspend(&self, vm: &str) -> Result<Status, ApiError> {
        if vm == "gw" {
            return Err(ApiError::Bad(
                "the gw VM is never saved: it keeps the person's tokens in memory only".into(),
            ));
        }
        if vm != DEFAULT_VM {
            return Err(ApiError::Bad(format!(
                "{vm}: only the zone VM {DEFAULT_VM} runs yet"
            )));
        }
        drop(self.claim()?);
        let release = self.release_on_drop();
        // a suspend powers the gw VM off, and with it named zone VMs, which are not saved: what
        // is in their memory would be lost without a word
        let named: Vec<String> = self.lock().named.names();
        if !named.is_empty() {
            return Err(ApiError::Failed(format!(
                "{} run beside it and would be powered off, not saved: {} first",
                named.join(", "),
                named
                    .iter()
                    .map(|n| format!("sekimore-vm down {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        self.save_zone()?;
        // the rest as with down: the gw VM powers off, the relays stop, the daemon exits
        self.tear_down(true).map_err(|e| {
            ApiError::Failed(format!(
                "the zone VM is saved, but not all else is down: {e}. Run down"
            ))
        })?;
        self.lock().phase = Phase::Exiting;
        drop(release);
        self.exit.store(true, Ordering::SeqCst);
        let mut st = self.status();
        st.daemon = None;
        Ok(st)
    }

    fn up_with(&self, o: Up) -> Result<Status, ApiError> {
        let ends: Vec<Option<String>>;
        {
            drop(self.claim()?);
            let mut g = self.reap_all();
            let relays_up = g
                .relays
                .iter()
                .all(|r| r.as_ref().is_some_and(|r| r.running()));
            if relays_up
                && g.vms
                    .iter()
                    .all(|v| v.state == VmState::Running && !v.ending())
            {
                g.phase = Phase::Idle;
                drop(g);
                self.start_folders();
                return Ok(self.status());
            }
            drop(g);
            // the gw VM runs for named zone VMs: the default one starts beside them
            if self.named_beside() {
                let _release = self.release_on_drop();
                let r = self.up_beside(o.fresh);
                let resumed = self.lock().resumed.take();
                return r.map(|mut st| {
                    if let Some(v) = st.vms.iter_mut().find(|v| v.name == DEFAULT_VM) {
                        v.resumed = resumed;
                    }
                    st
                });
            }
            let mut g = self.lock();
            ends = g.vms.iter_mut().map(|v| v.note.take()).collect();
            let leftovers =
                g.vms.iter().any(|v| v.proc.is_some()) || g.relays.iter().any(|r| r.is_some());
            drop(g);
            if leftovers {
                if let Err(e) = self.tear_down(true) {
                    self.lock().phase = Phase::Idle;
                    return Err(ApiError::Failed(format!("nothing was started: {e}")));
                }
            }
            let mut g = self.lock();
            for vm in g.vms.iter_mut() {
                vm.error = None;
                vm.on(Event::Start);
            }
        }
        let _release = self.release_on_drop();
        let r = self.bring_up(o.fresh);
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
            // what is left has its own error in the status
            let _ = self.tear_down(false);
        } else {
            self.start_folders();
        }
        drop(_release);
        let resumed = self.lock().resumed.take();
        r.map_err(ApiError::Failed)?;
        let mut st = self.status();
        // in this answer only: the VM that runs now has no fault
        for (v, why) in st.vms.iter_mut().zip(ends) {
            v.error = v
                .error
                .take()
                .or(why.map(|w| format!("before this start: {w}")));
            if v.name == DEFAULT_VM {
                v.resumed = resumed.clone();
            }
        }
        Ok(st)
    }

    fn ready(&self, wait: Wait) -> Status {
        self.when_ready(wait)
    }

    fn wires(&self, wait: Wait) -> Status {
        Status {
            not_ready: self.wait_wires(wait),
            ..self.status()
        }
    }

    fn up_gw(&self) -> Result<Status, ApiError> {
        self.up_gateway()?;
        Ok(self.status())
    }

    fn restart(&self, vm: &str) -> Result<Status, ApiError> {
        drop(self.claim()?);
        let release = self.release_on_drop();
        let r = self.restart_vm(vm);
        if let Err((true, e)) = &r {
            let mut g = self.lock();
            if let Some(v) = g.vms.iter_mut().find(|v| v.name == vm) {
                let _ = v.kill();
                v.state = VmState::Failed;
                v.error.get_or_insert_with(|| e.clone());
            }
        }
        drop(release);
        let forced = r.map_err(|(_, e)| ApiError::Failed(e))?;
        let mut st = self.status();
        // in this answer only: the VM that runs now has no fault
        if let (Some(why), Some(v)) = (forced, st.vms.iter_mut().find(|v| v.name == vm)) {
            v.error = Some(format!("before the restart: {why}"));
        }
        Ok(st)
    }

    fn open_zone(&self) -> Result<Stream, ApiError> {
        self.open("zone")
    }

    fn secrets(&self) -> Option<&Secrets> {
        self.secrets.as_deref()
    }

    fn credentials(&self) -> Option<&Credentials> {
        self.credentials.as_deref()
    }

    fn open_gw(&self) -> Result<Stream, ApiError> {
        self.open("gw")
    }

    fn folders(&self) -> Result<Status, ApiError> {
        // with the VMs down they are read at the next up
        let up = self
            .claim()?
            .vms
            .iter()
            .all(|v| v.state == VmState::Running);
        let release = self.release_on_drop();
        if up {
            self.start_folders();
        }
        drop(release);
        Ok(self.status())
    }

    fn answer_folder(&self, a: &FolderAnswer) -> Result<serde_json::Value, ApiError> {
        let f = self.folders.as_ref();
        f.ok_or_else(|| "no folder is synced".to_string())
            .and_then(|f| f.answer(a))
            .map_err(ApiError::Failed)?;
        Ok(serde_json::json!({}))
    }

    fn gateway(&self, call: &GatewayCall) -> Result<GatewayAnswer, ApiError> {
        gateway::check(call).map_err(ApiError::Bad)?;
        self.pass_on(call).map_err(ApiError::Failed)
    }

    fn bundles(&self, b: &Bundles) -> Result<Vec<ZoneFiles>, ApiError> {
        Ok(self.bundles(b.approved))
    }

    fn gateway_keys(&self, keys: &GatewayKeys) -> Result<serde_json::Value, ApiError> {
        self.set_keys(keys).map_err(ApiError::Failed)?;
        Ok(serde_json::json!({}))
    }

    fn down(&self) -> Result<Status, ApiError> {
        drop(self.claim()?);
        let release = self.release_on_drop();
        // with a VMM left the daemon stays: it alone can still end it
        self.tear_down(true)
            .map_err(|e| ApiError::Failed(format!("not all is down: {e}. Run down again")))?;
        self.lock().phase = Phase::Exiting;
        drop(release);
        self.exit.store(true, Ordering::SeqCst);
        let mut st = self.status();
        st.daemon = None;
        Ok(st)
    }
}

/// Marks a stopped zone VM with a saved state as suspended, with when and how large. What the
/// daemon's status and the CLI's without a daemon both show.
pub fn suspended(paths: &crate::config::Paths, vms: &mut [VmStatus]) {
    for v in vms.iter_mut() {
        // also after an up that failed before it restored the zone VM: the state is still there
        let down = matches!(v.state, VmState::Stopped | VmState::Failed) && v.pid.is_none();
        if v.name != DEFAULT_VM || !down {
            continue;
        }
        if let Ok(Some(s)) = saves::read(paths, DEFAULT_VM) {
            v.state = VmState::Suspended;
            v.saved = Some(Saved {
                at: s.at,
                bytes: s.bytes,
            });
        }
    }
}

#[cfg(test)]
mod tests;
