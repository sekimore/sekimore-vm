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
    if let Some(at) = cmd.find("'http://localhost/v1/tenants/z") {
        let t = cmd[at..].split('/').nth(5)?.split('\'').next()?.to_string();
        let method = ["PUT", "DELETE"]
            .into_iter()
            .find(|m| cmd.contains(&format!("-X {m}")))?;
        w.calls.push(format!("tenant {method} {t}"));
        let code = match method {
            "PUT" if w.named.tenants.contains(&t) => 409,
            "PUT" => {
                w.named.tenants.push(t);
                200
            }
            _ if w.named.tenants.contains(&t) => {
                w.named.tenants.retain(|x| *x != t);
                200
            }
            _ => 404,
        };
        return Some(Ok((format!("{code}\n{{}}"), 0)));
    }
    if cmd.starts_with("test -x /usr/local/lib/sekivm/wire-id.sh") {
        w.calls.push(format!("gate {vm}"));
        return Some(Ok((String::new(), i32::from(w.named.old_image))));
    }
    if cmd.contains("/run/sekivm/wires.new") {
        let note = cmd.lines().find(|l| l.starts_with("printf"))?.to_string();
        w.calls.push(format!("wires {vm} {note}"));
        return Some(Ok((String::new(), 0)));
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
fn an_old_image_is_refused_and_leaves_nothing() {
    let h = home(|w| w.named.old_image = true);
    h.create("shop");
    let e = h.svc.up_vm("shop").unwrap_err();
    assert!(
        matches!(&e, ApiError::Failed(m) if m.contains("build the zone image again")),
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
    assert!(pos("exec zone true") < pos("gate zone"), "{c:?}");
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
