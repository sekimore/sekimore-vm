use super::*;
use crate::config::WireDef;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use sekimore_vm_proto::enter::{Ask, ToHost};
use sekimore_vm_proto::files::Set;
use sekimore_vm_vmm::boot::Direct;

#[derive(Default)]
struct ProcState {
    exited: Option<i32>,
    quit: bool,
    killed: bool,
    /// The process exits when asked to quit.
    exits_on_quit: bool,
    /// A process of its tree is still there after a kill.
    stays: bool,
    /// Its worker had to be ended.
    note: Option<String>,
    /// The VMM has ended, its worker has not.
    ending: bool,
    /// Why a save is refused.
    save_error: Option<String>,
}

struct FakeProc {
    pid: u32,
    boot: Boot,
    st: Arc<StdMutex<ProcState>>,
}

impl sekimore_vm_vmm::VmProcess for FakeProc {
    fn pid(&self) -> u32 {
        self.pid
    }
    fn boot(&self) -> Boot {
        self.boot.clone()
    }
    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.st.lock().unwrap().exited)
    }
    fn ending(&self) -> bool {
        self.st.lock().unwrap().ending
    }
    fn quit(&mut self) -> io::Result<()> {
        let mut s = self.st.lock().unwrap();
        s.quit = true;
        if s.exits_on_quit {
            s.exited = Some(0);
        }
        Ok(())
    }
    fn kill(&mut self) -> io::Result<()> {
        let mut s = self.st.lock().unwrap();
        s.killed = true;
        if s.stays {
            return Err(io::Error::other("not gone after 15 s: process 7"));
        }
        s.exited.get_or_insert(1);
        Ok(())
    }
    fn note(&self) -> Option<String> {
        self.st.lock().unwrap().note.clone()
    }
    /// As vfkit's: the state in a file, then the VMM exits.
    fn save(&mut self, path: &std::path::Path) -> io::Result<()> {
        let mut s = self.st.lock().unwrap();
        if let Some(e) = &s.save_error {
            return Err(io::Error::other(e.clone()));
        }
        std::fs::write(path, format!("saved:{}", self.pid))?;
        s.exited = Some(0);
        Ok(())
    }
}

/// A relay: running until stopped (`killed`) or marked dead (`exited`).
struct FakeRelay(
    Arc<StdMutex<usize>>,
    Arc<StdMutex<ProcState>>,
    Arc<StdMutex<bool>>,
);

impl Relay for FakeRelay {
    fn running(&self) -> bool {
        self.1.lock().unwrap().exited.is_none()
    }
    fn stats(&self) -> sekimore_vm_cable::Stats {
        let mut s = sekimore_vm_cable::Stats::default();
        // the gw VM's end connects after so many looks
        let mut late = self.0.lock().unwrap();
        s.ends[0].connected = *late == 0;
        *late = late.saturating_sub(1);
        s.ends[1].connected = !*self.2.lock().unwrap();
        s
    }
    fn stop(&mut self) {
        let mut s = self.1.lock().unwrap();
        s.killed = true;
        s.exited.get_or_insert(1);
    }
}

#[derive(Default)]
struct World {
    calls: Vec<String>,
    procs: Vec<(String, Arc<StdMutex<ProcState>>)>,
    /// exec "true" answers after this many probes per VM
    ctl_after: usize,
    probes: std::collections::HashMap<String, usize>,
    verify_error: Option<String>,
    /// this VM's openvmm exits during boot
    crash_on_boot: Option<String>,
    /// the relay cannot bind its sockets
    relay_fails: bool,
    /// guests power off when asked
    poweroff_works: bool,
    quit_works: bool,
    never_ctl: bool,
    /// the gw VM boots this kernel directly
    gw_kernel: Option<String>,
    /// what the gw VM's guest says about Debian's newest kernel
    kernel_hint: String,
    /// the boot files are not the pinned ones, or could not be copied
    boot_error: Option<String>,
    /// starting this VM kills the other one's process (it dies during a restart)
    kills_other_on_start: Option<String>,
    /// the zone VM's sizes, as the settings have them
    sizes: Option<Result<ZoneSizes, String>>,
    /// what sizes.sh in the zone VM prints, and its exit code
    sizes_out: (String, i32),
    remembered: Option<ZoneSizes>,
    disk_note: Option<String>,
    /// looks until the gw VM's end of a wire is connected
    late: Arc<StdMutex<usize>>,
    /// the zone VM's end is not connected
    zone_off: Arc<StdMutex<bool>>,
    /// what ready.sh in the zone VM prints
    ready: Option<Result<(String, i32), String>>,
    space: Option<String>,
    /// what the gateway answers for a zone's bundle: the code and the body
    bundles: std::collections::HashMap<&'static str, (u16, String)>,
    /// what it answers for a zone's credentials for model providers
    model_creds: std::collections::HashMap<&'static str, (u16, String)>,
    /// The gateway knows an upstream proxy.
    knows_proxy: bool,
    /// what the agent in the zone VM was handed, and what it answers
    handed: Vec<Set>,
    refuses: Option<&'static str>,
    /// what a save of the zone VM answers
    save_error: Option<String>,
    /// a restore of the zone VM fails: its VMM exits at once
    restore_fails: bool,
    /// the VMM to restore the zone VM does not start
    restore_start_fails: bool,
    /// Named zone VMs (runtime/named_tests.rs).
    named: named_tests::NamedWorld,
}

fn sizes_of(memory: u64) -> ZoneSizes {
    let c = |m| sekimore_vm_api::ContainerSizes {
        memory_mib: m,
        cpus: 4,
        processes: 2000,
        disk_mib: 30 << 10,
    };
    ZoneSizes {
        memory_mib: memory,
        cpus: 4,
        disk_mib: 100 << 10,
        work_mib: 20 << 10,
        sandbox: c(memory - 2048),
        trusted: c(1024),
    }
}

#[derive(Clone)]
/// The world of the VMs, and where things are kept (the zone VMs' names), if anywhere.
struct Fake(Arc<StdMutex<World>>, Option<crate::config::Paths>);

impl Fake {
    fn new(f: impl FnOnce(&mut World)) -> Fake {
        let mut w = World {
            poweroff_works: true,
            quit_works: true,
            ..Default::default()
        };
        f(&mut w);
        Fake(Arc::new(StdMutex::new(w)), None)
    }
    fn w(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }
    fn proc(&self, name: &str) -> Arc<StdMutex<ProcState>> {
        self.w()
            .procs
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .unwrap()
            .1
            .clone()
    }
    fn calls(&self) -> Vec<String> {
        self.w().calls.clone()
    }
    fn add_proc(&self, name: &str) -> Proc {
        let mut w = self.w();
        let st = Arc::new(StdMutex::new(ProcState {
            exits_on_quit: w.quit_works,
            save_error: w.save_error.clone(),
            ..Default::default()
        }));
        if w.crash_on_boot.as_deref() == Some(name) {
            st.lock().unwrap().exited = Some(3);
        }
        let pid = 100 + w.procs.len() as u32;
        w.procs.push((name.into(), st.clone()));
        let boot = match &w.gw_kernel {
            Some(r) if name == "gw" => Boot::Direct { release: r.clone() },
            _ => Boot::Uefi,
        };
        Box::new(FakeProc { pid, boot, st })
    }
}

impl Host for Fake {
    fn vmm_commit(&self) -> String {
        "c0ffee".into()
    }
    fn verify(&self) -> Result<Verified, String> {
        self.w().calls.push("verify".into());
        if let Some(e) = self.w().verify_error.clone() {
            return Err(e);
        }
        let f = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        Ok(Verified::unchecked_for_tests(PathBuf::from("openvmm"), f))
    }
    fn spec(&self, vm: &str) -> VmSpec {
        VmSpec {
            name: vm.into(),
            firmware: "fw".into(),
            boot: format!("{vm}-boot").into(),
            disks: vec![format!("{vm}.raw").into()],
            mem: "2G".into(),
            cpus: 2,
            vsock: format!("{vm}.sock").into(),
            ctl_port: 1025,
            vsock_listen: vec![],
            nic_mac: None,
            nat_dir: "net".into(),
            api: format!("{vm}-vmm.sock").into(),
            console: format!("{vm}.log").into(),
            console_sock: format!("{vm}-com1.sock").into(),
            machine_id: (vm == "zone").then(|| "zone-machine-id".into()),
            restore: None,
        }
    }
    fn start_vm(&self, _: &Verified, spec: &VmSpec, _: Option<Direct>) -> Result<Proc, String> {
        if let Some(r) = &spec.restore {
            // taken away before the restore: no saved state is left to be used twice
            let content = std::fs::read_to_string(r).unwrap();
            assert!(content.starts_with("saved:"), "{content}");
            let paths = self.1.as_ref().unwrap();
            assert_eq!(saves::read(paths, "zone").unwrap(), None);
            assert!(spec.machine_id.is_some());
            self.w().calls.push(format!("restore {}", spec.name));
            if self.w().restore_start_fails {
                return Err("vfkit: no such file".into());
            }
            if self.w().restore_fails {
                let p = self.add_proc(&spec.name);
                self.proc(&spec.name).lock().unwrap().exited = Some(1);
                return Ok(p);
            }
            return Ok(self.add_proc(&spec.name));
        }
        self.w().calls.push(format!("start {}", spec.name));
        if spec.mem != "2G" {
            let l = format!("with {} {}", spec.mem, spec.cpus);
            self.w().calls.push(l);
        }
        if !spec.vsock_listen.is_empty() {
            let l = format!("ports {} {}", spec.name, spec.vsock_listen.len());
            self.w().calls.push(l);
        }
        if self.w().kills_other_on_start.as_deref() == Some(spec.name.as_str()) {
            let other = if spec.name == "gw" { "zone" } else { "gw" };
            self.proc(other).lock().unwrap().exited = Some(1);
        }
        Ok(self.add_proc(&spec.name))
    }
    fn prepare_boot(&self, spec: &VmSpec) -> Result<Option<Direct>, String> {
        self.w().calls.push(format!("prepare {}", spec.name));
        self.w().boot_error.clone().map_or(Ok(None), Err)
    }
    fn start_relay(&self, w: &WireDef) -> Result<Box<dyn Relay>, String> {
        self.w().calls.push(format!("relay {}", w.name));
        if self.w().relay_fails {
            return Err(format!("relay for wire {}: address in use", w.name));
        }
        let p = self.add_proc(&format!("relay-{}", w.name));
        let st = self.proc(&format!("relay-{}", w.name));
        drop(p);
        // one lock at a time: the fake's own is not taken twice
        let (late, zone_off) = {
            let w = self.w();
            (w.late.clone(), w.zone_off.clone())
        };
        Ok(Box::new(FakeRelay(late, st, zone_off)))
    }
    fn exec_long(
        &self,
        vm: &str,
        cmd: &str,
        t: Duration,
        max: usize,
    ) -> Result<(String, i32), String> {
        let long = cmd.contains("/bundle") || cmd.contains("X GET") && cmd.contains("/v1/records/");
        assert_eq!(long, max > crate::host::EXEC_OUTPUT_MAX, "{cmd}");
        self.exec(vm, cmd, t)
    }
    /// The agent in the zone VM, for one request.
    fn open(&self, vm: &str) -> Result<crate::sock::Stream, String> {
        assert_eq!(vm, "zone");
        let (host, mut guest) = crate::sock::Stream::pair().unwrap();
        let world = self.0.clone();
        std::thread::spawn(move || {
            std::io::Read::read_exact(&mut guest, &mut [0; 4]).unwrap();
            let Ok(Ask::Files(set)) = Ask::read_after_magic(&mut guest) else {
                panic!("not a set")
            };
            let mut w = world.lock().unwrap();
            w.handed.push(set);
            let said = w
                .refuses
                .map_or(ToHost::Exit(0), |e| ToHost::Failed(e.into()));
            said.write(&mut guest).unwrap();
        });
        Ok(host)
    }
    fn named_zones(&self) -> bool {
        self.w().named.on
    }
    fn memory(&self) -> Result<u64, String> {
        Ok(named_tests::MEMORY)
    }
    fn zone_slots(&self) -> Result<u32, String> {
        Ok(named_tests::slots(&self.w()))
    }
    fn slot_listen(&self, slots: u32) -> Vec<(u32, std::path::PathBuf)> {
        (0..2 * slots).map(|i| (1028 + 2 * i, "p".into())).collect()
    }
    fn start_slot_relay(
        &self,
        sw: &crate::config::SlotWire,
        zone: &str,
    ) -> Result<Box<dyn Relay>, String> {
        let name = format!("relay-{zone}-{}", sw.name);
        self.w()
            .calls
            .push(format!("slot relay {zone} {} {}", sw.name, sw.gw_port));
        drop(self.add_proc(&name));
        let st = self.proc(&name);
        let (late, zone_off) = {
            let w = self.w();
            (w.late.clone(), w.zone_off.clone())
        };
        Ok(Box::new(FakeRelay(late, st, zone_off)))
    }
    fn exec(&self, vm: &str, cmd: &str, _: Duration) -> Result<(String, i32), String> {
        let mut w = self.0.lock().unwrap();
        if let Some(r) = named_tests::gateway(&mut w, vm, cmd) {
            return r;
        }
        if cmd.contains("SEKIVM_READY") {
            w.calls.push(format!("ready {vm}"));
            return w.ready.clone().unwrap_or(Ok((String::new(), 0)));
        }
        if cmd.contains("SEKIVM_SIZES") {
            let head = cmd.lines().nth(1).unwrap().to_string();
            w.calls.push(format!("sizes {vm} {head}"));
            return Ok(w.sizes_out.clone());
        }
        if cmd.contains("mktemp -d /run/sekivm-api.") {
            return Ok(("/run/sekivm-api.x1\n".into(), 0));
        }
        if let Some(at) = cmd.find("/v1/tenants/") {
            assert_eq!(vm, "gw");
            let zone = cmd[at..].split('/').nth(3).unwrap();
            let asked = if cmd.contains("/credentials'") {
                &w.model_creds
            } else {
                &w.bundles
            };
            let (code, body) = asked[zone].clone();
            return Ok((format!("{code}\n{body}"), 0));
        }
        if let Some(at) = cmd.find("'http://localhost/v1/records/") {
            assert_eq!(vm, "gw");
            let url = cmd[at + 1..].split('\'').next().unwrap().to_string();
            w.calls.push(format!("records {url}"));
            let after: u64 = url
                .split_once("after=")
                .map_or(0, |(_, a)| a.split('&').next().unwrap().parse().unwrap());
            // a full page: as much of its 1 MiB of lines as the gateway may fill, and more
            let pad = if url.contains("limit=1000") {
                "x".repeat(1 << 20)
            } else {
                String::new()
            };
            let page =
                serde_json::json!({"records": [{"seq": after + 1, "pad": pad}], "next": after + 1});
            return Ok((format!("200\n{page}"), 0));
        }
        if cmd.contains("'http://localhost/v1/upstream-proxy'") {
            let code = if w.knows_proxy { 200 } else { 404 };
            return Ok((format!("{code}\n{{}}"), 0));
        }
        w.calls.push(format!("exec {vm} {cmd}"));
        let alive = w
            .procs
            .iter()
            .rev()
            .find(|(n, _)| n == vm)
            .map(|(_, s)| s.clone())
            .filter(|s| s.lock().unwrap().exited.is_none());
        let Some(st) = alive else {
            return Err("no listener".into());
        };
        if cmd == "systemctl poweroff" {
            if w.poweroff_works {
                st.lock().unwrap().exited = Some(0);
            }
            return Err("connection reset".into());
        }
        if w.never_ctl {
            return Err("no answer".into());
        }
        let after = w.ctl_after;
        let n = w.probes.entry(vm.into()).or_default();
        *n += 1;
        if *n > after {
            let hint = cmd == READ_KERNEL_HINT;
            Ok((
                if hint {
                    w.kernel_hint.clone()
                } else {
                    String::new()
                },
                0,
            ))
        } else {
            Err("no answer yet".into())
        }
    }
    fn clean(&self) -> io::Result<()> {
        self.w().calls.push("clean".into());
        Ok(())
    }
    fn clean_vm(&self, vm: &str) -> io::Result<()> {
        self.w().calls.push(format!("clean {vm}"));
        Ok(())
    }
    fn wait_free(&self, spec: &VmSpec) -> Result<(), String> {
        self.w().calls.push(format!("wait {}", spec.name));
        Ok(())
    }
    fn vm_logs(&self, vm: &str) -> String {
        format!("{vm}.err")
    }
    fn sizes(&self) -> Result<Option<ZoneSizes>, String> {
        self.w().sizes.clone().transpose()
    }
    fn fit_disk(&self, s: &ZoneSizes) -> Result<(), String> {
        self.w().calls.push(format!("disk {}", s.disk_mib));
        Ok(())
    }
    fn disk_note(&self) -> Option<String> {
        self.w().disk_note.clone()
    }
    fn remember(&self, _: &ZoneSizes, s: &ZoneSizes) -> Result<(), String> {
        self.w().remembered = Some(s.clone());
        Ok(())
    }
    fn space_note(&self, _: u64) -> Option<String> {
        self.w().space.clone()
    }
    fn paths(&self) -> Option<&crate::config::Paths> {
        self.1.as_ref()
    }
}

fn fast() -> Timing {
    Timing {
        ctl: Duration::from_millis(200),
        poweroff: Duration::from_millis(50),
        quit: Duration::from_millis(50),
        ending: Duration::from_secs(2),
        poll: Duration::from_millis(1),
        probe: Duration::from_millis(1),
        wires: Duration::from_millis(100),
    }
}

fn states(st: &Status) -> Vec<(String, VmState)> {
    st.vms.iter().map(|v| (v.name.clone(), v.state)).collect()
}

fn all(st: &Status, s: VmState) -> bool {
    st.vms.iter().all(|v| v.state == s)
}

#[path = "named_tests.rs"]
mod named_tests;

#[test]
fn up_checks_the_pin_clears_starts_relays_then_vms_and_waits_for_ctl() {
    let f = Fake::new(|w| w.ctl_after = 2);
    let svc = Service::new(f.clone(), fast());
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(st.vms.iter().all(|v| v.ctl && v.pid.is_some()));
    assert!(st.wires.iter().all(|w| w.linked()));
    assert_eq!(st.daemon.as_ref().unwrap().openvmm_commit, "c0ffee");
    assert_eq!(st.daemon.as_ref().unwrap().vmm, "openvmm c0ffee");
    let c = f.calls();
    let pos = |s: &str| c.iter().position(|x| x == s).unwrap();
    assert!(pos("verify") < pos("wait gw") && pos("wait zone") < pos("clean"));
    assert!(pos("clean") < pos("relay a") && pos("relay b") < pos("start gw"));
    assert!(pos("start gw") < pos("start zone") && pos("clean") < pos("prepare gw"));
    assert!(!svc.exit_requested());
}

#[test]
fn a_second_up_is_a_no_op() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let n = f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running));
    assert!(!f.calls()[n..].iter().any(|c| c.starts_with("start")));
}

#[test]
fn a_pin_mismatch_starts_nothing() {
    let f = Fake::new(|w| w.verify_error = Some("not the pinned openvmm build".into()));
    let svc = Service::new(f.clone(), fast());
    let e = svc.up().unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("pinned")),
        "{e:?}"
    );
    assert!(!f
        .calls()
        .iter()
        .any(|c| c.starts_with("start") || c.starts_with("relay")));
    let st = svc.status();
    assert!(all(&st, VmState::Failed));
    assert!(st.vms[0].error.as_deref().unwrap().contains("pinned"));
}

#[test]
fn a_vmm_that_exits_during_boot_fails_up_and_takes_the_rest_down() {
    let f = Fake::new(|w| w.crash_on_boot = Some("zone".into()));
    let svc = Service::new(f.clone(), fast());
    let e = svc.up().unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("zone") && m.contains("exited with 3") && m.contains("zone.err")),
        "{e:?}"
    );
    for p in ["gw", "relay-a", "relay-b"] {
        assert!(
            f.proc(p).lock().unwrap().exited.is_some(),
            "{p} left running"
        );
    }
    let st = svc.status();
    assert!(st.vms.iter().all(|v| v.pid.is_none()));
    assert!(st.wires.iter().all(|w| !w.relay));
    assert_eq!(f.calls().last().unwrap(), "clean");
}

#[test]
fn a_relay_that_cannot_listen_fails_up_before_any_vm() {
    let f = Fake::new(|w| w.relay_fails = true);
    let svc = Service::new(f.clone(), fast());
    let e = svc.up().unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("relay for wire a")),
        "{e:?}"
    );
    assert!(!f.calls().iter().any(|c| c.starts_with("start")));
}

#[test]
fn no_control_channel_in_time_fails_up_and_stops_the_vms() {
    let f = Fake::new(|w| {
        w.never_ctl = true;
        w.poweroff_works = false;
        w.quit_works = false;
    });
    let svc = Service::new(f.clone(), fast());
    let e = svc.up().unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("no control channel")),
        "{e:?}"
    );
    for vm in ["gw", "zone"] {
        let p = f.proc(vm);
        let p = p.lock().unwrap();
        assert!(p.quit && p.killed, "{vm}: quit, then killed");
    }
    assert!(all(&svc.status(), VmState::Failed));
}

#[test]
fn down_powers_off_the_guests_stops_relays_and_cleans() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let st = svc.down().unwrap();
    assert!(all(&st, VmState::Stopped), "{:?}", states(&st));
    assert!(st.daemon.is_none());
    assert!(st.vms.iter().all(|v| v.error.is_none()));
    for vm in ["gw", "zone"] {
        let p = f.proc(vm);
        let p = p.lock().unwrap();
        assert_eq!(p.exited, Some(0));
        assert!(!p.quit && !p.killed, "{vm} powered off by itself");
        assert!(f.calls().contains(&format!("exec {vm} systemctl poweroff")));
    }
    for r in ["relay-a", "relay-b"] {
        assert!(f.proc(r).lock().unwrap().killed);
    }
    assert_eq!(f.calls().last().unwrap(), "clean");
    assert!(svc.exit_requested());
}

#[test]
fn down_quits_the_repl_then_kills_when_the_guest_does_not_power_off() {
    let f = Fake::new(|w| w.poweroff_works = false);
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let st = svc.down().unwrap();
    assert!(all(&st, VmState::Stopped));
    for v in &st.vms {
        let e = v.error.as_deref().unwrap_or_default();
        assert!(e.starts_with("did not power off within"), "{e}");
    }
    let p = f.proc("gw");
    let p = p.lock().unwrap();
    assert!(p.quit && !p.killed);

    let f = Fake::new(|w| {
        w.poweroff_works = false;
        w.quit_works = false;
    });
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let st = svc.down().unwrap();
    assert!(all(&st, VmState::Stopped));
    let p = f.proc("zone");
    let p = p.lock().unwrap();
    assert!(p.quit && p.killed);
}

#[test]
fn a_vm_that_dies_while_running_shows_failed_and_up_restarts_it() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.proc("zone").lock().unwrap().exited = Some(1);
    let st = svc.status();
    let zone = st.vms.iter().find(|v| v.name == "zone").unwrap();
    assert_eq!(zone.state, VmState::Failed);
    assert!(zone.error.as_deref().unwrap().contains("exited with 1"));
    assert!(!zone.ctl && zone.pid.is_none());
    // up again: the leftovers go first, then a fresh start of both
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running));
    assert!(f.proc("relay-a").lock().unwrap().exited.is_none());
}

#[test]
fn up_and_down_refuse_while_another_runs() {
    let svc = Service::new(Fake::new(|_| {}), fast());
    svc.lock().phase = Phase::Busy;
    assert!(matches!(svc.up(), Err(ApiError::Busy(_))));
    assert!(matches!(svc.down(), Err(ApiError::Busy(_))));
    svc.lock().phase = Phase::Idle;
    assert!(svc.up().is_ok());
}

#[test]
fn status_of_a_fresh_daemon_is_stopped_with_wires_down() {
    let svc = Service::new(Fake::new(|_| {}), fast());
    let st = svc.status();
    assert!(all(&st, VmState::Stopped));
    assert!(st.vms.iter().all(|v| !v.ctl && v.pid.is_none()));
    assert_eq!(
        st.wires
            .iter()
            .map(|w| (w.name.as_str(), w.port, w.relay))
            .collect::<Vec<_>>(),
        [("a", 1024, false), ("b", 1026, false)]
    );
}

#[test]
fn up_restarts_a_vm_that_died_since_the_last_status() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.proc("gw").lock().unwrap().exited = Some(1);
    // no status in between: up itself notices the dead VMM
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(f.proc("gw").lock().unwrap().exited.is_none());
}

#[test]
fn after_down_nothing_starts_again() {
    let svc = Service::new(Fake::new(|_| {}), fast());
    svc.up().unwrap();
    svc.down().unwrap();
    assert!(matches!(svc.up(), Err(ApiError::Busy(m)) if m.contains("exiting")));
    assert!(matches!(svc.down(), Err(ApiError::Busy(_))));
    assert!(all(&svc.status(), VmState::Stopped));
}

#[test]
fn up_rebuilds_when_a_relay_died() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.proc("relay-b").lock().unwrap().exited = Some(2);
    let st = svc.up().unwrap();
    assert!(st.wires.iter().all(|w| w.relay), "{:?}", st.wires);
    assert!(f.proc("relay-b").lock().unwrap().exited.is_none());
}

#[test]
fn restart_boots_the_gw_vm_again_and_leaves_the_zone_and_the_relays() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let zone = f.proc("zone");
    let gw_before = f.proc("gw");
    let n = f.calls().len();
    let st = svc.restart("gw").unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    // the old gw was powered off, a new one started; nothing else was touched
    assert_eq!(gw_before.lock().unwrap().exited, Some(0));
    assert!(f.proc("gw").lock().unwrap().exited.is_none());
    assert!(zone.lock().unwrap().exited.is_none());
    assert!(f.proc("relay-a").lock().unwrap().exited.is_none());
    let c = &f.calls()[n..];
    let pos = |s: &str| c.iter().position(|x| x == s).unwrap();
    assert!(pos("prepare gw") < pos("exec gw systemctl poweroff"));
    assert!(pos("exec gw systemctl poweroff") < pos("clean gw"));
    assert!(pos("clean gw") < pos("start gw"));
    assert!(
        !c.iter()
            .any(|x| x == "clean" || x == "start zone" || x.starts_with("relay") || x == "verify"),
        "{c:?}"
    );
}

/// The zone VM does not power off, not quit, and is still there after the kill.
fn a_zone_that_stays(f: &Fake) {
    let mut w = f.w();
    w.poweroff_works = false;
    drop(w);
    let p = f.proc("zone");
    let mut p = p.lock().unwrap();
    p.exits_on_quit = false;
    p.stays = true;
}

fn vm(st: &Status, name: &str) -> (VmState, String) {
    let v = st.vms.iter().find(|v| v.name == name).unwrap();
    (v.state, v.error.clone().unwrap_or_default())
}

#[test]
fn a_vmm_that_does_not_end_fails_down_and_up_and_the_daemon_stays() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    a_zone_that_stays(&f);
    let said = |r: Result<Status, ApiError>, what: &str| {
        let e = r.unwrap_err();
        assert!(
            matches!(&e, ApiError::Failed(m) if m.contains(what) && m.contains("zone: not gone after 15 s: process 7")),
            "{e:?}"
        );
    };
    said(svc.down(), "not all is down");
    assert!(!svc.exit_requested());
    let (state, e) = vm(&svc.status(), "zone");
    assert_eq!(state, VmState::Failed);
    assert!(e.contains("process 7"), "{e}");
    assert_eq!(vm(&svc.status(), "gw").0, VmState::Stopped);

    // nothing starts beside it
    let before = f.calls().len();
    said(svc.up(), "nothing was started");
    assert!(!f.calls()[before..].iter().any(|c| c.starts_with("start")));

    // once it is gone, down is down
    f.proc("zone").lock().unwrap().stays = false;
    svc.down().unwrap();
    assert!(svc.exit_requested());
}

#[test]
fn a_restart_does_not_start_beside_a_vmm_that_does_not_end() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    a_zone_that_stays(&f);
    let before = f.calls().len();
    let e = svc.restart("zone").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("process 7")),
        "{e:?}"
    );
    assert!(!f.calls()[before..].iter().any(|c| c.starts_with("start")));
    assert_eq!(vm(&svc.status(), "zone").0, VmState::Failed);
    assert_eq!(vm(&svc.status(), "gw").0, VmState::Running);
}

#[test]
fn a_worker_that_had_to_be_ended_is_told_by_down() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.proc("zone").lock().unwrap().note = Some("its own process was stopped".into());
    let st = svc.down().unwrap();
    assert_eq!(
        vm(&st, "zone"),
        (VmState::Stopped, "its own process was stopped".into())
    );
    assert_eq!(vm(&st, "gw").1, "");
}

#[test]
fn a_worker_that_had_to_be_ended_is_told_by_restart() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.proc("gw").lock().unwrap().note = Some("its own process was stopped".into());
    let (state, e) = vm(&svc.restart("gw").unwrap(), "gw");
    assert_eq!(state, VmState::Running);
    assert_eq!(e, "before the restart: its own process was stopped");
}

#[test]
fn up_waits_for_a_vm_that_is_ending_and_starts_it() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    // the guest powered off: openvmm.exe has ended, its worker takes a moment
    let old = f.proc("zone");
    old.lock().unwrap().ending = true;
    let ends = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let mut p = old.lock().unwrap();
        p.exited = Some(0);
        p.ending = false;
        p.note = Some("its own process was stopped".into());
    });
    let before = f.calls().len();
    let st = svc.up().unwrap();
    ends.join().unwrap();
    assert_eq!(
        vm(&st, "zone"),
        (
            VmState::Running,
            "before this start: its own process was stopped".into()
        )
    );
    assert_eq!(vm(&svc.status(), "zone").1, "", "not in the next status");
    assert!(f.calls()[before..].iter().any(|c| c.starts_with("start")));
    assert!(f.proc("zone").lock().unwrap().exited.is_none());
}

#[test]
fn a_vm_that_goes_on_ending_is_not_said_to_run() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    a_zone_that_stays(&f);
    f.proc("zone").lock().unwrap().ending = true;
    let e = svc.up().unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("nothing was started") && m.contains("process 7")),
        "{e:?}"
    );
}

#[test]
fn a_restart_tells_once_that_the_vm_was_stopped_by_force() {
    let f = Fake::new(|w| w.poweroff_works = false);
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let error = |st: &Status, vm: &str| {
        let v = st.vms.iter().find(|v| v.name == vm).unwrap();
        (v.state, v.error.clone().unwrap_or_default())
    };
    let st = svc.restart("gw").unwrap();
    let (state, e) = error(&st, "gw");
    assert_eq!(state, VmState::Running);
    assert!(e.contains("stopped by force"), "{e}");
    assert_eq!(error(&st, "zone").1, "");
    assert_eq!(error(&svc.status(), "gw").1, "", "not in the next status");
}

#[test]
fn restart_brings_back_a_gw_vm_that_powered_off() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.proc("gw").lock().unwrap().exited = Some(0);
    assert_eq!(
        svc.status()
            .vms
            .iter()
            .find(|v| v.name == "gw")
            .unwrap()
            .state,
        VmState::Failed
    );
    let n = f.calls().len();
    let st = svc.restart("gw").unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    let c = &f.calls()[n..];
    assert!(!c.iter().any(|x| x.contains("poweroff")), "{c:?}");
    assert_eq!(
        c.iter().filter(|x| x.starts_with("start")).count(),
        1,
        "{c:?}"
    );
    assert!(st.vms.iter().all(|v| v.error.is_none()));
}

#[test]
fn restart_is_refused_unless_the_rest_is_up_and_touches_nothing() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    // nothing up yet
    assert!(matches!(svc.restart("gw"), Err(ApiError::Failed(m)) if m.contains("run up")));
    svc.up().unwrap();
    f.proc("zone").lock().unwrap().exited = Some(1);
    let gw = f.proc("gw");
    assert!(matches!(svc.restart("gw"), Err(ApiError::Failed(m)) if m.contains("run up")));
    assert!(
        gw.lock().unwrap().exited.is_none(),
        "the running gw was left alone"
    );
    assert!(matches!(svc.restart("nope"), Err(ApiError::Failed(m)) if m.contains("no VM")));
}

#[test]
fn a_restart_that_does_not_come_back_shows_the_vm_failed() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.w().crash_on_boot = Some("gw".into());
    let e = svc.restart("gw").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("gw")),
        "{e:?}"
    );
    let st = svc.status();
    let gw = st.vms.iter().find(|v| v.name == "gw").unwrap();
    assert_eq!(gw.state, VmState::Failed);
    assert!(gw.error.is_some());
    assert!(f.proc("zone").lock().unwrap().exited.is_none());
    // up rebuilds it
    f.w().crash_on_boot = None;
    assert!(all(&svc.up().unwrap(), VmState::Running));
}

#[test]
fn a_zone_that_dies_while_the_gw_restarts_does_not_take_the_new_gw_down() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.w().kills_other_on_start = Some("gw".into());
    let st = svc.restart("gw").unwrap_or_else(|e| panic!("{e:?}"));
    let gw = st.vms.iter().find(|v| v.name == "gw").unwrap();
    assert_eq!(gw.state, VmState::Running);
    assert!(f.proc("gw").lock().unwrap().exited.is_none());
    let z = st.vms.iter().find(|v| v.name == "zone").unwrap();
    assert_eq!(z.state, VmState::Failed);
}

#[test]
fn the_status_says_how_each_vm_was_booted() {
    let f = Fake::new(|w| w.gw_kernel = Some("6.12.1".into()));
    let svc = Service::new(f.clone(), fast());
    assert!(svc.status().vms.iter().all(|v| v.boot.is_none()));
    let st = svc.up().unwrap();
    let how = |n: &str| {
        let v = st.vms.iter().find(|v| v.name == n).unwrap();
        (v.boot.clone(), v.kernel.clone())
    };
    assert_eq!(how("gw"), (Some("direct".into()), Some("6.12.1".into())));
    assert_eq!(how("zone"), (Some("uefi".into()), None));
}

#[test]
fn a_direct_boot_that_ends_or_never_answers_names_the_kernel() {
    let f = Fake::new(|w| w.gw_kernel = Some("6.12.1".into()));
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.w().crash_on_boot = Some("gw".into());
    let e = svc.restart("gw").unwrap_err().to_string();
    assert!(
        e.contains("exited with 3") && e.contains("/lib/modules/6.12.1") && e.contains("gw.err"),
        "{e}"
    );
    f.w().crash_on_boot = None;
    svc.up().unwrap();
    f.w().never_ctl = true;
    let e = svc.restart("gw").unwrap_err().to_string();
    assert!(
        e.contains("no control channel") && e.contains("/lib/modules/6.12.1"),
        "{e}"
    );
    // a VM that ran and died later says nothing about its boot
    f.w().never_ctl = false;
    svc.up().unwrap();
    f.proc("gw").lock().unwrap().exited = Some(1);
    let st = svc.status();
    let e = st.vms[0].error.as_deref().unwrap();
    assert!(!e.contains("modules"), "{e}");
}

#[test]
fn a_restart_whose_boot_cannot_be_prepared_is_refused_and_leaves_the_vm_running() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let gw = f.proc("gw");
    f.w().boot_error = Some("vmlinuz: sha256 a, want b".into());
    let e = svc.restart("gw").unwrap_err().to_string();
    assert!(e.contains("want b"), "{e}");
    assert!(gw.lock().unwrap().exited.is_none());
    assert!(all(&svc.status(), VmState::Running));
    assert!(!f.calls().iter().any(|c| c.contains("poweroff")));
}

/// The folders are synced while the zone VM runs: from the end of `up` to before its poweroff.
#[test]
fn folders_are_synced_between_up_and_the_poweroff() {
    let d = sekimore_vm_sync::testdir::TestDir::new();
    let paths = crate::config::Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(d.join("state")),
        _ => None,
    })
    .unwrap();
    std::fs::create_dir(d.join("state")).unwrap();
    let host = d.join("shop");
    crate::hostconfig::import_text(
        &paths,
        &format!(
            "[projects.shop.folders.work]\nhost = '{}'\n",
            host.display()
        ),
    )
    .unwrap();
    let f = Fake::new(|_| {});
    let calls = f.clone();
    let open = move || {
        calls.w().calls.push("sync".into());
        Err("zone: no connection".into())
    };
    let folders = Folders::new(paths, Arc::new(open));
    let svc = Service::new(f.clone(), fast()).with_folders(folders);
    assert!(
        svc.folders().unwrap().folders.is_empty(),
        "the VMs do not run"
    );
    svc.up().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let state = || svc.status().folders[0].clone();
    while state().error.is_none() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    let s = state();
    assert_eq!(s.state, sekimore_vm_api::FolderState::Waiting);
    assert_eq!(s.error.unwrap(), "zone: no connection");
    svc.restart("gw").unwrap();
    assert_eq!(svc.status().folders.len(), 1, "it is not the gw VM's");
    svc.down().unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let c = f.calls();
    let first = |s: &str| c.iter().position(|x| x == s).unwrap();
    let last = c.iter().rposition(|x| x == "sync").unwrap();
    assert!(first("start zone") < first("sync"));
    assert!(last < first("exec zone systemctl poweroff"), "{c:?}");
}

/// The sync of folders and the person's tokens have nothing to do with each other: a sync that
/// does not come, and one that does not even end, leave the tokens and `down` as they are.
#[test]
fn a_sync_that_hangs_leaves_the_secrets_and_down_alone() {
    let d = sekimore_vm_sync::testdir::TestDir::new();
    let paths = crate::config::Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(d.join("state")),
        _ => None,
    })
    .unwrap();
    std::fs::create_dir(d.join("state")).unwrap();
    let work = format!(
        "[projects.shop.folders.work]\nhost = '{}'\n",
        d.join("shop").display()
    );
    crate::hostconfig::import_text(&paths, &work).unwrap();
    // a row that a newer version wrote and this one does not know
    let db = rusqlite::Connection::open(crate::vms::file(&paths)).unwrap();
    db.execute(
        "INSERT INTO config (key, value, changed) VALUES ('projects.shop.folders.work.hots', '1', 0)",
        [],
    )
    .unwrap();
    let f = Fake::new(|_| {});
    let calls = f.clone();
    let (go, held) = std::sync::mpsc::channel::<()>();
    let held = StdMutex::new(held);
    let open = move || {
        calls.w().calls.push("sync".into());
        let _ = held.lock().unwrap().recv();
        Err("zone: no connection".into())
    };
    let memory = Box::new(crate::secrets::store::Memory::default());
    let secrets = Arc::new(Secrets::new(
        memory,
        d.join("state/secrets.json"),
        crate::hostconfig::test_home(&d.join("config"), ""),
    ));
    let one = sekimore_vm_api::ApprovedSecret {
        zone: "sandbox".into(),
        name: "github".into(),
        host: Some("github.com".into()),
    };
    secrets
        .approve(sekimore_vm_api::ApprovedSecrets {
            project: "shop".into(),
            secrets: vec![one],
        })
        .unwrap();
    let svc = Service::new(f.clone(), fast())
        .with_folders(Folders::new(paths, Arc::new(open)))
        .with_secrets(secrets.clone());
    let named = || svc.status().daemon.unwrap().secrets[0].name.clone();
    // the settings of the folder have a mistake
    svc.up().unwrap();
    let s = svc.status().folders[0].clone();
    assert!(s.error.unwrap().contains("hots"));
    assert_eq!(named(), "github");
    // and now it waits for the zone VM for ever
    db.execute(
        "DELETE FROM config WHERE key = 'projects.shop.folders.work.hots'",
        [],
    )
    .unwrap();
    svc.up().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !f.calls().iter().any(|c| c == "sync") {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(named(), "github");
    assert!(svc.down().unwrap().daemon.is_none());
    assert!(svc.exit_requested());
    let c = f.calls();
    for vm in ["gw", "zone"] {
        let off = format!("exec {vm} systemctl poweroff");
        assert!(c.contains(&off), "{c:?}");
    }
    drop(go);
}

#[test]
fn the_zone_vm_starts_with_its_sizes_and_its_containers_get_their_parts() {
    let f = Fake::new(|w| {
        w.sizes = Some(Ok(sizes_of(8192)));
        w.sizes_out = (
            "size sandbox 30720\nsize work 4096\nnote no room\n".into(),
            0,
        );
    });
    let svc = Service::new(f.clone(), fast());
    let st = svc.up().unwrap();
    let calls = f.calls();
    let at = |s: &str| {
        calls
            .iter()
            .position(|c| c == s)
            .unwrap_or_else(|| panic!("{s}: {calls:?}"))
    };
    // the disk only while no VMM has it
    assert!(at("wait zone") < at("disk 102400") && at("disk 102400") < at("start zone"));
    assert_eq!(at("with 8192M 4"), at("start zone") + 1);
    assert!(
        at("sizes zone SANDBOX='6144 4 2000 30720' TRUSTED='1024 4 2000 30720' WORK=20480")
            > at("start zone")
    );
    assert_eq!(calls.iter().filter(|c| c.starts_with("with ")).count(), 1);
    // what the disk really has is shown and kept
    let s = st.sizes.unwrap();
    assert_eq!((s.memory_mib, s.work_mib), (8192, 4096));
    assert_eq!(st.notes, ["no room"]);
    assert_eq!(f.w().remembered.clone().unwrap().work_mib, 4096);

    // other settings: said now, used at the next start
    f.w().sizes = Some(Ok(sizes_of(16384)));
    f.w().space = Some("low".into());
    let st = svc.up().unwrap();
    assert_eq!(st.sizes.unwrap().memory_mib, 8192);
    assert!(
        st.notes[1].contains("ask for 16 GiB, 4 CPUs, disk 100 GiB at the zone VM's next start"),
        "{:?}",
        st.notes
    );
    assert_eq!(st.notes[2], "low");
    f.w().sizes = Some(Err("vm.memory: no".into()));
    let st = svc.status();
    assert!(st.notes[1].contains("next up will refuse the settings: vm.memory: no"));
}

/// A restart that fails stops nothing but gw; the next up starts both, so the zone VM too takes the
/// settings of that moment.
#[test]
fn an_up_after_a_failed_restart_takes_the_settings_of_then() {
    let f = Fake::new(|w| w.sizes = Some(Ok(sizes_of(4096))));
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    f.w().crash_on_boot = Some("gw".into());
    svc.restart("gw").unwrap_err();
    f.w().crash_on_boot = None;
    let mut other = sizes_of(8192);
    other.disk_mib = 160 << 10;
    f.w().sizes = Some(Ok(other));
    svc.up().unwrap();
    let calls = f.calls();
    assert_eq!(calls.iter().filter(|c| *c == "start zone").count(), 2);
    assert!(calls.iter().any(|c| c == "disk 163840"), "{calls:?}");
}

#[test]
fn settings_that_do_not_fit_start_nothing() {
    let f = Fake::new(|w| w.sizes = Some(Err("vm.disk is 160 GiB already".into())));
    let svc = Service::new(f.clone(), fast());
    let e = svc.up().unwrap_err().to_string();
    assert!(e.contains("160 GiB already"), "{e}");
    assert!(!f.calls().iter().any(|c| c.starts_with("start ")));
    // corrected, it starts
    f.w().sizes = Some(Ok(sizes_of(4096)));
    svc.up().unwrap();
}

#[test]
fn containers_without_their_limits_do_not_run() {
    let f = Fake::new(|w| {
        w.sizes = Some(Ok(sizes_of(8192)));
        w.sizes_out = ("sandbox's limits: Error: busy\n".into(), 1);
    });
    let svc = Service::new(f.clone(), fast());
    let e = svc.up().unwrap_err().to_string();
    assert!(
        e.contains("limits are not in force: sandbox's limits: Error: busy"),
        "{e}"
    );
    assert!(all(&svc.status(), VmState::Failed));
}

#[test]
fn ready_waits_for_the_containers_and_keeps_the_vms_when_one_is_late() {
    let f = Fake::new(|w| {
        w.sizes = Some(Ok(sizes_of(8192)));
        w.ready = Some(Ok((
            "waits trusted is not up: starting (RUNNING)\n".into(),
            0,
        )));
    });
    let svc = Service::new(f.clone(), fast());
    // up itself does not wait: the rules come first
    assert!(svc.up().unwrap().not_ready.is_empty());
    assert!(!f.calls().iter().any(|c| c == "ready zone"));
    let st = svc.ready(Wait::default());
    assert!(all(&st, VmState::Running));
    assert_eq!(st.not_ready, ["trusted is not up: starting (RUNNING)"]);
    let calls = f.calls();
    let sizes = calls.iter().position(|c| c.starts_with("sizes ")).unwrap();
    let ready = calls.iter().position(|c| c == "ready zone").unwrap();
    assert!(sizes < ready, "{calls:?}");
    // asked again, it looks again
    f.w().ready = None;
    assert!(svc.ready(Wait::default()).not_ready.is_empty());
    let calls = f.calls();
    assert_eq!(calls.iter().filter(|c| *c == "ready zone").count(), 2);
    assert_eq!(calls.iter().filter(|c| *c == "start zone").count(), 1);
    // no answer is not "ready"
    f.w().ready = Some(Err("timed out".into()));
    let st = svc.ready(Wait::default());
    assert_eq!(st.not_ready, ["the containers were not asked: timed out"]);
    assert!(all(&svc.status(), VmState::Running));
}

#[test]
fn wires_and_ready_wait_for_both_ends_of_both_wires() {
    let f = Fake::new(|_| {});
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let late = f.w().late.clone();
    let zone_off = f.w().zone_off.clone();
    // the restart itself does not wait: the rules come first
    *late.lock().unwrap() = usize::MAX;
    assert!(svc.restart("gw").unwrap().not_ready.is_empty());
    *late.lock().unwrap() = 5;
    let st = svc.wires(Wait::default());
    assert!(st.not_ready.is_empty(), "{:?}", st.not_ready);
    assert!(st.wires.iter().all(|w| w.linked()));
    // one that does not come is said, and the VMs stay
    let says = |st: &Status, why: &str| {
        let want = format!("trusted has no network: wire b, {why}");
        assert!(st.not_ready.contains(&want), "{:?}", st.not_ready);
        assert!(all(st, VmState::Running));
    };
    *late.lock().unwrap() = usize::MAX;
    says(
        &svc.wires(Wait::default()),
        "the gw VM is not connected to it",
    );
    says(
        &svc.ready(Wait::default()),
        "the gw VM is not connected to it",
    );
    // and `up` starts and stops nothing for it: the work in the containers goes on
    let n = f.calls().len();
    assert!(all(&svc.up().unwrap(), VmState::Running));
    let c = f.calls()[n..].to_vec();
    assert!(
        !c.iter()
            .any(|c| c.starts_with("start") || c.contains("poweroff")),
        "{c:?}"
    );
    for p in ["gw", "zone", "relay-a", "relay-b"] {
        assert!(f.proc(p).lock().unwrap().exited.is_none(), "{p}");
    }
    // closed zones have no network, and the gateway's end does not come: the rest is waited for
    let closed = Wait { closed: true };
    assert!(svc.wires(closed).not_ready.is_empty());
    assert!(svc.ready(closed).not_ready.is_empty());
    *late.lock().unwrap() = 0;
    *zone_off.lock().unwrap() = true;
    says(
        &svc.wires(Wait::default()),
        "the zone VM is not connected to it",
    );
    says(&svc.wires(closed), "the zone VM is not connected to it");
}

#[test]
fn nothing_is_waited_for_without_a_relay_or_a_vm() {
    for (dies, want) in [
        (
            "relay-b",
            "trusted has no network: wire b, its relay does not run",
        ),
        ("gw", "the gw VM does not run"),
    ] {
        let f = Fake::new(|_| {});
        let slow = Timing {
            wires: Duration::from_secs(60),
            ..fast()
        };
        let svc = Service::new(f.clone(), slow);
        svc.up().unwrap();
        f.proc(dies).lock().unwrap().exited = Some(1);
        let t = Instant::now();
        assert_eq!(svc.wires(Wait::default()).not_ready, [want]);
        assert!(t.elapsed() < Duration::from_secs(20));
    }
}

#[test]
fn the_status_names_a_newer_kernel_when_the_guest_knows_one() {
    let f = Fake::new(|w| w.gw_kernel = Some("6.12.1+deb13-cloud-arm64".into()));
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let new = "6.12.9+deb13-cloud-arm64";
    for (says, newer, checked) in [
        (format!("{new} 1767000000\n"), Some(new), Some(1767000000)),
        // the one that runs, or an older one
        ("6.12.1+deb13-cloud-arm64 5\n".into(), None, Some(5)),
        ("6.11.9+deb13-cloud-arm64 5\n".into(), None, Some(5)),
        // no file; and what no honest guest writes
        (String::new(), None, None),
        (format!("{new}\n"), None, None),
        (format!("{new} soon\n"), None, None),
        (format!("{new} 5 run this\n"), None, None),
        ("6.12.9\u{1b}[2J-cloud-arm64 5\n".into(), None, Some(5)),
    ] {
        f.w().kernel_hint = says.clone();
        let st = svc.status();
        let gw = &st.vms[0];
        assert!(gw.ctl);
        assert_eq!(
            (gw.newer_kernel.as_deref(), gw.kernel_checked),
            (newer, checked),
            "{says:?}"
        );
        // the zone VM boots with UEFI: it is not asked
        assert_eq!(
            (&st.vms[1].newer_kernel, st.vms[1].kernel_checked),
            (&None, None)
        );
    }
}

/// Each zone is handed what the gateway has for it and never the other's; one that cannot get its
/// files does not keep the other from them.
#[test]
fn the_gateways_files_go_to_the_zone_they_are_for() {
    let bundle = |name: &str, byte: &str| {
        // larger than any other answer may be
        let content = byte.repeat(4 << 20);
        let file =
            serde_json::json!({"path": "sekimore", "mode": "0555", "content_base64": content});
        let program = serde_json::json!({"path": "sekimore", "arch": "amd64", "version": "1"});
        serde_json::json!({"format": 1, "name": name, "folder": "/opt/sekimore/gateway", "files": [file], "env": [], "program": program}).to_string()
    };
    let f = Fake::new(|w| {
        w.bundles.insert("sandbox", (200, bundle("sandbox", "A")));
        w.bundles.insert("trusted", (200, bundle("trusted", "B")));
    });
    let s = Service::new(f.clone(), fast());
    let of = |v: &[ZoneFiles]| -> Vec<(String, usize, Option<String>)> {
        v.iter()
            .map(|z| (z.zone.clone(), z.files, z.error.clone()))
            .collect()
    };
    // nothing runs
    let got = of(&Api::bundles(&s, &Bundles { approved: true }).unwrap());
    assert!(
        got.iter().all(|z| z.2.as_ref().unwrap().contains("run up")),
        "{got:?}"
    );
    s.up().unwrap();
    let ok = |z: &str, n| (z.to_string(), n, None);
    assert_eq!(
        of(&Api::bundles(&s, &Bundles { approved: true }).unwrap()),
        [ok("sandbox", 1), ok("trusted", 1)]
    );
    {
        let w = f.w();
        let first: Vec<_> = w
            .handed
            .iter()
            .map(|h| (h.zone.as_str(), h.files[0].bytes[0]))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_iter()
            .collect();
        assert_eq!(first, [("sandbox", 0), ("trusted", 0x04)]);
    }
    // the other's bundle, and a zone without rules
    f.w().handed.clear();
    f.w()
        .bundles
        .insert("sandbox", (200, bundle("trusted", "B")));
    f.w().bundles.insert("trusted", (404, "{}".into()));
    let got = of(&Api::bundles(&s, &Bundles { approved: true }).unwrap());
    assert!(
        got[0].2.as_ref().unwrap().contains("another zone"),
        "{got:?}"
    );
    // its rules are approved: that it has none is no success, and its old files go all the same
    assert_eq!(got[1].2.as_deref(), Some("the gateway has no rules for it"));
    assert_eq!(f.w().handed.len(), 1);
    assert!(f.w().handed[0].files.is_empty());
    // nothing is approved: a gateway that has files all the same is not asked for them
    f.w().handed.clear();
    f.w()
        .bundles
        .insert("trusted", (200, bundle("trusted", "B")));
    let got = of(&Api::bundles(&s, &Bundles { approved: false }).unwrap());
    assert_eq!(got, [ok("sandbox", 0), ok("trusted", 0)]);
    assert_eq!(f.w().handed.len(), 2);
    assert!(f
        .w()
        .handed
        .iter()
        .all(|h| *h == crate::bundle::none(h.zone)));
    f.w().bundles.insert("trusted", (404, "{}".into()));
    // what it says ends up in a terminal
    f.w()
        .bundles
        .insert("sandbox", (500, "a\u{1b}[2J\nb".into()));
    f.w().refuses = Some("no\u{1b}[2J room");
    let got = of(&Api::bundles(&s, &Bundles { approved: true }).unwrap());
    assert_eq!(
        got[0].2.as_deref(),
        Some("the gateway answered 500: a[2J b")
    );
    assert_eq!(got[1].2.as_deref(), Some("no[2J room"));
}

/// A zone whose approved rules have a credential for a model provider gets its placeholders as
/// variables beside the gateway's own; the other zone gets none of them.
#[test]
fn a_zone_gets_the_placeholders_of_its_approved_credentials() {
    use sekimore_vm_api::{ApprovedCredential, ApprovedCredentials};
    let bundle = |name: &str| {
        let env = serde_json::json!([{"name": "GIT_CONFIG_PARAMETERS", "value": "'a.b=c'"}]);
        serde_json::json!({"format": 1, "name": name, "folder": "/opt/sekimore/gateway", "files": [], "env": env}).to_string()
    };
    let creds = serde_json::json!({"tenant": "sandbox", "instance": "i", "credentials": [
        {"name": "anthropic", "kind": "header", "header": "x-api-key", "hosts": ["api.anthropic.com"],
         "state": "missing", "expires_unix": null, "placeholders": {"token": "sekimore-placeholder-A"}}]});
    let f = Fake::new(|w| {
        w.bundles.insert("sandbox", (200, bundle("sandbox")));
        w.bundles.insert("trusted", (200, bundle("trusted")));
        w.model_creds.insert("sandbox", (200, creds.to_string()));
    });
    let c = Arc::new(crate::credentials::Credentials::new(Box::new(|| {
        Ok(vec![])
    })));
    c.approve(ApprovedCredentials {
        project: "shop".into(),
        credentials: vec![ApprovedCredential {
            zone: "sandbox".into(),
            name: "anthropic".into(),
            kind: "header".into(),
            region: None,
            header: Some("x-api-key".into()),
            hosts: vec!["api.anthropic.com".into()],
        }],
    })
    .unwrap();
    let s = Service::new(f.clone(), fast()).with_credentials(c);
    s.up().unwrap();
    let got = Api::bundles(&s, &Bundles { approved: true }).unwrap();
    assert!(got.iter().all(|z| z.error.is_none()), "{got:?}");
    let env = |zone: &str| -> Vec<String> {
        let w = f.w();
        let h = w.handed.iter().find(|h| h.zone.as_str() == zone).unwrap();
        h.env.iter().map(|(n, v)| format!("{n}={v}")).collect()
    };
    assert_eq!(
        env("sandbox"),
        [
            "GIT_CONFIG_PARAMETERS='a.b=c'",
            "ANTHROPIC_API_KEY=sekimore-placeholder-A"
        ]
    );
    assert_eq!(env("trusted"), ["GIT_CONFIG_PARAMETERS='a.b=c'"]);
    // an agent of before refuses the set: what to do is said
    f.w().handed.clear();
    f.w().refuses = Some("malformed session stream: a variable that a gateway may not set");
    let got = Api::bundles(&s, &Bundles { approved: true }).unwrap();
    let e = got[0].error.as_deref().unwrap();
    assert!(e.ends_with("build it again"), "{e}");
    assert!(!got[1].error.as_deref().unwrap().contains("build it again"));
    // the gateway does not answer for the credentials: its files do not go without them
    f.w().refuses = None;
    f.w().model_creds.insert("sandbox", (500, "{}".into()));
    let got = Api::bundles(&s, &Bundles { approved: true }).unwrap();
    assert!(
        got[0]
            .error
            .as_deref()
            .unwrap()
            .contains("the gateway's credentials"),
        "{got:?}"
    );
}

#[test]
fn the_file_leaves_the_proxy_to_the_host_if_the_gateway_knows_of_one() {
    let f = Fake::new(|_| {});
    let s = Service::new(f.clone(), fast());
    s.up().unwrap();
    let keys = GatewayKeys {
        keys: vec!["ed25519:11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=".into()],
    };
    for knows in [false, true] {
        f.w().knows_proxy = knows;
        f.w().calls.clear();
        Api::gateway_keys(&s, &keys).unwrap();
        let w = f.w();
        let file = w.calls.iter().find(|c| c.contains("gateway.yml")).unwrap();
        let end = if knows {
            "]\nupstream_proxy: {from_api: true}\nE\n"
        } else {
            "]\nE\n"
        };
        assert!(file.contains(end), "{file}");
    }
}

#[test]
fn the_zone_vms_list_the_default_one_as_the_daemon_runs_it() {
    let d = sekimore_vm_sync::testdir::TestDir::new();
    let home = d.join("state");
    let paths = crate::config::Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(home.clone()),
        "HOME" => Some(d.join("u")),
        _ => None,
    })
    .unwrap();
    let mut f = Fake::new(|_| {});
    f.1 = Some(paths);
    let svc = Service::new(f, fast());
    let shown = |svc: &Service<Fake>| -> Vec<(String, VmState)> {
        let l = svc.zone_vms().unwrap();
        l.vms.into_iter().map(|v| (v.name, v.state)).collect()
    };
    assert_eq!(shown(&svc), [("zone".to_string(), VmState::Stopped)]);
    svc.create_vm(&CreateVm {
        name: "shop".into(),
        ..Default::default()
    })
    .unwrap();
    svc.up().unwrap();
    assert_eq!(
        shown(&svc),
        [
            ("zone".to_string(), VmState::Running),
            ("shop".to_string(), VmState::Stopped)
        ]
    );
    assert_eq!(svc.destroy_vm("zone").unwrap_err().code(), 409);
    svc.destroy_vm("shop").unwrap();
    assert_eq!(svc.destroy_vm("shop").unwrap_err().code(), 404);
    // a host without a home folder says so
    let bare = Service::new(Fake::new(|_| {}), fast());
    assert_eq!(bare.zone_vms().unwrap_err().code(), 500);
}

/// A client pages the gateway's records through the daemon: the query reaches the gateway as it
/// was asked, and one that is more than a query never reaches the gw VM.
#[test]
fn a_page_of_the_gateways_records_goes_with_its_query() {
    let f = Fake::new(|_| {});
    let s = Service::new(f.clone(), fast());
    s.up().unwrap();
    let call = |method: &str, path: &str| {
        let body = serde_json::json!({"method": method, "path": path}).to_string();
        let (code, body) =
            crate::handlers::route(&s, "POST", "/v1/vms/gw/gateway", body.as_bytes());
        (
            code,
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        )
    };
    let records = |f: &Fake| -> Vec<String> {
        let w = f.w();
        w.calls
            .iter()
            .filter(|c| c.starts_with("records "))
            .cloned()
            .collect()
    };
    let (code, page) = call("GET", "/v1/records/tenant/sandbox/dns?after=41&limit=2");
    assert_eq!(code, 200, "{page}");
    assert_eq!(page["code"], 200);
    assert_eq!(page["body"]["records"][0]["seq"], 42);
    assert_eq!(page["body"]["next"], 42);
    assert_eq!(
        records(&f),
        ["records http://localhost/v1/records/tenant/sandbox/dns?after=41&limit=2"]
    );
    // a page beyond 1 MiB reaches a client of the daemon whole
    let body = serde_json::json!({"method": "GET", "path": "/v1/records/a/b?after=0&limit=1000"});
    let (code, raw) = crate::handlers::route(
        &s,
        "POST",
        "/v1/vms/gw/gateway",
        body.to_string().as_bytes(),
    );
    assert!(code == 200 && raw.len() > 1 << 20, "{code} {}", raw.len());
    let mut answer = Vec::new();
    crate::http::write_response(&mut answer, code, &raw).unwrap();
    struct Daemon(io::Cursor<Vec<u8>>);
    impl io::Read for Daemon {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            io::Read::read(&mut self.0, b)
        }
    }
    impl io::Write for Daemon {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut d = Daemon(io::Cursor::new(answer));
    let (code, got) = crate::http::roundtrip(&mut d, "POST", "/v1/vms/gw/gateway", b"").unwrap();
    let got: sekimore_vm_api::GatewayAnswer = serde_json::from_slice(&got).unwrap();
    assert_eq!((code, got.code), (200, 200));
    assert_eq!(
        got.body["records"][0]["pad"].as_str().unwrap().len(),
        1 << 20
    );
    f.w().calls.clear();
    // without a query as before
    assert_eq!(
        call("GET", "/v1/records/tenant/sandbox/dns").1["body"]["next"],
        1
    );
    f.w().calls.clear();
    for (method, path) in [
        ("GET", "/v1/records/a/b?after=1;id"),
        ("GET", "/v1/records/a/b?after=$(id)"),
        ("GET", "/v1/records/a/b?after=`id`"),
        ("GET", "/v1/records/a/b?after=1'&limit=2"),
        ("GET", "/v1/records/a/b?after=1 &limit=2"),
        ("GET", "/v1/records/a/b?after=1\r\nX-A: b"),
        ("GET", "/v1/records/a/b?after=%0d%0a"),
        ("GET", "/v1/records/a/b?after=1&&limit=2"),
        ("GET", "/v1/records/a/b?after=1#x"),
        ("GET", "/v1/records/a/b?"),
        ("GET", "/v1/records/a/b?after=1?limit=2"),
        ("PUT", "/v1/tenants/sandbox?after=1"),
        ("POST", "/v1/requests:check?limit=1"),
    ] {
        let (code, e) = call(method, path);
        assert_eq!(code, 400, "{path:?}");
        let e = e["error"].as_str().unwrap();
        assert!(
            e.starts_with("not a query of the gateway's API"),
            "{path:?}: {e}"
        );
    }
    let long = format!("/v1/records/a/b?after=1{}", "&limit=1".repeat(40));
    assert!(call("GET", &long).1["error"]
        .as_str()
        .unwrap()
        .starts_with("not a query"));
    for path in [
        "/v1/../x?after=1",
        "/v1/a b?after=1",
        "/v2/records/a/b?after=1",
    ] {
        let e = call("GET", path).1;
        assert_eq!(e["error"], "not a request to the gateway's API", "{path:?}");
    }
    // nothing of it was sent to the gw VM
    assert!(f.w().calls.is_empty(), "{:?}", f.w().calls);
}

/// The host notes which containers were handed files, for `up` to know whether a zone VM too old to
/// take them can have any: before a set with files, gone after an empty one was taken, kept when
/// that failed; and of the disk it was put for.
#[test]
fn a_note_says_which_containers_may_have_the_gateways_files() {
    use crate::bundle::{maybe_given, OLD};
    use sekimore_vm_proto::enter::Zone;
    let bundle =
        serde_json::json!({"format": 1, "name": "sandbox", "folder": "/opt/sekimore/gateway",
        "files": [{"path": "ca.crt", "mode": "0444", "content_base64": "UEVN"}], "env": []})
        .to_string();
    let d = sekimore_vm_sync::testdir::TestDir::new();
    let paths = crate::config::Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(d.join("state")),
        "HOME" => Some(d.join("u")),
        _ => None,
    })
    .unwrap();
    let disk = paths.disk("zone");
    std::fs::create_dir_all(disk.parent().unwrap()).unwrap();
    std::fs::write(&disk, b"").unwrap();
    let mut f = Fake::new(|w| {
        w.bundles.insert("sandbox", (200, bundle.clone()));
        w.bundles.insert("trusted", (404, "{}".into()));
    });
    f.1 = Some(paths);
    let s = Service::new(f.clone(), fast());
    s.up().unwrap();
    let errors = |approved| -> Vec<Option<String>> {
        let v = Api::bundles(&s, &Bundles { approved }).unwrap();
        v.into_iter().map(|z| z.error).collect()
    };
    let noted = || [Zone::Sandbox, Zone::Trusted].map(|z| maybe_given(&disk, z));
    assert_eq!(noted(), [false, false]);
    // an agent that does not know the request: the note was put before, and stays
    f.w().refuses = Some("malformed session stream: unknown kind");
    let old = Some(OLD.to_string());
    assert_eq!(errors(true), [old.clone(), old.clone()]);
    assert_eq!(noted(), [true, false]);
    // nothing approved: the daemon says what the agent said; the note stays
    assert_eq!(errors(false), [old.clone(), old.clone()]);
    assert_eq!(noted(), [true, false]);
    // only those words, whole: a container's hook says more
    f.w().refuses = Some("the files are there, but the container did not take them in: malformed session stream: unknown kind");
    assert_ne!(errors(false)[0], old);
    assert_eq!(noted(), [true, false]);
    // an empty set taken: the note goes
    f.w().refuses = None;
    assert_eq!(errors(false), [None, None]);
    assert_eq!(noted(), [false, false]);
    assert_eq!(errors(true)[0], None);
    assert_eq!(noted(), [true, false]);
    // a disk made again has none; a note that is not whole is taken to be one. Windows gives a file
    // made again under the same name within 15 s the old one's creation time (tunnelling), and has
    // no inode here: the note stays, on the safe side
    std::fs::remove_file(&disk).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(&disk, b"").unwrap();
    assert_eq!(noted(), [cfg!(windows), false]);
    std::fs::write(disk.with_file_name("gateway-files.sandbox"), "made 1").unwrap();
    assert_eq!(noted(), [true, false]);
    // both zones with files: noted at once, each in its own
    f.w()
        .bundles
        .insert("trusted", (200, bundle.replace("sandbox", "trusted")));
    for _ in 0..50 {
        assert_eq!(errors(false), [None, None]);
        assert_eq!(errors(true), [None, None]);
        assert_eq!(noted(), [true, true]);
    }
    // a disk that cannot be told apart: noted all the same, and so taken to have them
    std::fs::remove_file(&disk).unwrap();
    crate::bundle::note_given(&disk, Zone::Sandbox).unwrap();
    assert_eq!(noted(), [true, true]);
}

/// A world with a home: the zone VM's disk, and where its state is saved.
fn with_home(f: impl FnOnce(&mut World)) -> (sekimore_vm_sync::testdir::TestDir, Fake) {
    let d = sekimore_vm_sync::testdir::TestDir::new();
    let h = d.join("h");
    let paths = crate::config::Paths::from_lookup(|k| (k == "SEKIMORE_VM_HOME").then(|| h.clone()))
        .unwrap();
    std::fs::create_dir_all(paths.disks.join("zone")).unwrap();
    std::fs::write(paths.disk("zone"), b"disk").unwrap();
    let Fake(w, _) = Fake::new(f);
    (d, Fake(w, Some(paths)))
}

fn zone_of(st: &Status) -> VmStatus {
    st.vms.iter().find(|v| v.name == "zone").unwrap().clone()
}

/// A daemon that suspended and exited, as after a restart of the host: a new one with the same
/// world.
fn suspended_world(f: impl FnOnce(&mut World)) -> (sekimore_vm_sync::testdir::TestDir, Fake) {
    let (d, fake) = with_home(f);
    let svc = Service::new(fake.clone(), fast());
    svc.up().unwrap();
    let st = svc.suspend("zone").unwrap();
    assert_eq!(zone_of(&st).state, VmState::Suspended, "{st:?}");
    assert!(svc.exit_requested());
    (d, fake)
}

#[test]
fn suspend_saves_the_zone_powers_the_gw_off_and_the_next_up_restores_the_zone() {
    let (_d, f) = with_home(|_| {});
    let paths = f.1.clone().unwrap();
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let n = f.calls().len();
    let st = svc.suspend("zone").unwrap();
    let z = zone_of(&st);
    assert_eq!(z.state, VmState::Suspended);
    let saved = z.saved.unwrap();
    assert!(saved.at > 0 && saved.bytes > 0, "{saved:?}");
    assert_eq!(states(&st)[0], ("gw".into(), VmState::Stopped));
    assert!(st.wires.iter().all(|w| !w.relay));
    let c = f.calls()[n..].to_vec();
    // the zone VM is saved, not powered off; the gw VM is powered off, not saved
    assert!(
        c.contains(&"exec zone sync; echo 3 > /proc/sys/vm/drop_caches".to_string()),
        "{c:?}"
    );
    assert!(
        !c.contains(&"exec zone systemctl poweroff".to_string()),
        "{c:?}"
    );
    assert!(
        c.contains(&"exec gw systemctl poweroff".to_string()),
        "{c:?}"
    );
    assert!(svc.exit_requested());
    assert!(saves::file(&paths, "zone").exists());
    assert!(!saves::dir(&paths, "gw").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(saves::file(&paths, "zone")).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
    }

    // the host restarted: a new daemon sees it suspended, and up restores it
    let svc = Service::new(f.clone(), fast());
    assert_eq!(zone_of(&svc.status()).state, VmState::Suspended);
    let n = f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    let r = zone_of(&st).resumed.unwrap();
    assert!(
        r.restored && r.why.is_none() && r.saved_at == saved.at,
        "{r:?}"
    );
    let c = f.calls()[n..].to_vec();
    assert!(
        c.contains(&"start gw".to_string()) && c.contains(&"restore zone".to_string()),
        "{c:?}"
    );
    assert!(!c.contains(&"start zone".to_string()), "{c:?}");
    // the gw VM boots anew, and answers, before the zone VM's state is used
    let pos = |x: &str| c.iter().position(|y| y == x).unwrap();
    assert!(pos("exec gw true") < pos("restore zone"), "{c:?}");
    // its clock is set, before anything else is asked of it
    let clock = c
        .iter()
        .position(|x| x.starts_with("exec zone date -u -s @"))
        .unwrap();
    assert!(
        !c[..clock]
            .iter()
            .any(|x| x.starts_with("exec zone") && !x.ends_with(" true")),
        "{c:?}"
    );
    // used once
    assert!(!saves::file(&paths, "zone").exists());
    assert!(!saves::restoring(&paths, "zone").exists());
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
    // a down and an up later it boots from its disk
    svc.down().unwrap();
    let svc = Service::new(f.clone(), fast());
    let n = f.calls().len();
    let st = svc.up().unwrap();
    assert_eq!(zone_of(&st).resumed, None);
    assert!(f.calls()[n..].contains(&"start zone".to_string()));
}

#[test]
fn the_gw_vm_is_never_saved_and_a_zone_that_does_not_run_is_not_either() {
    let (_d, f) = with_home(|_| {});
    let paths = f.1.clone().unwrap();
    let svc = Service::new(f.clone(), fast());
    let e = svc.suspend("zone").unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m.contains("does not run")),
        "{e:?}"
    );
    svc.up().unwrap();
    let e = svc.suspend("gw").unwrap_err();
    assert!(
        matches!(&e, ApiError::Bad(m) if m.contains("never saved")),
        "{e:?}"
    );
    let e = svc.suspend("other").unwrap_err();
    assert!(matches!(e, ApiError::Bad(_)), "{e:?}");
    assert!(all(&svc.status(), VmState::Running));
    assert!(!saves::dir(&paths, "zone").exists() && !svc.exit_requested());
}

/// A save that failed after the VM was paused, and it was not resumed: the zone VM is not said
/// to run.
#[test]
fn a_save_that_leaves_the_vm_paused_marks_it_failed() {
    let (_d, f) = with_home(|w| {
        w.save_error = Some(format!(
            "vfkit did not save the VM: no room; {}",
            sekimore_vm_vmm::STAYS_PAUSED
        ))
    });
    let paths = f.1.clone().unwrap();
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    assert!(svc.suspend("zone").is_err());
    let z = zone_of(&svc.status());
    assert_eq!(z.state, VmState::Failed);
    assert!(z.error.as_deref().unwrap().contains("paused"), "{z:?}");
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
    assert!(!svc.exit_requested());
    // up ends the paused VMM before it starts any, and boots the zone VM again
    let paused = f.proc("zone");
    let n = f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(paused.lock().unwrap().exited.is_some());
    assert!(!Arc::ptr_eq(&paused, &f.proc("zone")));
    let c = f.calls()[n..].to_vec();
    let at = |s: &str| c.iter().position(|c| c == s).unwrap();
    assert!(at("exec zone systemctl poweroff") < at("start gw"), "{c:?}");
    svc.down().unwrap();
}

/// The VMM to restore with does not start: the state it was given is not left behind.
#[test]
fn a_restore_whose_vmm_does_not_start_leaves_no_state() {
    let (_d, f) = suspended_world(|_| {});
    let paths = f.1.clone().unwrap();
    f.w().restore_start_fails = true;
    let svc = Service::new(f.clone(), fast());
    assert!(svc.up().is_err());
    assert!(!saves::restoring(&paths, "zone").exists());
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
}

/// vz's "permission denied" comes with what to look at.
#[test]
fn a_save_refused_as_permission_denied_says_what_to_look_at() {
    let (_d, f) = with_home(|w| {
        w.save_error = Some("vfkit did not save the VM: save: failed to save with error \u{201c}permission denied\u{201d}".into())
    });
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let e = svc.suspend("zone").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("logged in at the Mac with the login keychain unlocked")),
        "{e:?}"
    );
    svc.down().unwrap();
}

#[test]
fn a_save_that_fails_leaves_everything_running() {
    let (_d, f) = with_home(|w| w.save_error = Some("vfkit did not save the VM: no room".into()));
    let paths = f.1.clone().unwrap();
    let svc = Service::new(f.clone(), fast());
    svc.up().unwrap();
    let e = svc.suspend("zone").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("no room")),
        "{e:?}"
    );
    let st = svc.status();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(st.wires.iter().all(|w| w.relay));
    assert!(!svc.exit_requested());
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
    assert!(!saves::writing(&paths, "zone").exists());
    // and it can be taken down as before
    svc.down().unwrap();
}

#[test]
fn a_state_whose_disk_moved_on_is_discarded_and_the_zone_boots_from_its_disk() {
    let (_d, f) = suspended_world(|_| {});
    let paths = f.1.clone().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(paths.disk("zone"), b"disk, written to since").unwrap();
    let svc = Service::new(f.clone(), fast());
    let n = f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running));
    let r = zone_of(&st).resumed.unwrap();
    assert!(
        !r.restored && r.why.as_deref().unwrap().contains("disk"),
        "{r:?}"
    );
    let c = f.calls()[n..].to_vec();
    assert!(
        c.contains(&"start zone".to_string()) && !c.contains(&"restore zone".to_string()),
        "{c:?}"
    );
    assert!(!saves::dir(&paths, "zone").join("state.vzvmsave").exists());
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
    // told once: a later up of the running VMs, and the status, do not say it again
    assert_eq!(zone_of(&svc.up().unwrap()).resumed, None);
    assert_eq!(zone_of(&svc.status()).resumed, None);
}

/// Settings that ask for a longer disk: it grows before the start, so the saved memory, which
/// knows the shorter one, is not restored. The same settings restore it.
#[test]
fn a_state_saved_with_a_shorter_disk_than_the_settings_ask_is_discarded() {
    let small = |w: &mut World| {
        let mut s = sizes_of(8192);
        s.disk_mib = 0;
        w.sizes = Some(Ok(s));
        w.sizes_out = ("size sandbox 30720\nsize work 4096\n".into(), 0);
    };
    let (_d, f) = suspended_world(small);
    let svc = Service::new(f.clone(), fast());
    let r = zone_of(&svc.up().unwrap()).resumed.unwrap();
    assert!(r.restored, "{r:?}");
    svc.suspend("zone").unwrap();
    let paths = f.1.clone().unwrap();
    assert!(saves::read(&paths, "zone").unwrap().is_some());
    f.w().sizes = Some(Ok(sizes_of(8192)));
    let svc = Service::new(f.clone(), fast());
    let n = f.calls().len();
    let st = svc.up().unwrap();
    let r = zone_of(&st).resumed.unwrap();
    assert!(
        !r.restored
            && r.why
                .as_deref()
                .unwrap()
                .contains("the settings ask for a disk of 102400 MiB"),
        "{r:?}"
    );
    assert!(!f.calls()[n..].contains(&"restore zone".to_string()));
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
}

#[test]
fn a_gw_vm_that_does_not_come_up_leaves_the_state_for_the_next_up() {
    let (_d, f) = suspended_world(|_| {});
    let paths = f.1.clone().unwrap();
    f.w().crash_on_boot = Some("gw".into());
    let svc = Service::new(f.clone(), fast());
    assert!(svc.up().is_err());
    assert!(!f.calls().iter().any(|c| c == "restore zone"));
    assert!(saves::read(&paths, "zone").unwrap().is_some());
    assert_eq!(zone_of(&svc.status()).state, VmState::Suspended);
    f.w().crash_on_boot = None;
    let st = svc.up().unwrap();
    assert!(zone_of(&st).resumed.unwrap().restored);
    assert!(f.calls().iter().any(|c| c == "restore zone"));
}

#[test]
fn up_fresh_discards_the_state() {
    let (_d, f) = suspended_world(|_| {});
    let paths = f.1.clone().unwrap();
    let svc = Service::new(f.clone(), fast());
    let st = svc.up_with(Up { fresh: true }).unwrap();
    let r = zone_of(&st).resumed.unwrap();
    assert!(!r.restored && r.why.is_none(), "{r:?}");
    assert!(!f.calls().contains(&"restore zone".to_string()));
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
}

#[test]
fn a_restore_that_fails_boots_the_zone_from_its_disk_and_keeps_the_new_gw() {
    let (_d, f) = suspended_world(|_| {});
    let paths = f.1.clone().unwrap();
    f.w().restore_fails = true;
    let svc = Service::new(f.clone(), fast());
    let n = f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    let r = zone_of(&st).resumed.unwrap();
    assert!(!r.restored, "{r:?}");
    assert!(
        r.why.as_deref().unwrap().contains("could not be restored"),
        "{r:?}"
    );
    let c = f.calls()[n..].to_vec();
    let starts: Vec<&String> = c
        .iter()
        .filter(|x| x.starts_with("start") || x.starts_with("restore"))
        .collect();
    assert_eq!(starts, ["start gw", "restore zone", "start zone"], "{c:?}");
    assert!(!saves::restoring(&paths, "zone").exists());
    assert_eq!(saves::read(&paths, "zone").unwrap(), None);
}
