//! The CLI's text: one line per VM and one per wire, results only. `-v` adds the details.

use std::fmt::Write;

use sekimore_vm_api::{ContainerSizes, Status, VmState, VmStatus, WireStatus};
use sekimore_vm_service::sizes::{gib, summary};

fn vm_line(v: &VmStatus) -> String {
    let mut s = format!("{:<5} {:<8}", v.name, v.state.as_str());
    if let Some(pid) = v.pid {
        let _ = write!(s, " pid {pid}");
    }
    if matches!(v.state, VmState::Running | VmState::Starting) {
        s.push_str(if v.ctl { "  ctl ok" } else { "  ctl -" });
    }
    if let (VmState::Failed, Some(e)) = (v.state, &v.error) {
        let _ = write!(s, "  {e}");
    }
    s.trim_end().to_string()
}

fn wire_word(w: &WireStatus) -> &'static str {
    match (w.relay, w.gw, w.zone) {
        (false, _, _) => "down",
        (true, true, true) => "linked",
        (true, true, false) => "gw only",
        (true, false, true) => "zone only",
        (true, false, false) => "waiting",
    }
}

fn wire_line(w: &WireStatus) -> String {
    let mut s = format!("wire {}  {}", w.name, wire_word(w));
    let bad = w.bad[0] + w.bad[1];
    if bad > 0 {
        let _ = write!(s, "  bad frames {bad}");
    }
    s
}

pub fn render(st: &Status, verbose: bool) -> String {
    let mut out = String::new();
    if verbose {
        match &st.daemon {
            Some(d) => {
                let vmm = if d.vmm.is_empty() {
                    format!("openvmm {}", d.openvmm_commit)
                } else {
                    d.vmm.clone()
                };
                let _ = writeln!(out, "daemon pid {}  version {}  {vmm}", d.pid, d.version);
            }
            None => out.push_str("daemon not running\n"),
        }
    }
    for v in &st.vms {
        out.push_str(&vm_line(v));
        let sizes = st.sizes.as_ref().filter(|_| v.name == "zone");
        if let Some(s) = sizes {
            let _ = write!(out, "  {}", summary(s));
        }
        out.push('\n');
        if verbose {
            let _ = writeln!(out, "  disk {}", v.disk);
            match (&v.boot, &v.kernel) {
                (Some(b), Some(k)) => {
                    let _ = writeln!(out, "  boot {b}  kernel {k}");
                }
                (Some(b), None) => {
                    let _ = writeln!(out, "  boot {b}");
                }
                (None, _) => {}
            }
            let _ = writeln!(out, "  console {}", v.console);
            if let Some(s) = sizes {
                for (n, c) in [("sandbox", &s.sandbox), ("trusted", &s.trusted)] {
                    let _ = writeln!(out, "  {n} up to {}", container(c));
                }
                let _ = writeln!(out, "  /work up to {}", gib(s.work_mib));
            }
        }
    }
    if let Some(s) = st.daemon.as_ref().map(|d| &d.signing) {
        // off without a reason is how it is unless the person asks for it
        if verbose || s.on || s.why.is_some() {
            let _ = write!(out, "signing  {}", if s.on { "on" } else { "off" });
            if let Some(w) = &s.why {
                let _ = write!(out, "  {w}");
            }
            out.push('\n');
        }
    }
    for w in &st.wires {
        out.push_str(&wire_line(w));
        out.push('\n');
        if verbose {
            let _ = writeln!(
                out,
                "  vsock {}  frames gw>zone {} zone>gw {}  dropped {} {}  bad {} {}",
                w.port, w.frames[0], w.frames[1], w.dropped[0], w.dropped[1], w.bad[0], w.bad[1]
            );
        }
    }
    for n in &st.notes {
        let _ = writeln!(out, "note  {n}");
    }
    out
}

fn container(c: &ContainerSizes) -> String {
    format!(
        "{}, {} CPUs, {} processes, disk {}",
        gib(c.memory_mib),
        c.cpus,
        c.processes,
        gib(c.disk_mib)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_a_vm_was_booted_shows_with_v_only() {
        let mut v = vm("gw", VmState::Running, Some(1), true, None);
        v.boot = Some("direct".into());
        v.kernel = Some("6.12.1".into());
        let mut z = vm("zone", VmState::Running, Some(2), true, None);
        z.boot = Some("uefi".into());
        let st = Status {
            daemon: None,
            vms: vec![v, z, vm("off", VmState::Stopped, None, false, None)],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        let out = render(&st, true);
        assert!(out.contains("  boot direct  kernel 6.12.1\n"), "{out}");
        assert!(out.contains("  boot uefi\n"), "{out}");
        assert_eq!(out.matches("  boot ").count(), 2, "{out}");
        assert!(!render(&st, false).contains("boot"));
    }

    fn vm(
        name: &str,
        state: VmState,
        pid: Option<u32>,
        ctl: bool,
        error: Option<&str>,
    ) -> VmStatus {
        VmStatus {
            name: name.into(),
            state,
            pid,
            ctl,
            boot: None,
            kernel: None,
            error: error.map(String::from),
            disk: format!("/d/{name}/disk.raw"),
            console: format!("/l/{name}-com1.log"),
        }
    }

    fn wire(name: &str, port: u32, relay: bool, gw: bool, zone: bool, bad: [u64; 2]) -> WireStatus {
        WireStatus {
            name: name.into(),
            port,
            relay,
            gw,
            zone,
            frames: [5, 6],
            dropped: [0, 1],
            bad,
        }
    }

    #[test]
    fn running_is_one_line_per_vm_and_per_wire() {
        let st = Status {
            daemon: None,
            vms: vec![
                vm("gw", VmState::Running, Some(4242), true, None),
                vm("zone", VmState::Running, Some(4250), false, None),
            ],
            wires: vec![
                wire("a", 1024, true, true, true, [0, 0]),
                wire("b", 1026, true, false, true, [0, 2]),
            ],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        assert_eq!(
            render(&st, false),
            "gw    running  pid 4242  ctl ok\n\
             zone  running  pid 4250  ctl -\n\
             wire a  linked\n\
             wire b  zone only  bad frames 2\n"
        );
    }

    #[test]
    fn stopped_and_failed() {
        let st = Status {
            daemon: None,
            vms: vec![
                vm("gw", VmState::Stopped, None, false, None),
                vm(
                    "zone",
                    VmState::Failed,
                    None,
                    false,
                    Some("openvmm exited with 1"),
                ),
            ],
            wires: vec![wire("a", 1024, false, true, true, [0, 0])],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        assert_eq!(
            render(&st, false),
            "gw    stopped\nzone  failed    openvmm exited with 1\nwire a  down\n"
        );
    }

    #[test]
    fn verbose_adds_the_daemon_paths_and_counters() {
        let st = Status {
            daemon: Some(sekimore_vm_api::DaemonInfo {
                pid: 7,
                version: "0.1.0".into(),
                openvmm_commit: "22d0ffd".into(),
                vmm: String::new(),
                signing: Default::default(),
            }),
            vms: vec![vm("gw", VmState::Starting, Some(1), false, None)],
            wires: vec![wire("a", 1024, true, false, false, [0, 0])],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        let out = render(&st, true);
        assert_eq!(
            out,
            "daemon pid 7  version 0.1.0  openvmm 22d0ffd\n\
             gw    starting pid 1  ctl -\n  disk /d/gw/disk.raw\n  console /l/gw-com1.log\nsigning  off\n\
             wire a  waiting\n  vsock 1024  frames gw>zone 5 zone>gw 6  dropped 0 1  bad 0 0\n"
        );
    }

    #[test]
    fn signing_shows_once_the_person_asked_for_it() {
        let mut st = Status {
            daemon: Some(sekimore_vm_api::DaemonInfo {
                pid: 7,
                version: "0.1.0".into(),
                openvmm_commit: "22d0ffd".into(),
                vmm: String::new(),
                signing: Default::default(),
            }),
            vms: vec![],
            wires: vec![],
            sizes: None,
            notes: vec![],
            not_ready: vec![],
        };
        for (on, why, line) in [
            (false, None, ""),
            (false, Some("no key"), "signing  off  no key\n"),
            (true, None, "signing  on\n"),
            (true, Some("no agent"), "signing  on  no agent\n"),
        ] {
            let why = why.map(String::from);
            st.daemon.as_mut().unwrap().signing = sekimore_vm_api::Signing { on, why };
            assert_eq!(render(&st, false), line);
        }
    }
}
