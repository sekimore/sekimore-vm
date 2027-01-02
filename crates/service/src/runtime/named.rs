//! Named zone VMs that run beside the default one (Issue #101): `up <name>` and `down <name>`.
//!
//! The gw VM starts with the first zone VM and stops with the last. It is started with the ports of
//! `vm.zones.max` slots ([`crate::config::slot_wires`]); a named zone VM takes a free slot when it
//! starts, and its two wires are added while the gw VM and the other zone VMs run:
//!
//! 1. a relay for each wire (the gw VM's slot port, the zone VM's own port);
//! 2. in the gw VM, a TAP for each with the slot's MAC, a closed tenant for it in sekimore-gw
//!    (`z<id>-sandbox`, `z<id>-trusted`: from the id, so a rename does not touch them), and the
//!    wire's forwarder in the tenant's namespace;
//! 3. the zone VM, a copy of the zone image at its first start; once it answers, the host tells it
//!    its wires' numbers, and it rewrites its wires before its containers start.
//!
//! Rules stay the caller's: the tenants are closed until they are approved. A gateway that takes
//! its tenants from its file (`mode: standalone`) takes none over its API, so the start is refused.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use sekimore_vm_api::{GatewayCall, Status, VmState, DEFAULT_VM};
use sekimore_vm_vmm::VmSpec;

use super::{Api, ApiError, Service, Vm};
use crate::config::{slot_wires, SlotWire, WIRES, WIRE_PREFIX};
use crate::host::{Host, Relay};
use crate::saves;
use crate::sizes;
use crate::state::Event;
use crate::vms::{self, Found, VmsError};

/// The script in a zone image that takes its wires from the host before its containers start.
const GATE: &str = "/usr/local/lib/sekivm/wire-id.sh";
/// How long the gw VM's part of adding or removing a slot's wires may take.
const GW_STEP: Duration = Duration::from_secs(60);

/// The named zone VMs that run, and how many slots the running gw VM was started with.
#[derive(Default)]
pub(super) struct Zones {
    list: Vec<Named>,
    /// Of the running gw VM; 0 while it does not run.
    pub(super) slots: u32,
    /// The gw VM was started alone (`up --gateway`), for plain `up` to start the default zone VM
    /// beside it.
    pub(super) alone: bool,
}

impl Zones {
    /// Whether a named zone VM's VMM runs (an entry kept for what a down left in the gw VM does not).
    fn running(&self) -> bool {
        self.list.iter().any(|n| n.vm.proc.is_some())
    }

    /// The names of the named zone VMs it has, running or not.
    pub(super) fn names(&self) -> Vec<String> {
        self.list.iter().map(|n| n.name.clone()).collect()
    }

    /// The state of the named zone VM with this id.
    pub(super) fn state(&self, id: &str) -> VmState {
        self.list
            .iter()
            .find(|n| n.vm.name == id)
            .map_or(VmState::Stopped, |n| n.vm.state)
    }
}

pub(super) struct Named {
    vm: Vm,
    slot: u32,
    relays: Vec<Box<dyn Relay>>,
    memory_mib: u64,
    name: String,
}

/// A VM's name lives as long as the daemon (`Vm::name` is `&'static str`): each id once.
fn intern(id: &str) -> &'static str {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = seen.iter().find(|s| **s == id) {
        return s;
    }
    let s: &'static str = Box::leak(id.to_owned().into_boxed_str());
    seen.push(s);
    s
}

/// `2G`, `2048M` (as a spec has it) in MiB.
pub(super) fn mib_of(mem: &str) -> u64 {
    let (n, unit) = match mem.strip_suffix('G') {
        Some(n) => (n, 1024),
        None => (mem.strip_suffix('M').unwrap_or(mem), 1),
    };
    n.parse::<u64>().map_or(0, |n| n * unit)
}

/// The tenant of a named zone VM's wire.
pub(super) fn tenant(id: &str, w: &SlotWire) -> String {
    let what = match w.name {
        "a" => WIRES[0].tenant,
        _ => WIRES[1].tenant,
    };
    format!("{id}-{what}")
}

/// What the host tells the zone VM: the numbers of its two wires, one line each.
pub(super) fn wires_note(w: &[SlotWire; 2]) -> String {
    format!("A={}\nB={}\n", w[0].n, w[1].n)
}

/// The default zone VM's note: the image's own wires.
fn wires_note_default() -> String {
    "A=1\nB=2\n".into()
}

/// The zone VM's script that puts the note where wire-id.sh waits for it, at once.
fn tell_script(note: &str) -> String {
    format!(
        "set -e\nmkdir -p /run/sekivm\nprintf '{}' > /run/sekivm/wires.new\nmv /run/sekivm/wires.new /run/sekivm/wires\n",
        note.replace('\n', "\\n")
    )
}

/// The gw VM's script that makes a slot's TAPs (down, with the slot's MACs) for sekimore-gw to take,
/// after it removes what an earlier run of the slot left.
fn gw_add_script(slot: u32, w: &[SlotWire; 2]) -> String {
    format!(
        "set -eu\n{}\
mtu=$(sed -n 's/^MTU=//p' /etc/sekivm/wire-a.env); [ -n \"$mtu\" ] || mtu=1500\n\
install -d /run/systemd/network /run/sekivm\n\
printf '# sekimore-vm: slot {slot} belongs to sekimore-gw\\n[Match]\\nMACAddress={} {}\\n\\n[Link]\\nUnmanaged=yes\\n' > /run/systemd/network/10-sekivm-slot-{slot}.network\n\
networkctl reload >/dev/null 2>&1 || :\n\
for x in 'a {}' 'b {}'; do\n\
  set -- $x\n\
  ip tuntap add dev wire-s{slot}$1 mode tap\n\
  ip link set dev wire-s{slot}$1 address $2 mtu $mtu\n\
done\n\
echo \"$mtu\"\n",
        gw_clear(slot, w),
        w[0].gw_mac,
        w[1].gw_mac,
        w[0].gw_mac,
        w[1].gw_mac,
    )
}

/// Shell lines that stop a slot's forwarders and delete its interfaces wherever they are.
fn gw_clear(slot: u32, w: &[SlotWire; 2]) -> String {
    format!(
        "systemctl stop sekivm-fwd-s{slot}a sekivm-fwd-s{slot}b >/dev/null 2>&1 || :\n\
systemctl reset-failed sekivm-fwd-s{slot}a sekivm-fwd-s{slot}b >/dev/null 2>&1 || :\n\
for m in {} {}; do\n\
  for ns in '' $(ip netns list 2>/dev/null | cut -d' ' -f1); do\n\
    n=${{ns:+-n $ns}}\n\
    for d in $(ip $n -o link show 2>/dev/null | grep -i \"link/ether $m \" | cut -d: -f2 | cut -d@ -f1); do ip $n link del \"$d\" || :; done\n\
  done\n\
done\n",
        w[0].gw_mac, w[1].gw_mac
    )
}

/// The gw VM's script that starts a wire's forwarder in its tenant's namespace, once sekimore-gw
/// has put the TAP there as lan0.
fn gw_forwarder(slot: u32, w: &SlotWire, tenant: &str, mtu: u32) -> String {
    let unit = format!("sekivm-fwd-s{slot}{}", w.name);
    format!(
        "set -eu\nsystemd-run --quiet --unit={unit} -p Restart=always -p RestartSec=1 -p StartLimitIntervalSec=0 \
/bin/sh -c '/usr/local/lib/sekivm/wire-ready.sh \"$0\" \"$1\" && exec ip netns exec \"gwt-$0\" /usr/local/bin/sekivm-cable fwd -connect \"vsock:2:$2\" -dev lan0 -mac \"$1\" -mtu \"$3\" -state \"/run/sekivm/fwd-$4.state\"' \
{tenant} {} {} {mtu} s{slot}{}\n",
        w.gw_mac, w.gw_port, w.name
    )
}

fn failed(e: VmsError) -> ApiError {
    match e.code() {
        400 => ApiError::Bad(e.to_string()),
        404 | 409 => ApiError::Busy(e.to_string()),
        _ => ApiError::Failed(e.to_string()),
    }
}

impl<H: Host> Service<H> {
    fn gw_runs(&self) -> bool {
        let g = self.lock();
        g.vms[0].state == VmState::Running && g.vms[0].proc.is_some()
    }

    fn default_runs(&self) -> bool {
        self.lock().vms[1].proc.is_some()
    }

    /// The default zone VM keeps the image's wires (1 and 2). An image that waits for the host's
    /// word (wire-id.sh) is told as soon as it answers, at every start, instead of after its
    /// wait. A reboot from inside waits the 60 s, then keeps them.
    pub(super) fn tell_default_wires(&self) {
        let cmd = tell_script(&wires_note_default());
        let _ = self.host.exec(DEFAULT_VM, &cmd, Duration::from_secs(10));
    }

    /// The gw VM's vsock ports as the host config has them now: its spec was made when the daemon
    /// started, and vm.zones.max counts from the gw VM's next start.
    /// Read once, so the ports it declares and the slots start_named may use until its next start
    /// are the same number.
    pub(super) fn gw_fresh_ports(&self) -> Result<u32, String> {
        let slots = self.host.zone_slots()?;
        let mut listen = self.host.spec("gw").vsock_listen;
        listen.extend(self.host.slot_listen(slots));
        self.lock().vms[0].spec.vsock_listen = listen;
        Ok(slots)
    }

    /// Whether plain `up` has to start the default zone VM beside the gw VM and named ones that run:
    /// tearing down would stop them.
    pub(super) fn named_beside(&self) -> bool {
        let g = self.lock();
        (g.named.running() || g.named.alone)
            && g.vms[0].state == VmState::Running
            && g.vms[1].proc.is_none()
    }

    /// Whether the named zone VM with this id runs (or starts, or stops).
    pub(super) fn named_busy(&self, id: &str) -> bool {
        self.lock().named.list.iter().any(|n| n.vm.name == id)
    }

    /// Starts the named zone VM `name`; `zone` is the default one, which plain `up` starts.
    pub(super) fn up_named(&self, name: &str) -> Result<(), ApiError> {
        if !self.host.named_zones() {
            return Err(ApiError::Bad(format!(
                "{name}: a named zone VM does not start on this system yet (macOS only); the default zone VM does: sekimore-vm up"
            )));
        }
        let paths = self
            .host
            .paths()
            .ok_or_else(|| ApiError::Failed("no home folder".into()))?;
        // claimed before it is looked up: a destroy or rename waits for none of this (409)
        drop(self.claim()?);
        let release = self.release_on_drop();
        let found = vms::find(paths, name).map_err(failed)?;
        self.reap_named();
        if self.named_busy(&found.id) {
            let id = intern(&found.id);
            match self.with_named(id, |n| (n.vm.proc.is_some(), n.vm.state)) {
                Some((true, VmState::Running)) => return Ok(()),
                Some((true, s)) => return Err(ApiError::Busy(format!("{name} is {}", s.as_str()))),
                // what a down left in the gw VM goes first: its tenants hold the slot's MACs
                _ => {
                    let left = self.stop_named(id, self.gw_runs());
                    if !left.is_empty() {
                        return Err(ApiError::Failed(format!(
                            "{name}: what its last run left is not cleared: {}. down {name}, then up {name}",
                            left.join("; ")
                        )));
                    }
                }
            }
        }
        let want = found.memory_mib.unwrap_or(sizes::NAMED_MEMORY);
        self.admit(name, want)?;
        let started_gw = !self.gw_runs();
        if started_gw {
            // starting it clears the run directory, where the running VMs' sockets are
            let running: Vec<String> = {
                let g = self.lock();
                let mut r: Vec<String> = g.named.list.iter().map(|n| n.name.clone()).collect();
                if g.vms[1].proc.is_some() {
                    r.insert(0, DEFAULT_VM.into());
                }
                r
            };
            if !running.is_empty() {
                return Err(ApiError::Busy(format!(
                    "the gw VM does not run while {} do: sekimore-vm down, then up",
                    running.join(", ")
                )));
            }
            self.start_gw_alone().map_err(ApiError::Failed)?;
        }
        let r = self.start_named(paths, &found, want);
        if r.is_err() && started_gw && !self.default_runs() && !self.lock().named.running() {
            let _ = self.stop_one(0);
            let mut g = self.lock();
            g.named.list.retain(|n| n.vm.proc.is_some());
            g.named.slots = 0;
        }
        drop(release);
        r?;
        self.named_ready(name, intern(&found.id))
    }

    /// As plain `up`: returns when its containers can be used. One that cannot in time is said,
    /// and the VM keeps running, so a person can look into it.
    fn named_ready(&self, name: &str, id: &'static str) -> Result<(), ApiError> {
        let mut not_ready = match self.host.exec(
            id,
            &sizes::ready_script(super::READY_LIMIT),
            super::READY_TIMEOUT,
        ) {
            Ok((out, 0)) => sizes::not_ready(&out),
            Ok((_, code)) => vec![format!("the containers were not asked: exit {code}")],
            Err(e) => vec![format!("the containers were not asked: {e}")],
        };
        // wire-id.sh waits 60 s for the note: a control channel later than that leaves the
        // containers on the wires of the last boot, which the gw VM has no tenant for
        let slot = self.with_named(id, |n| n.slot).unwrap_or(0);
        let [a, b] = slot_wires(slot);
        let want = format!("{} {}", a.n, b.n);
        match self
            .host
            .exec(id, "cat /var/lib/sekivm/wires-now", self.timing.probe)
        {
            Ok((out, 0)) if out.trim() == want => {}
            Ok((out, _)) => not_ready.push(format!(
                "its containers are on wires {}, not {want}: it answered after the 60 s they wait (down {name}, then up {name})",
                out.trim().chars().take(40).collect::<String>()
            )),
            Err(e) => not_ready.push(format!("its wires were not asked: {e}")),
        }
        if not_ready.is_empty() {
            return Ok(());
        }
        Err(ApiError::Failed(format!(
            "{name} runs, but not all of it can be used: {}",
            not_ready.join("; ")
        )))
    }

    /// A start that does not fit in memory beside what runs is refused with the numbers.
    fn admit(&self, name: &str, want: u64) -> Result<(), ApiError> {
        let memory = self
            .host
            .memory()
            .map_err(|e| ApiError::Failed(format!("this computer's size: {e}")))?;
        let running: Vec<(String, u64)> = {
            let g = self.lock();
            let mut r = vec![("gw".to_string(), mib_of(&g.vms[0].spec.mem))];
            if g.vms[1].proc.is_some() {
                r.push((DEFAULT_VM.into(), mib_of(&g.vms[1].spec.mem)));
            }
            r.extend(g.named.list.iter().map(|n| (n.name.clone(), n.memory_mib)));
            r
        };
        sizes::admit(name, want, &running, memory).map_err(ApiError::Busy)
    }

    /// `up --gateway`: the gw VM alone, so that a project's rules can be looked at and approved
    /// before any zone VM runs. One that runs is left as it is, with what runs beside it. Plain `up`
    /// starts the default zone VM beside it ([`Self::up_beside`]); `down` stops it.
    pub(super) fn up_gateway(&self) -> Result<(), ApiError> {
        // the way a named zone VM starts it, which only systems with named zone VMs have
        if !self.host.named_zones() {
            return Err(ApiError::Bad(
                "the gw VM does not start alone on this system yet (macOS only): sekimore-vm up"
                    .into(),
            ));
        }
        drop(self.claim()?);
        let release = self.release_on_drop();
        drop(self.reap_all());
        self.reap_named();
        if self.gw_runs() {
            return Ok(());
        }
        // starting it clears the run directory, where a running VM's sockets are
        let running: Vec<String> = {
            let g = self.lock();
            let mut r: Vec<String> = g.named.list.iter().map(|n| n.name.clone()).collect();
            if g.vms[1].proc.is_some() {
                r.insert(0, DEFAULT_VM.into());
            }
            r
        };
        if !running.is_empty() {
            return Err(ApiError::Busy(format!(
                "the gw VM does not run while {} do: sekimore-vm down, then up",
                running.join(", ")
            )));
        }
        // what a failed start left: a VMM that did not end, the default zone VM's relays
        let left = {
            let g = self.lock();
            g.vms.iter().any(|v| v.proc.is_some()) || g.relays.iter().any(|r| r.is_some())
        };
        if left {
            self.tear_down(true)
                .map_err(|e| ApiError::Failed(format!("nothing was started: {e}")))?;
        }
        if let Err(e) = self.start_gw_alone() {
            let _ = self.stop_one(0);
            let mut g = self.lock();
            g.named.slots = 0;
            let v = &mut g.vms[0];
            let _ = v.kill();
            v.state = VmState::Failed;
            v.error = Some(e.clone());
            return Err(ApiError::Failed(e));
        }
        self.lock().named.alone = true;
        drop(release);
        Ok(())
    }

    /// The gw VM alone, when no zone VM runs: nothing is left to tear down, so what a run before
    /// left is cleared first.
    fn start_gw_alone(&self) -> Result<(), String> {
        let verified = self.host.verify()?;
        let slots = self.gw_fresh_ports()?;
        let spec = self.lock().vms[0].spec.clone();
        self.host.wait_free(&spec)?;
        self.host
            .clean()
            .map_err(|e| format!("clearing the run directory: {e}"))?;
        let direct = self.host.prepare_boot(&spec)?;
        {
            let mut g = self.lock();
            let p = self.host.start_vm(&verified, &spec, direct)?;
            let v = &mut g.vms[0];
            v.error = None;
            v.on(Event::Start);
            v.proc = Some(p);
            g.verified = Some(verified);
            g.named.slots = slots;
        }
        self.wait_ctl(Some("gw"), self.timing.ctl)
    }

    fn start_named(
        &self,
        paths: &crate::config::Paths,
        found: &Found,
        want: u64,
    ) -> Result<(), ApiError> {
        // the gateway takes new tenants over its API only when it is managed
        let st = self
            .pass_on(&GatewayCall {
                method: "GET".into(),
                path: "/v1/status".into(),
                body: None,
            })
            .map_err(ApiError::Failed)?;
        if st.body["mode"] != "managed" {
            return Err(ApiError::Busy(format!(
                "{}: the gateway takes its tenants from its file (mode {}), and none over its API: approve a project first (sekimore-vm approve)",
                found.name,
                st.body["mode"].as_str().unwrap_or("unknown")
            )));
        }
        let slot = {
            let g = self.lock();
            let slots = g.named.slots;
            (1..=slots)
                .find(|s| g.named.list.iter().all(|n| n.slot != *s))
                .ok_or_else(|| {
                    ApiError::Busy(format!(
                        "{}: all {slots} slots for named zone VMs are in use (vm.zones.max takes effect when the gw VM starts again)",
                        found.name
                    ))
                })?
        };
        crate::zoneimage::make_disk(paths, &found.id, found.disk_mib).map_err(ApiError::Failed)?;
        let id = intern(&found.id);
        let mut spec: VmSpec = self.host.spec(id);
        spec.mem = format!("{want}M");
        spec.cpus = found.cpus.unwrap_or(sizes::NAMED_CPUS);
        let vm = Vm {
            name: id,
            spec,
            state: VmState::Stopped,
            proc: None,
            error: None,
            note: None,
        };
        self.lock().named.list.push(Named {
            vm,
            slot,
            relays: Vec::new(),
            memory_mib: want,
            name: found.name.clone(),
        });
        let r = self.wire_and_boot(id, slot);
        if let Err(e) = &r {
            let _ = writeln_err(&format!("{}: not started: {e}", found.name));
            self.stop_named(id, self.gw_runs());
        }
        r.map_err(ApiError::Failed)
    }

    /// The wires of the slot, then the zone VM, then its wires' numbers.
    fn wire_and_boot(&self, id: &'static str, slot: u32) -> Result<(), String> {
        let wires = slot_wires(slot);
        for w in &wires {
            let r = self.host.start_slot_relay(w, id)?;
            self.with_named(id, |n| n.relays.push(r));
        }
        self.gw_add(id, slot, &wires)?;
        let spec = self.with_named(id, |n| n.vm.spec.clone()).ok_or("gone")?;
        self.host.wait_free(&spec)?;
        self.host
            .clean_vm(id)
            .map_err(|e| format!("clearing {id}'s socket: {e}"))?;
        let direct = self.host.prepare_boot(&spec)?;
        {
            let mut g = self.lock();
            let g = &mut *g;
            let verified = g
                .verified
                .as_ref()
                .ok_or("the VMM is not verified: run up")?;
            let p = self.host.start_vm(verified, &spec, direct)?;
            if let Some(n) = g.named.list.iter_mut().find(|n| n.vm.name == id) {
                n.vm.on(Event::Start);
                n.vm.proc = Some(p);
            }
        }
        self.wait_named_ctl(id)?;
        match self
            .host
            .exec(id, &format!("test -x {GATE}"), self.timing.probe)
        {
            Ok((_, 0)) => {}
            // without it the VM keeps the default zone VM's wires: it must not run
            Ok(_) => {
                return Err(format!(
                    "the zone image has no {GATE}, so it cannot take its wires from the host"
                ))
            }
            Err(e) => return Err(e),
        }
        let (out, code) = self.host.exec(
            id,
            &tell_script(&wires_note(&wires)),
            self.timing.probe.max(Duration::from_secs(10)),
        )?;
        if code != 0 {
            return Err(format!("telling {id} its wires: {}", out.trim()));
        }
        self.with_named(id, |n| n.vm.on(Event::CtlReady));
        Ok(())
    }

    fn with_named<T>(&self, id: &str, f: impl FnOnce(&mut Named) -> T) -> Option<T> {
        self.lock()
            .named
            .list
            .iter_mut()
            .find(|n| n.vm.name == id)
            .map(f)
    }

    fn wait_named_ctl(&self, id: &'static str) -> Result<(), String> {
        let end = Instant::now() + self.timing.ctl;
        loop {
            let failed = self.with_named(id, |n| {
                n.vm.reap(self.host.vmm_name(), || self.host.vm_logs(id));
                (n.vm.state == VmState::Failed).then(|| n.vm.error.clone().unwrap_or_default())
            });
            if let Some(Some(e)) = failed {
                return Err(e);
            }
            if matches!(self.host.exec(id, "true", self.timing.probe), Ok((_, 0))) {
                return Ok(());
            }
            if Instant::now() >= end {
                return Err(format!(
                    "no control channel within {}s",
                    self.timing.ctl.as_secs()
                ));
            }
            std::thread::sleep(self.timing.poll.min(Duration::from_millis(250)));
        }
    }

    /// The slot's TAPs, closed tenants and forwarders in the gw VM.
    fn gw_add(&self, id: &str, slot: u32, wires: &[SlotWire; 2]) -> Result<(), String> {
        let (out, code) = self.host.exec("gw", &gw_add_script(slot, wires), GW_STEP)?;
        if code != 0 {
            return Err(format!("the gw VM's TAPs for {id}: {}", out.trim()));
        }
        let mtu: u32 = out.trim().parse().unwrap_or(1500);
        for w in wires {
            let t = tenant(id, w);
            let body = serde_json::json!({
                "mac": w.gw_mac,
                "address": format!("{}/{WIRE_PREFIX}", w.gw_addr),
                "peer": {"mac": w.zone_mac, "address": w.zone_addr},
            });
            let put = GatewayCall {
                method: "PUT".into(),
                path: format!("/v1/tenants/{t}"),
                body: Some(body),
            };
            let mut a = self.pass_on(&put)?;
            if a.code == 409 {
                // what an earlier run left under this name
                self.delete_tenant(&t)?;
                a = self.pass_on(&put)?;
            }
            if !matches!(a.code, 200 | 201) {
                return Err(format!("the gateway's tenant {t}: {} {}", a.code, a.body));
            }
            let (out, code) = self
                .host
                .exec("gw", &gw_forwarder(slot, w, &t, mtu), GW_STEP)?;
            if code != 0 {
                return Err(format!("the forwarder of {t}: {}", out.trim()));
            }
        }
        Ok(())
    }

    /// Deletes the gateway's tenant `t`. The gateway takes a DELETE only for the instance it names
    /// (`{"instance": ...}`, from its list), or `null` for a namespace an earlier run of it left.
    fn delete_tenant(&self, t: &str) -> Result<(), String> {
        let list = self.pass_on(&GatewayCall {
            method: "GET".into(),
            path: "/v1/tenants".into(),
            body: None,
        })?;
        if list.code != 200 {
            return Err(format!(
                "the gateway's tenants: {} {}",
                list.code, list.body
            ));
        }
        let named = |key: &str| {
            list.body[key]
                .as_array()
                .and_then(|l| l.iter().find(|r| r["name"] == t).cloned())
        };
        let instance = match (named("tenants"), named("leftovers")) {
            (Some(row), _) => row["instance"].clone(),
            (None, Some(_)) => serde_json::Value::Null,
            // not there: nothing to delete
            (None, None) => return Ok(()),
        };
        let a = self.pass_on(&GatewayCall {
            method: "DELETE".into(),
            path: format!("/v1/tenants/{t}"),
            body: Some(serde_json::json!({ "instance": instance })),
        })?;
        match a.code {
            200 | 204 | 404 => Ok(()),
            c => Err(format!("the gateway's tenant {t}: {c} {}", a.body)),
        }
    }

    /// Takes the slot's wires out of the gw VM; what stays, in words.
    fn gw_remove(&self, id: &str, slot: u32) -> Vec<String> {
        let wires = slot_wires(slot);
        let mut left = Vec::new();
        let (out, code) = match self.host.exec(
            "gw",
            &format!("set -u\n{}", gw_clear_forwarders(slot)),
            GW_STEP,
        ) {
            Ok(r) => r,
            Err(e) => (e, 1),
        };
        if code != 0 {
            left.push(format!("forwarders: {}", out.trim()));
        }
        for w in &wires {
            if let Err(e) = self.delete_tenant(&tenant(id, w)) {
                left.push(e);
            }
        }
        let script = format!(
            "set -u\n{}rm -f /run/systemd/network/10-sekivm-slot-{slot}.network\nnetworkctl reload >/dev/null 2>&1 || :\n",
            gw_clear(slot, &wires)
        );
        match self.host.exec("gw", &script, GW_STEP) {
            Ok((_, 0)) => {}
            Ok((out, _)) => left.push(format!("TAPs: {}", out.trim())),
            Err(e) => left.push(format!("TAPs: {e}")),
        }
        left
    }

    /// Notices named zone VMs whose VMM exited by itself.
    fn reap_named(&self) {
        let mut g = self.lock();
        for n in g.named.list.iter_mut() {
            let name = n.vm.name;
            n.vm.reap(self.host.vmm_name(), || self.host.vm_logs(name));
        }
    }

    /// Powers the named zone VM off (poweroff, then quit, then kill), takes its wires out of the gw
    /// VM (`gw`: the gw VM runs on) and stops its relays.
    fn stop_named(&self, id: &'static str, gw: bool) -> Vec<String> {
        let mut left = Vec::new();
        let has = self.with_named(id, |n| {
            if n.vm.proc.is_some() {
                n.vm.on(Event::Stop);
                true
            } else {
                false
            }
        });
        if has == Some(true) {
            let _ = self
                .host
                .exec(id, "systemctl poweroff", Duration::from_secs(10));
            for (d, quit) in [(self.timing.poweroff, true), (self.timing.quit, false)] {
                let end = Instant::now() + d;
                let gone = loop {
                    let done = self.with_named(id, |n| match n.vm.proc.as_mut() {
                        None => true,
                        Some(p) => matches!(p.try_wait(), Ok(Some(_))),
                    });
                    if done != Some(false) || Instant::now() >= end {
                        break done != Some(false);
                    }
                    std::thread::sleep(self.timing.poll.min(Duration::from_millis(100)));
                };
                if gone {
                    break;
                }
                if quit {
                    self.with_named(id, |n| n.vm.proc.as_mut().map(|p| p.quit()));
                }
            }
            if let Some(Err(e)) = self.with_named(id, |n| n.vm.kill()) {
                left.push(e);
            }
        }
        let slot = self.with_named(id, |n| n.slot).unwrap_or(0);
        let mut in_gw = Vec::new();
        if gw && slot > 0 {
            in_gw = self.gw_remove(id, slot);
        }
        let ended = self
            .with_named(id, |n| {
                for r in n.relays.iter_mut() {
                    r.stop();
                }
                n.relays.clear();
                n.vm.proc.is_none()
            })
            .unwrap_or(false);
        if ended {
            let _ = self.host.clean_vm(id);
        }
        {
            let mut g = self.lock();
            match g.named.list.iter().position(|n| n.vm.name == id) {
                // a VMM that does not end keeps its entry: nothing may start on its disk. What
                // stays in the gw VM keeps it too, with its slot: a down or up again clears it
                Some(i) if ended && in_gw.is_empty() => {
                    g.named.list.remove(i);
                }
                _ => {}
            }
        }
        left.extend(in_gw);
        left
    }

    /// Stops the named zone VM `name`; the gw VM too when no zone VM runs any more.
    pub(super) fn down_named(&self, name: &str) -> Result<(), ApiError> {
        let paths = self
            .host
            .paths()
            .ok_or_else(|| ApiError::Failed("no home folder".into()))?;
        drop(self.claim()?);
        let release = self.release_on_drop();
        let found = vms::find(paths, name).map_err(failed)?;
        self.reap_named();
        if !self.named_busy(&found.id) {
            return Ok(());
        }
        let id = intern(&found.id);
        let gw = self.gw_runs();
        let mut left = self.stop_named(id, gw);
        let last = !self.default_runs() && !self.lock().named.running();
        if last {
            match self.stop_one(0) {
                Ok(_) => {
                    // with the gw VM, what was left in it is gone
                    let mut g = self.lock();
                    g.named.list.retain(|n| n.vm.proc.is_some());
                    g.named.slots = 0;
                }
                Err(e) => left.push(e),
            }
        }
        drop(release);
        if left.is_empty() {
            Ok(())
        } else {
            Err(ApiError::Failed(format!(
                "{name} is stopped, but not all is cleared: {}. down {name} again",
                left.join("; ")
            )))
        }
    }

    /// For `down` and a failed `up`: every named zone VM goes with the rest; the gw VM is going too,
    /// so nothing is taken out of it.
    pub(super) fn stop_all_named(&self) -> Vec<String> {
        let ids: Vec<&'static str> = self.lock().named.list.iter().map(|n| n.vm.name).collect();
        let mut left = Vec::new();
        for id in ids {
            left.extend(self.stop_named(id, false));
        }
        self.lock().named.slots = 0;
        left
    }

    /// Plain `up` while the gw VM runs for named zone VMs: the default zone VM and its wires start
    /// beside them, nothing is torn down.
    pub(super) fn up_beside(&self, fresh: bool) -> Result<Status, ApiError> {
        // as a named one: it has to fit beside what runs
        let want = match self.host.sizes() {
            Ok(Some(s)) => s.memory_mib,
            _ => mib_of(&self.lock().vms[1].spec.mem),
        };
        self.admit(DEFAULT_VM, want)?;
        let r = (|| -> Result<(), String> {
            let sizes = self.host.sizes()?;
            let spec = self.lock().vms[1].spec.clone();
            self.host.wait_free(&spec)?;
            // its saved state, as plain up would restore it: the gw VM that runs was started anew
            // after the save (a suspend stops everything), so only the zone VM comes back
            let sha = self.lock().verified.as_ref().map(|v| v.sha256.clone());
            let saved = sha.and_then(|sha| self.usable_save(&sha, sizes.as_ref(), fresh));
            if let Some(s) = &sizes {
                self.host.fit_disk(s)?;
                let mut g = self.lock();
                g.vms[1].spec.mem = format!("{}M", s.memory_mib);
                g.vms[1].spec.cpus = s.cpus;
            }
            for (i, w) in WIRES.iter().enumerate() {
                let up = self.lock().relays[i].as_ref().is_some_and(|r| r.running());
                if !up {
                    let r = self.host.start_relay(w)?;
                    self.lock().relays[i] = Some(r);
                }
            }
            self.host
                .clean_vm(DEFAULT_VM)
                .map_err(|e| format!("clearing zone's socket: {e}"))?;
            let mut spec = self.lock().vms[1].spec.clone();
            let file = saved.as_ref().and_then(|s| self.take_save(s));
            spec.restore = file.clone();
            let direct = self.host.prepare_boot(&spec);
            let direct = match direct {
                Ok(d) => d,
                Err(e) => {
                    if let Some(f) = &file {
                        let _ = saves::remove_any(f);
                    }
                    return Err(e);
                }
            };
            {
                let mut g = self.lock();
                let g = &mut *g;
                let verified = g
                    .verified
                    .as_ref()
                    .ok_or("the VMM is not verified: run up")?;
                let p = self.host.start_vm(verified, &spec, direct);
                let p = match p {
                    Ok(p) => p,
                    Err(e) => {
                        // used once: not left for a later up
                        if let Some(f) = &file {
                            let _ = saves::remove_any(f);
                        }
                        return Err(e);
                    }
                };
                g.vms[1].error = None;
                g.vms[1].on(Event::Start);
                g.vms[1].proc = Some(p);
            }
            if let (Some(f), Some(s)) = (&file, &saved) {
                // a restore that fails boots it from its disk, which is waited for below
                self.restored(f, s.at)?;
            }
            self.wait_ctl(Some(DEFAULT_VM), self.timing.ctl)?;
            if let Some(s) = sizes {
                self.apply_sizes(s)?;
            }
            Ok(())
        })();
        if let Err(e) = r {
            let mut g = self.lock();
            let v = &mut g.vms[1];
            let _ = v.kill();
            v.state = VmState::Failed;
            v.error = Some(e.clone());
            return Err(ApiError::Failed(e));
        }
        self.lock().named.alone = false;
        self.start_folders();
        Ok(self.status())
    }
}

/// Shell lines that stop a slot's forwarders only.
fn gw_clear_forwarders(slot: u32) -> String {
    format!(
        "systemctl stop sekivm-fwd-s{slot}a sekivm-fwd-s{slot}b >/dev/null 2>&1 || :\n\
systemctl reset-failed sekivm-fwd-s{slot}a sekivm-fwd-s{slot}b >/dev/null 2>&1 || :\n"
    )
}

/// A line in the daemon's log; not eprintln!, which panics when stderr is gone.
fn writeln_err(m: &str) -> std::io::Result<()> {
    use std::io::Write;
    writeln!(std::io::stderr(), "{m}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slots_tenants_are_named_by_the_id() {
        let w = slot_wires(1);
        assert_eq!(tenant("z2", &w[0]), "z2-sandbox");
        assert_eq!(tenant("z2", &w[1]), "z2-trusted");
        assert_eq!(wires_note(&w), "A=3\nB=4\n");
        assert_eq!(mib_of("2G"), 2048);
        assert_eq!(mib_of("4096M"), 4096);
    }

    #[test]
    fn the_gw_scripts_name_only_the_slots_own() {
        let w = slot_wires(2);
        let s = gw_add_script(2, &w);
        assert!(
            s.contains("02:5e:c0:00:05:01") && s.contains("02:5e:c0:00:06:01"),
            "{s}"
        );
        assert!(
            s.contains("wire-s2$1") && !s.contains("02:5e:c0:00:01:01"),
            "{s}"
        );
        let f = gw_forwarder(2, &w[0], "z7-sandbox", 1500);
        assert!(f.contains("--unit=sekivm-fwd-s2a"), "{f}");
        assert!(
            f.contains("z7-sandbox 02:5e:c0:00:05:01 1032 1500 s2a"),
            "{f}"
        );
    }
}
