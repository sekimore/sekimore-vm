//! Named zone VMs beside the default one (runtime/named.rs), against the fake host of tests.rs.

use super::*;
use sekimore_vm_api::CreateVm;
use sekimore_vm_sync::testdir::TestDir;

/// The fake computer's memory in MiB: 32 GiB, whatever the one the tests run on has.
pub(super) const MEMORY: u64 = 32 << 10;

/// What the fake's gateway and named zone VMs do.
#[derive(Default)]
pub(super) struct NamedWorld {
    pub on: bool,
    /// What `GET /v1/status` says of the gateway's mode.
    pub mode: &'static str,
    /// The tenants, as PUT and DELETE left them.
    pub tenants: Vec<String>,
    /// The zone image has no gate for its wires.
    pub old_image: bool,
    /// The gateway fails every DELETE of a tenant.
    pub delete_fails: bool,
    /// The zone VMs answer after the 60 s their gate waits: their containers keep wires 1 and 2.
    pub late: bool,
    /// The wires each zone VM was told, as wire-id.sh leaves them in wires-now.
    pub told: Vec<(String, String)>,
    /// vm.zones.max of the fake host config; 0: not set (4).
    pub slots: u32,
    /// The body of the request being made (what ask() wrote to its body file).
    pub body: Option<String>,
    /// Namespaces an earlier run of the gateway left.
    pub leftovers: Vec<String>,
}

/// The slots the gw VM would be given now.
pub(super) fn slots(w: &World) -> u32 {
    match w.named.slots {
        0 => crate::config::SLOTS_DEFAULT,
        n => n,
    }
}

/// The fake gateway's answer to a request to its API in the gw VM, and the zone VMs' gate; `None`
/// for any other command.
pub(super) fn gateway(w: &mut World, vm: &str, cmd: &str) -> Option<Result<(String, i32), String>> {
    if cmd.contains("'http://localhost/v1/status'") {
        let mode = if w.named.mode.is_empty() {
            "managed"
        } else {
            w.named.mode
        };
        return Some(Ok((format!("200\n{{\"mode\": \"{mode}\"}}"), 0)));
    }
    // ask() writes a request's body to a file first, then curl sends it
    if vm == "gw" && cmd.starts_with("printf %s '") && cmd.contains("/run/sekivm-api.") {
        let b = cmd.strip_prefix("printf %s '")?.split("' >> ").next()?;
        w.named.body = Some(b.to_string());
        return None;
    }
    if cmd.contains("'http://localhost/v1/tenants'") {
        // as sekimore-gw's GET /v1/tenants: rows with their instance, and leftover namespaces
        let rows: Vec<String> = w
            .named
            .tenants
            .iter()
            .map(|t| format!("{{\"name\": \"{t}\", \"instance\": \"i-{t}\"}}"))
            .collect();
        let left: Vec<String> = w
            .named
            .leftovers
            .iter()
            .map(|t| format!("{{\"name\": \"{t}\", \"netns\": \"gwt-{t}\"}}"))
            .collect();
        return Some(Ok((
            format!(
                "200\n{{\"tenants\": [{}], \"leftovers\": [{}]}}",
                rows.join(","),
                left.join(",")
            ),
            0,
        )));
    }
    if let Some(at) = cmd.find("'http://localhost/v1/tenants/z") {
        let t = cmd[at..].split('/').nth(5)?.split('\'').next()?.to_string();
        let method = ["PUT", "DELETE"]
            .into_iter()
            .find(|m| cmd.contains(&format!("-X {m}")))?;
        w.calls.push(format!("tenant {method} {t}"));
        let body = w.named.body.take();
        // as sekimore-gw: a JSON body each; a DELETE names the instance, null for a leftover
        let parsed: Option<serde_json::Value> =
            body.as_deref().and_then(|b| serde_json::from_str(b).ok());
        let Some(parsed) = parsed else {
            return Some(Ok((
                "400\n{\"error\": \"body: EOF while parsing a value at line 1 column 0\"}".into(),
                0,
            )));
        };
        let (code, answer) = match method {
            // the same definition again changes nothing
            "PUT" if w.named.tenants.contains(&t) => (200, String::new()),
            "PUT" => {
                w.named.tenants.push(t.clone());
                (201, String::new())
            }
            _ if w.named.delete_fails => (500, String::new()),
            _ if w.named.tenants.contains(&t) => {
                if parsed != serde_json::json!({ "instance": format!("i-{t}") }) {
                    (
                        409,
                        format!("tenant {t} is another instance than the one named"),
                    )
                } else {
                    w.named.tenants.retain(|x| *x != t);
                    (200, String::new())
                }
            }
            _ if w.named.leftovers.contains(&t)
                && parsed == serde_json::json!({ "instance": null }) =>
            {
                w.named.leftovers.retain(|x| *x != t);
                (200, String::new())
            }
            _ => (404, format!("no tenant {t}")),
        };
        return Some(Ok((format!("{code}\n{{\"error\": \"{answer}\"}}"), 0)));
    }
    if cmd.starts_with("test -x /usr/local/lib/sekivm/wire-id.sh") {
        w.calls.push(format!("gate {vm}"));
        return Some(Ok((String::new(), i32::from(w.named.old_image))));
    }
    if cmd.contains("/run/sekivm/wires.new") {
        let note = cmd.lines().find(|l| l.starts_with("printf"))?.to_string();
        w.calls.push(format!("wires {vm} {note}"));
        let n: Vec<&str> = note.split(['=', '\\']).collect();
        let now = format!("{} {}", n.get(1)?, n.get(3)?);
        w.named.told.retain(|(v, _)| v != vm);
        w.named.told.push((vm.to_string(), now));
        return Some(Ok((String::new(), 0)));
    }
    if cmd == "cat /var/lib/sekivm/wires-now" {
        let now = match w.named.told.iter().find(|(v, _)| v == vm) {
            Some((_, n)) if !w.named.late => n.clone(),
            _ => "1 2".into(),
        };
        return Some(Ok((format!("{now}\n"), 0)));
    }
    if vm == "gw" && cmd.contains("sekivm-fwd-s") {
        let slot = cmd.split("sekivm-fwd-s").nth(1)?.chars().next()?;
        let what = if cmd.contains("systemd-run") {
            "forwarder"
        } else if cmd.contains("ip tuntap add") {
            "taps"
        } else if cmd.contains("10-sekivm-slot-") {
            "clear"
        } else {
            "stop forwarders"
        };
        w.calls.push(format!("gw {what} s{slot}"));
        return Some(Ok((if what == "taps" { "1500\n" } else { "" }.into(), 0)));
    }
    None
}

struct Home {
    _d: TestDir,
    f: Fake,
    svc: Service<Fake>,
}

fn home(on: impl FnOnce(&mut World)) -> Home {
    let d = TestDir::new();
    let h = d.join("state");
    let paths = crate::config::Paths::from_lookup(|k| match k {
        "SEKIMORE_VM_HOME" => Some(h.clone()),
        "HOME" => Some(d.join("u")),
        _ => None,
    })
    .unwrap();
    std::fs::create_dir_all(d.join("u")).unwrap();
    let img = paths.zone_image();
    std::fs::create_dir_all(&img).unwrap();
    std::fs::write(img.join("disk.raw"), b"image").unwrap();
    let mut f = Fake::new(|w| {
        w.named.on = true;
        on(w)
    });
    f.1 = Some(paths);
    let svc = Service::new(f.clone(), fast());
    Home { _d: d, f, svc }
}

impl Home {
    fn create(&self, name: &str) {
        let c = CreateVm {
            name: name.into(),
            ..Default::default()
        };
        crate::vms::create(self.f.1.as_ref().unwrap(), &c).unwrap();
    }
    fn state(&self, name: &str) -> VmState {
        self.svc
            .zone_vms()
            .unwrap()
            .vms
            .into_iter()
            .find(|v| v.name == name)
            .unwrap()
            .state
    }
    fn gw_alive(&self) -> bool {
        self.f.proc("gw").lock().unwrap().exited.is_none()
    }
    fn since(&self, n: usize) -> Vec<String> {
        self.f.calls()[n..].to_vec()
    }
}

#[test]
fn the_first_named_one_starts_the_gw_vm_alone_then_its_wires_then_itself() {
    let h = home(|_| {});
    h.create("shop");
    let v = h.svc.up_vm("shop").unwrap();
    assert_eq!((v.name.as_str(), v.state), ("shop", VmState::Running));
    let c = h.f.calls();
    let pos = |s: &str| {
        c.iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("{s}: {c:?}"))
    };
    assert!(pos("start gw") < pos("slot relay z2 a 1028"), "{c:?}");
    assert!(pos("slot relay z2 b 1030") < pos("gw taps s1"), "{c:?}");
    assert!(pos("gw taps s1") < pos("tenant PUT z2-sandbox"), "{c:?}");
    assert!(pos("tenant PUT z2-trusted") < pos("start z2"), "{c:?}");
    assert!(pos("start z2") < pos("gate z2"), "{c:?}");
    assert!(
        c.iter()
            .any(|x| x.starts_with("wires z2 printf 'A=3\\nB=4\\n'")),
        "{c:?}"
    );
    assert!(c.iter().any(|x| x == "with 4096M 2"), "{c:?}");
    // it returns once its containers can be used
    assert!(pos("gate z2") < pos("ready z2"), "{c:?}");
    // the default zone VM is not started for it
    assert!(
        !c.iter().any(|x| x == "start zone" || x == "relay a"),
        "{c:?}"
    );
    assert_eq!(h.state("zone"), VmState::Stopped);
    assert_eq!(h.state("shop"), VmState::Running);
    // its disk is the image's copy
    let p = h.f.1.as_ref().unwrap();
    assert_eq!(std::fs::read(p.disk("z2")).unwrap(), b"image");
    // again: nothing more
    let n = h.f.calls().len();
    h.svc.up_vm("shop").unwrap();
    assert!(
        !h.since(n).iter().any(|x| x.starts_with("start")),
        "{:?}",
        h.since(n)
    );
}

#[test]
fn two_at_once_each_its_slot_and_stopping_one_leaves_the_other() {
    let h = home(|_| {});
    h.create("a");
    h.create("b");
    h.svc.up_vm("a").unwrap();
    h.svc.up_vm("b").unwrap();
    let c = h.f.calls();
    assert!(
        c.iter()
            .any(|x| x.starts_with("wires z3 printf 'A=5\\nB=6\\n'")),
        "{c:?}"
    );
    assert!(c.iter().any(|x| x == "slot relay z3 a 1032"), "{c:?}");
    assert_eq!(c.iter().filter(|x| *x == "start gw").count(), 1, "{c:?}");
    let b_relay = h.f.proc("relay-z3-a");
    let gw_pid = h.f.proc("gw");
    let n = h.f.calls().len();
    let v = h.svc.down_vm("a").unwrap();
    assert_eq!(v.state, VmState::Stopped);
    let c = h.since(n);
    for want in [
        "exec z2 systemctl poweroff",
        "gw stop forwarders s1",
        "tenant DELETE z2-sandbox",
        "tenant DELETE z2-trusted",
        "gw clear s1",
    ] {
        assert!(c.iter().any(|x| x == want), "{want}: {c:?}");
    }
    // b, its relay and the gw VM are as they were
    assert!(
        !c.iter().any(|x| x.contains("z3") || x.contains("s2")),
        "{c:?}"
    );
    assert!(b_relay.lock().unwrap().exited.is_none());
    assert!(gw_pid.lock().unwrap().exited.is_none() && h.gw_alive());
    assert_eq!(
        (h.state("a"), h.state("b")),
        (VmState::Stopped, VmState::Running)
    );
    // a takes slot 1 again
    h.svc.up_vm("a").unwrap();
    assert_eq!(
        h.f.calls()
            .iter()
            .filter(|x| x.starts_with("wires z2 printf 'A=3"))
            .count(),
        2
    );
    h.svc.down_vm("a").unwrap();
    // the last one takes the gw VM with it
    h.svc.down_vm("b").unwrap();
    assert!(!h.gw_alive());
    assert!(
        h.f.w().named.tenants.is_empty(),
        "{:?}",
        h.f.w().named.tenants
    );
}

#[test]
fn a_standalone_gateway_is_refused_and_the_gw_vm_stops_again() {
    let h = home(|w| w.named.mode = "standalone");
    h.create("shop");
    let e = h.svc.up_vm("shop").unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m.contains("mode standalone") && m.contains("approve a project first")),
        "{e:?}"
    );
    assert!(!h.gw_alive());
    assert!(!h.f.calls().iter().any(|x| x == "start z2"));
    assert_eq!(h.state("shop"), VmState::Stopped);
}

#[test]
fn an_image_without_the_gate_is_refused_and_leaves_nothing() {
    let h = home(|w| w.named.old_image = true);
    h.create("shop");
    let e = h.svc.up_vm("shop").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("cannot take its wires from the host")),
        "{e:?}"
    );
    assert!(h.f.proc("z2").lock().unwrap().exited.is_some());
    assert!(h.f.proc("relay-z2-a").lock().unwrap().exited.is_some());
    assert!(h.f.w().named.tenants.is_empty());
    assert!(!h.gw_alive());
    assert_eq!(h.state("shop"), VmState::Stopped);
}

#[test]
fn not_on_this_system_nor_an_unknown_name() {
    let h = home(|w| w.named.on = false);
    h.create("shop");
    let e = h.svc.up_vm("shop").unwrap_err();
    assert!(
        matches!(&e, ApiError::Bad(m) if m.contains("macOS only")),
        "{e:?}"
    );
    let h = home(|_| {});
    let e = h.svc.up_vm("nope").unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m.contains("no zone VM of that name")),
        "{e:?}"
    );
    assert!(h.f.calls().is_empty(), "{:?}", h.f.calls());
}

#[test]
fn a_start_that_does_not_fit_is_refused_with_the_numbers_and_nothing_stops() {
    let h = home(|_| {});
    h.create("a");
    h.create("big");
    h.svc.up_vm("a").unwrap();
    let p = h.f.1.as_ref().unwrap();
    let memory = MEMORY;
    rusqlite::Connection::open(crate::vms::file(p))
        .unwrap()
        .execute(
            "UPDATE vms SET memory_mib = ?1 WHERE name = 'big'",
            [memory as i64],
        )
        .unwrap();
    let n = h.f.calls().len();
    let e = h.svc.up_vm("big").unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m.contains("big needs") && m.contains("is free") && m.contains("gw 2 GiB, a 4 GiB") && m.contains("Nothing was stopped")),
        "{e:?}"
    );
    assert!(h.since(n).is_empty(), "{:?}", h.since(n));
    assert_eq!(h.state("a"), VmState::Running);
}

#[test]
fn a_running_one_is_neither_destroyed_nor_renamed() {
    let h = home(|_| {});
    h.create("shop");
    h.svc.up_vm("shop").unwrap();
    assert_eq!(h.svc.destroy_vm("shop").unwrap_err().code(), 409);
    assert_eq!(h.svc.rename_vm("shop", "store").unwrap_err().code(), 409);
    let p = h.f.1.as_ref().unwrap();
    assert!(p.disk("z2").exists());
    h.svc.down_vm("shop").unwrap();
    h.svc.rename_vm("shop", "store").unwrap();
    h.svc.destroy_vm("store").unwrap();
}

#[test]
fn plain_up_starts_the_default_one_beside_and_plain_down_stops_all() {
    let h = home(|_| {});
    h.create("shop");
    h.svc.up_vm("shop").unwrap();
    let gw = h.f.proc("gw");
    let st = h.svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(
        gw.lock().unwrap().exited.is_none(),
        "the gw VM was not restarted"
    );
    assert_eq!(h.f.calls().iter().filter(|x| *x == "start gw").count(), 1);
    assert_eq!(h.state("shop"), VmState::Running);
    // the default zone VM is told its wires (the image's own) as soon as it answers
    let c = h.f.calls();
    let pos = |s: &str| {
        c.iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("{s}: {c:?}"))
    };
    let told = c.iter().position(|x| x.starts_with("wires zone "));
    assert!(told.is_some_and(|t| pos("exec zone true") < t), "{c:?}");
    // down stops the default one only when named: plain down is everything
    h.svc.down().unwrap();
    assert!(h.f.proc("z2").lock().unwrap().exited.is_some());
    assert!(h.f.proc("relay-z2-b").lock().unwrap().exited.is_some());
    assert_eq!(h.state("shop"), VmState::Stopped);
}

#[test]
fn one_whose_containers_cannot_be_used_is_said_and_keeps_running() {
    let h = home(|w| w.ready = Some(Ok(("waits sandbox: not running\n".into(), 0))));
    h.create("shop");
    let e = h.svc.up_vm("shop").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m == "shop runs, but not all of it can be used: sandbox: not running"),
        "{e:?}"
    );
    assert_eq!(h.state("shop"), VmState::Running);
    assert!(h.gw_alive());
}

#[test]
fn a_destroy_or_rename_during_an_up_or_down_is_refused_and_changes_nothing() {
    let h = home(|_| {});
    h.create("shop");
    h.svc.lock().phase = Phase::Busy;
    let e = h.svc.destroy_vm("shop").unwrap_err();
    assert_eq!(e.code(), 409, "{e}");
    assert!(
        e.to_string().contains("another up or down is under way"),
        "{e}"
    );
    assert_eq!(h.svc.rename_vm("shop", "store").unwrap_err().code(), 409);
    h.svc.lock().phase = Phase::Idle;
    assert_eq!(h.state("shop"), VmState::Stopped);
    // and an up holds them off until it is done (the phase is back to idle)
    h.svc.up_vm("shop").unwrap();
    assert_eq!(h.svc.lock().phase, Phase::Idle);
    h.svc.down_vm("shop").unwrap();
    h.svc.rename_vm("shop", "store").unwrap();
    h.svc.destroy_vm("store").unwrap();
}

#[test]
fn what_a_down_left_in_the_gw_vm_is_cleared_by_the_next_down_or_up() {
    let h = home(|_| {});
    h.create("a");
    h.create("b");
    h.svc.up_vm("a").unwrap();
    h.svc.up_vm("b").unwrap();
    h.f.w().named.delete_fails = true;
    let e = h.svc.down_vm("a").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("a is stopped, but not all is cleared") && m.contains("z2-sandbox")),
        "{e:?}"
    );
    assert!(h.f.proc("z2").lock().unwrap().exited.is_some());
    // its slot stays taken: nothing else starts on those MACs
    h.create("c");
    h.svc.up_vm("c").unwrap();
    assert!(
        h.f.calls()
            .iter()
            .any(|x| x.starts_with("wires z4 printf 'A=7")),
        "{:?}",
        h.f.calls()
    );
    // a second down clears it
    h.f.w().named.delete_fails = false;
    let n = h.f.calls().len();
    h.svc.down_vm("a").unwrap();
    let c = h.since(n);
    assert!(c.iter().any(|x| x == "tenant DELETE z2-sandbox"), "{c:?}");
    assert!(!h.f.w().named.tenants.iter().any(|t| t.starts_with("z2-")));
    assert!(h.svc.down_vm("a").is_ok());
    // or the next up does, then starts
    h.f.w().named.delete_fails = true;
    h.svc.down_vm("c").unwrap_err();
    h.f.w().named.delete_fails = false;
    let n = h.f.calls().len();
    h.svc.up_vm("c").unwrap();
    let c = h.since(n);
    let pos = |s: &str| {
        c.iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("{s}: {c:?}"))
    };
    assert!(pos("tenant DELETE z4-trusted") < pos("start z4"), "{c:?}");
    assert_eq!(h.state("c"), VmState::Running);
}

#[test]
fn with_the_gw_vm_gone_while_a_named_one_runs_another_is_refused_and_no_socket_is_cleared() {
    let h = home(|_| {});
    h.create("a");
    h.create("b");
    h.svc.up_vm("a").unwrap();
    {
        let mut g = h.svc.lock();
        g.vms[0].proc = None;
        g.vms[0].state = VmState::Failed;
    }
    let n = h.f.calls().len();
    let e = h.svc.up_vm("b").unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m == "the gw VM does not run while a do: sekimore-vm down, then up"),
        "{e:?}"
    );
    assert!(
        !h.since(n)
            .iter()
            .any(|x| x == "clean" || x.starts_with("start")),
        "{:?}",
        h.since(n)
    );
    assert_eq!(h.state("a"), VmState::Running);
}

#[test]
fn one_that_answered_after_its_containers_stopped_waiting_is_said() {
    let h = home(|w| w.named.late = true);
    h.create("shop");
    let e = h.svc.up_vm("shop").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("its containers are on wires 1 2, not 3 4")),
        "{e:?}"
    );
    assert_eq!(h.state("shop"), VmState::Running);
}

#[test]
fn plain_up_beside_named_ones_is_weighed_too() {
    let h = home(|_| {});
    h.create("big");
    let p = h.f.1.as_ref().unwrap();
    // the gw VM, big and the default zone VM do not fit together
    let spec_mem = named::mib_of(&h.svc.lock().vms[1].spec.mem);
    let big = MEMORY - MEMORY / 4 - named::mib_of(&h.svc.lock().vms[0].spec.mem) - spec_mem / 2;
    rusqlite::Connection::open(crate::vms::file(p))
        .unwrap()
        .execute(
            "UPDATE vms SET memory_mib = ?1 WHERE name = 'big'",
            [big as i64],
        )
        .unwrap();
    h.svc.up_vm("big").unwrap();
    let n = h.f.calls().len();
    let e = h.svc.up().unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m.starts_with("zone needs") && m.contains("Nothing was stopped")),
        "{e:?}"
    );
    assert!(
        !h.since(n).iter().any(|x| x == "start zone"),
        "{:?}",
        h.since(n)
    );
    assert_eq!(h.state("big"), VmState::Running);
}

#[test]
fn the_gw_vm_takes_the_slots_of_the_host_config_at_each_start() {
    let h = home(|w| w.named.slots = 1);
    h.create("a");
    h.create("b");
    h.svc.up_vm("a").unwrap();
    assert!(
        h.f.calls().iter().any(|x| x == "ports gw 2"),
        "{:?}",
        h.f.calls()
    );
    // read once at the start: a change meanwhile opens no slot it has no ports for
    h.f.w().named.slots = 2;
    let e = h.svc.up_vm("b").unwrap_err();
    assert!(
        matches!(&e, ApiError::Busy(m) if m.contains("all 1 slots")),
        "{e:?}"
    );
    // nor is it restarted under them
    let e = h.svc.restart("gw").unwrap_err();
    assert_eq!(
        e.to_string(),
        "restart gw: a run on it: sekimore-vm down a first"
    );
    assert_eq!(h.state("a"), VmState::Running);
    h.svc.down_vm("a").unwrap();
    // the next start has the new number, a restart too
    h.svc.up_vm("b").unwrap();
    assert!(
        h.f.calls().iter().any(|x| x == "ports gw 4"),
        "{:?}",
        h.f.calls()
    );
    h.svc.down_vm("b").unwrap();
    h.f.w().named.slots = 31;
    h.svc.up().unwrap();
    assert!(
        h.f.calls().iter().any(|x| x == "ports gw 62"),
        "{:?}",
        h.f.calls()
    );
    h.f.w().named.slots = 5;
    let n = h.f.calls().len();
    h.svc.restart("gw").unwrap();
    assert!(
        h.since(n).iter().any(|x| x == "ports gw 10"),
        "{:?}",
        h.since(n)
    );
}

#[test]
fn a_tenant_is_deleted_as_the_gateway_takes_it_named_by_its_instance() {
    let h = home(|_| {});
    h.create("shop");
    h.svc.up_vm("shop").unwrap();
    // the gateway ran again meanwhile: z2-trusted is only a namespace it left
    {
        let mut w = h.f.w();
        w.named.tenants.retain(|t| t != "z2-trusted");
        w.named.leftovers.push("z2-trusted".into());
    }
    let n = h.f.calls().len();
    h.svc.down_vm("shop").unwrap();
    let c = h.since(n);
    assert!(
        c.iter()
            .any(|x| x.contains(r#"printf %s '{"instance":"i-z2-sandbox"}'"#)),
        "{c:?}"
    );
    assert!(
        c.iter()
            .any(|x| x.contains(r#"printf %s '{"instance":null}'"#)),
        "{c:?}"
    );
    let w = h.f.w();
    assert!(
        w.named.tenants.is_empty() && w.named.leftovers.is_empty(),
        "{:?} {:?}",
        w.named.tenants,
        w.named.leftovers
    );
}

/// A suspended default zone VM, then a named one started (the gw VM anew), then plain up: the
/// default one is restored beside them, not booted from its disk, and told once.
#[test]
fn plain_up_beside_named_ones_restores_a_suspended_default_one() {
    let h = home(|_| {});
    let paths = h.f.1.clone().unwrap();
    std::fs::create_dir_all(paths.disks.join("zone")).unwrap();
    std::fs::write(paths.disk("zone"), b"disk").unwrap();
    h.create("shop");
    h.svc.up().unwrap();
    h.svc.suspend("zone").unwrap();
    assert!(crate::saves::read(&paths, "zone").unwrap().is_some());
    // a new daemon, as after the suspend's exit
    let svc = Service::new(h.f.clone(), fast());
    svc.up_vm("shop").unwrap();
    let n = h.f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    let c = h.since(n);
    assert!(c.contains(&"restore zone".to_string()), "{c:?}");
    assert!(!c.contains(&"start zone".to_string()), "{c:?}");
    assert!(!c.contains(&"start gw".to_string()), "{c:?}");
    let z = st.vms.iter().find(|v| v.name == "zone").unwrap();
    assert!(z.resumed.as_ref().is_some_and(|r| r.restored), "{z:?}");
    assert_eq!(crate::saves::read(&paths, "zone").unwrap(), None);
    svc.down().unwrap();
}

/// A suspend with named zone VMs running is refused, names them and touches nothing: it would
/// power them off with the gw VM, unsaved.
#[test]
fn a_suspend_beside_named_ones_is_refused_and_names_them() {
    let h = home(|_| {});
    let paths = h.f.1.clone().unwrap();
    std::fs::create_dir_all(paths.disks.join("zone")).unwrap();
    std::fs::write(paths.disk("zone"), b"disk").unwrap();
    h.create("shop");
    h.svc.up_vm("shop").unwrap();
    h.svc.up().unwrap();
    let n = h.f.calls().len();
    let e = h.svc.suspend("zone").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("shop run beside it") && m.contains("sekimore-vm down shop first")),
        "{e:?}"
    );
    assert!(h.since(n).is_empty(), "{:?}", h.since(n));
    assert_eq!(h.state("shop"), VmState::Running);
    assert!(all(&h.svc.status(), VmState::Running));
    assert_eq!(crate::saves::read(&paths, "zone").unwrap(), None);
    assert!(!h.svc.exit_requested());
    // once it is down, the suspend goes through
    h.svc.down_vm("shop").unwrap();
    h.svc.suspend("zone").unwrap();
    assert!(crate::saves::read(&paths, "zone").unwrap().is_some());
}

/// Beside named ones, a restore that fails boots the default zone VM from its disk; the gw VM and
/// the named one run on, and up says why.
#[test]
fn plain_up_beside_named_ones_whose_restore_fails_boots_the_default_one_from_its_disk() {
    let h = home(|_| {});
    let paths = h.f.1.clone().unwrap();
    std::fs::create_dir_all(paths.disks.join("zone")).unwrap();
    std::fs::write(paths.disk("zone"), b"disk").unwrap();
    h.create("shop");
    h.svc.up().unwrap();
    h.svc.suspend("zone").unwrap();
    let svc = Service::new(h.f.clone(), fast());
    svc.up_vm("shop").unwrap();
    h.f.w().restore_fails = true;
    let gw = h.f.proc("gw");
    let n = h.f.calls().len();
    let st = svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    let c = h.since(n);
    let at = |s: &str| {
        c.iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("{s}: {c:?}"))
    };
    assert!(at("restore zone") < at("start zone"), "{c:?}");
    assert!(
        gw.lock().unwrap().exited.is_none(),
        "the gw VM was not restarted"
    );
    let shop = svc
        .zone_vms()
        .unwrap()
        .vms
        .into_iter()
        .find(|v| v.name == "shop");
    assert_eq!(shop.map(|v| v.state), Some(VmState::Running));
    let z = st.vms.iter().find(|v| v.name == "zone").unwrap();
    assert!(
        z.resumed
            .as_ref()
            .is_some_and(|r| !r.restored && r.why.is_some()),
        "{z:?}"
    );
    assert_eq!(crate::saves::read(&paths, "zone").unwrap(), None);
    assert!(!crate::saves::restoring(&paths, "zone").exists());
    svc.down().unwrap();
}

#[test]
fn the_gw_vm_starts_alone_then_plain_up_starts_the_default_one_beside_it() {
    let h = home(|_| {});
    let st = h.svc.up_gw().unwrap();
    assert_eq!(
        states(&st),
        [
            ("gw".to_string(), VmState::Running),
            ("zone".to_string(), VmState::Stopped)
        ]
    );
    let c = h.f.calls();
    assert!(c.iter().any(|x| x == "start gw"), "{c:?}");
    // no zone VM, not even its wires
    assert!(
        !c.iter()
            .any(|x| x == "start zone" || x.starts_with("relay")),
        "{c:?}"
    );
    // again: nothing more
    let n = h.f.calls().len();
    h.svc.up_gw().unwrap();
    assert!(
        !h.since(n).iter().any(|x| x.starts_with("start")),
        "{:?}",
        h.since(n)
    );
    let gw = h.f.proc("gw");
    let st = h.svc.up().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(st.wires.iter().all(|w| w.linked()), "{:?}", st.wires);
    assert!(
        gw.lock().unwrap().exited.is_none(),
        "the gw VM was not restarted"
    );
    assert_eq!(h.f.calls().iter().filter(|x| *x == "start gw").count(), 1);
    // with both running it is left as it is
    let n = h.f.calls().len();
    let st = h.svc.up_gw().unwrap();
    assert!(all(&st, VmState::Running), "{:?}", states(&st));
    assert!(!h.since(n).iter().any(|x| x.starts_with("start")));
    h.svc.down().unwrap();
    assert!(!h.gw_alive());
    assert!(h.f.proc("zone").lock().unwrap().exited.is_some());
}

#[test]
fn down_stops_the_gw_vm_that_runs_alone() {
    let h = home(|_| {});
    h.svc.up_gw().unwrap();
    let st = h.svc.down().unwrap();
    assert!(all(&st, VmState::Stopped), "{:?}", states(&st));
    assert!(!h.gw_alive());
    assert!(h.svc.exit_requested());
}

#[test]
fn the_gw_vm_alone_is_refused_where_named_ones_do_not_start_and_a_failed_start_says_why() {
    let h = home(|w| w.named.on = false);
    let e = h.svc.up_gw().unwrap_err();
    assert!(
        matches!(&e, ApiError::Bad(m) if m.contains("macOS only")),
        "{e:?}"
    );
    assert!(h.f.calls().is_empty(), "{:?}", h.f.calls());

    let h = home(|w| w.verify_error = Some("not the pinned build".into()));
    let e = h.svc.up_gw().unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("pinned")),
        "{e:?}"
    );
    assert!(!h.f.calls().iter().any(|x| x.starts_with("start")));
    let st = h.svc.status();
    assert_eq!(st.vms[0].state, VmState::Failed);
    assert!(st.vms[0]
        .error
        .as_deref()
        .is_some_and(|e| e.contains("pinned")));
    // a plain up is not taken for one beside it
    assert!(!h.svc.named_beside());
}
